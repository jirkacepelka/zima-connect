//! A phone's screen as one continuous stream of pictures.
//!
//! The phone's app hands encoded pictures to [`Node::screen_picture`]; every viewer gets them on
//! one stream as they come. The viewer confirms each picture, so the phone knows how far behind it
//! is. When the line cannot keep up, pictures are left out until the next complete one and the
//! encoder is asked for fewer bits: a coarser picture of now beats a fine one of two seconds ago.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use super::*;

/// Bits per second the encoder is asked for.
const LEAST: u32 = 400_000;
const FIRST: u32 = 4_000_000;
const MOST: u32 = 10_000_000;
/// More than this on top of the usual time to a viewer: do not send, it would only wait in line.
const LATE: Duration = Duration::from_millis(250);
/// The same as a sign to lower or raise the quality.
const SLOW: Duration = Duration::from_millis(120);
const QUICK: Duration = Duration::from_millis(50);
const REVIEW: Duration = Duration::from_millis(500);
/// The usual time is the best of the last 10 to 20 seconds: the way to a viewer can change.
const PATH: Duration = Duration::from_secs(10);
/// A viewer that confirms nothing for this long is gone.
const GONE: Duration = Duration::from_secs(10);
/// How often the permission is looked at again.
const RECHECK: Duration = Duration::from_secs(5);
const MAX_PICTURE: u32 = 8 * 1024 * 1024;

/// One encoded picture (H.264, Annex B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// Complete: does not need the ones before it.
    pub key: bool,
    /// Microseconds.
    pub ts: u64,
    pub data: Vec<u8>,
    pub format: Format,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Format {
    /// As WebCodecs calls it, for example "avc1.42001f".
    pub codec: String,
    pub width: u32,
    pub height: u32,
}

/// What the viewers need from the encoder. Without viewers there is no bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wish {
    pub bitrate: Option<u32>,
    /// A complete picture, now.
    pub key: bool,
}

#[derive(Clone)]
enum Item {
    Picture(Arc<Picture>),
    End,
}

/// The pictures of this device's screen on their way to the viewers.
pub(crate) struct Feed {
    items: broadcast::Sender<Item>,
    key: AtomicBool,
    next: AtomicU64,
    /// viewer -> bitrate that suits it
    viewers: Mutex<HashMap<u64, u32>>,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            items: broadcast::channel(64).0,
            key: AtomicBool::new(false),
            next: AtomicU64::new(0),
            viewers: Mutex::default(),
        }
    }
}

/// How one viewer keeps up.
struct Pace {
    sent: VecDeque<(u64, Instant)>,
    /// Best time to the viewer and back: in this period and in the one before.
    best: (Option<Duration>, Option<Duration>),
    period: Instant,
    /// The longest wait on top of the best time since the last review.
    wait: Duration,
    review: Instant,
    bitrate: u32,
    /// Something was left out; only a complete picture makes sense now.
    broken: bool,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Send,
    /// Leave it out, the viewer has enough to catch up with.
    Skip,
    /// Leave it out, the viewer is ready for a complete picture.
    NeedKey,
}

impl Pace {
    fn new(now: Instant) -> Self {
        Self {
            sent: VecDeque::new(),
            best: (None, None),
            period: now,
            wait: Duration::ZERO,
            review: now,
            bitrate: FIRST,
            broken: true,
        }
    }

    fn usual(&self) -> Option<Duration> {
        self.best.0.into_iter().chain(self.best.1).min()
    }

    /// How long the oldest unconfirmed picture has been on its way.
    fn behind(&self, now: Instant) -> Duration {
        let oldest = self.sent.front();
        oldest.map_or(Duration::ZERO, |(_, at)| now.saturating_duration_since(*at))
    }

    fn verdict(&mut self, key: bool, now: Instant) -> Verdict {
        // Nothing confirmed yet: give a slow start some time.
        let usual = self.usual().unwrap_or(Duration::from_secs(1));
        if self.behind(now) > usual + LATE {
            if !self.broken {
                self.broken = true;
                self.set_rate(0.6);
                self.review = now;
            }
            return Verdict::Skip;
        }
        if self.broken && !key {
            return Verdict::NeedKey;
        }
        self.broken = false;
        Verdict::Send
    }

    fn sent(&mut self, seq: u64, now: Instant) {
        self.sent.push_back((seq, now));
    }

    fn confirmed(&mut self, seq: u64, now: Instant) {
        let mut took = None;
        while let Some((_, at)) = self.sent.front().filter(|(s, _)| *s <= seq) {
            took = Some(now.saturating_duration_since(*at));
            self.sent.pop_front();
        }
        let Some(took) = took else { return };
        if now.saturating_duration_since(self.period) > PATH {
            self.best = (None, self.best.0);
            self.period = now;
        }
        self.best.0 = Some(self.best.0.map_or(took, |b| b.min(took)));
        self.wait = self.wait.max(took - self.usual().unwrap_or(took));
        if now.saturating_duration_since(self.review) < REVIEW {
            return;
        }
        if self.wait > SLOW {
            self.set_rate(0.8);
        } else if self.wait < QUICK {
            self.set_rate(1.1);
        }
        self.wait = Duration::ZERO;
        self.review = now;
    }

    fn set_rate(&mut self, times: f64) {
        self.bitrate = ((self.bitrate as f64 * times) as u32).clamp(LEAST, MOST);
    }
}

/// Takes the viewer off the list however the stream ends.
struct Viewer<'a>(&'a Feed, u64);

impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        self.0.viewers.lock().unwrap().remove(&self.1);
    }
}

const FORMAT: u8 = 0;
const KEY: u8 = 1;
const DELTA: u8 = 2;

async fn write_part(to: &mut SendStream, kind: u8, seq: u64, ts: u64, data: &[u8]) -> Result<()> {
    let mut head = vec![kind];
    head.extend(seq.to_be_bytes());
    head.extend(ts.to_be_bytes());
    head.extend((data.len() as u32).to_be_bytes());
    to.write_all(&head).await?;
    Ok(to.write_all(data).await?)
}

impl Node {
    // -- the device with the screen --------------------------------------------

    /// The next picture of this device's screen. Returns at once.
    pub fn screen_picture(&self, p: Picture) -> Wish {
        let feed = &self.inner.screen;
        if p.key {
            feed.key.store(false, Ordering::SeqCst);
        }
        let _ = feed.items.send(Item::Picture(Arc::new(p)));
        Wish {
            bitrate: feed.viewers.lock().unwrap().values().copied().min(),
            key: feed.key.swap(false, Ordering::SeqCst),
        }
    }

    /// Sharing was turned off.
    pub fn screen_end(&self) {
        let _ = self.inner.screen.items.send(Item::End);
    }

    /// Send pictures until the viewer leaves, sharing ends or the permission is taken back.
    pub(crate) async fn show_screen(
        &self,
        send: &mut SendStream,
        recv: &mut RecvStream,
        viewer: &str,
    ) -> Result<()> {
        let feed = &self.inner.screen;
        let me = Viewer(feed, feed.next.fetch_add(1, Ordering::SeqCst));
        let mut items = feed.items.subscribe();
        let pace = Mutex::new(Pace::new(Instant::now()));
        let note = |rate| feed.viewers.lock().unwrap().insert(me.1, rate);
        note(FIRST);
        feed.key.store(true, Ordering::SeqCst);
        // Before files on the same connection.
        let _ = send.set_priority(1);

        let confirmations = async {
            let mut seq = [0u8; 8];
            while recv.read_exact(&mut seq).await.is_ok() {
                let mut p = pace.lock().unwrap();
                p.confirmed(u64::from_be_bytes(seq), Instant::now());
                note(p.bitrate);
            }
        };
        let permission = async {
            loop {
                tokio::time::sleep(RECHECK).await;
                let gone = pace.lock().unwrap().behind(Instant::now()) > GONE;
                if gone || self.authorize(viewer, Some(Cap::Screen)).await.is_err() {
                    return;
                }
            }
        };
        let pictures = async {
            let mut format = None;
            let mut seq = 0;
            loop {
                let p = match items.recv().await {
                    Ok(Item::Picture(p)) => p,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        pace.lock().unwrap().broken = true;
                        continue;
                    }
                    Ok(Item::End) | Err(_) => return Ok(()),
                };
                let verdict = pace.lock().unwrap().verdict(p.key, Instant::now());
                match verdict {
                    Verdict::Send => {}
                    Verdict::Skip => continue,
                    Verdict::NeedKey => {
                        feed.key.store(true, Ordering::SeqCst);
                        continue;
                    }
                }
                if format.as_ref() != Some(&p.format) {
                    let json = serde_json::to_vec(&p.format)?;
                    write_part(send, FORMAT, 0, 0, &json).await?;
                    format = Some(p.format.clone());
                }
                seq += 1;
                pace.lock().unwrap().sent(seq, Instant::now());
                let kind = if p.key { KEY } else { DELTA };
                write_part(send, kind, seq, p.ts, &p.data).await?;
            }
        };
        tokio::select! {
            _ = confirmations => Ok(()),
            _ = permission => Ok(()),
            r = pictures => r,
        }
    }

    // -- the viewer --------------------------------------------------------------

    /// Watch the screen of a phone. Works with phones up to 0.5.5 too, less smoothly.
    pub async fn watch_screen(&self, peer_id: &str) -> Result<Watching> {
        self.can_send(peer_id, Some(Cap::Screen))?;
        if self.about(peer_id).is_none() {
            self.ping(peer_id).await?;
        }
        let old = Watching {
            from: From::Asking {
                node: self.clone(),
                peer: peer_id.into(),
                after: -1,
                ready: VecDeque::new(),
            },
        };
        if !self.about(peer_id).is_some_and(|a| a.can("screen_stream")) {
            return Ok(old);
        }
        let req = Request::Screen {
            op: ScreenOp::Watch,
        };
        let addr = EndpointAddr::from(links::peer_id(peer_id)?);
        let (_, send, recv, busy) = self.call_open(addr, req).await?;
        Ok(Watching {
            from: From::Stream {
                send,
                recv,
                format: Format::default(),
                last: None,
                _busy: busy,
            },
        })
    }
}

/// Pictures of another device's screen. Dropping it ends the watching.
pub struct Watching {
    from: From,
}

enum From {
    Stream {
        send: SendStream,
        recv: RecvStream,
        format: Format,
        /// Handed over, to be confirmed when the next one is wanted.
        last: Option<u64>,
        _busy: links::Busy,
    },
    /// Up to 0.5.5: ask again and again, pictures come as text in JSON.
    Asking {
        node: Node,
        peer: String,
        after: i64,
        ready: VecDeque<Picture>,
    },
}

impl Watching {
    /// The next picture, `None` when sharing ended. Ask again only when the last one was dealt
    /// with: that is how the phone learns to slow down. Not to be cancelled half-way.
    pub async fn next(&mut self) -> Result<Option<Picture>> {
        match &mut self.from {
            From::Stream {
                send,
                recv,
                format,
                last,
                ..
            } => {
                if let Some(seq) = last.take() {
                    if send.write_all(&seq.to_be_bytes()).await.is_err() {
                        return Ok(None);
                    }
                }
                loop {
                    let mut head = [0u8; 21];
                    match recv.read(&mut head[..1]).await? {
                        Some(1) => {}
                        _ => return Ok(None),
                    }
                    recv.read_exact(&mut head[1..]).await?;
                    let num = |r: std::ops::Range<usize>| {
                        head[r].iter().fold(0u64, |n, b| n << 8 | *b as u64)
                    };
                    let (seq, ts, len) = (num(1..9), num(9..17), num(17..21));
                    if len > MAX_PICTURE as u64 {
                        bail!("the picture is too large");
                    }
                    let mut data = vec![0; len as usize];
                    recv.read_exact(&mut data).await?;
                    match head[0] {
                        FORMAT => *format = serde_json::from_slice(&data)?,
                        kind @ (KEY | DELTA) => {
                            *last = Some(seq);
                            return Ok(Some(Picture {
                                key: kind == KEY,
                                ts,
                                data,
                                format: format.clone(),
                            }));
                        }
                        _ => {} // from a newer version
                    }
                }
            }
            From::Asking {
                node,
                peer,
                after,
                ready,
            } => loop {
                if let Some(p) = ready.pop_front() {
                    return Ok(Some(p));
                }
                let v = node.screen(peer, ScreenOp::Video { after: *after }).await?;
                let format: Format = serde_json::from_value(v.clone()).unwrap_or_default();
                for f in v["frames"].as_array().into_iter().flatten() {
                    let text = f["data"].as_str().unwrap_or("");
                    *after = f["seq"].as_i64().unwrap_or(*after);
                    ready.push_back(Picture {
                        key: f["key"] == true,
                        ts: f["ts"].as_u64().unwrap_or(0),
                        data: base64::engine::general_purpose::STANDARD.decode(text)?,
                        format: format.clone(),
                    });
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 30 pictures a second over a line with `rtt` that carries `line` bits a second. Returns the
    /// average bitrate and the longest delay of a delivered picture in the second half.
    fn run(line: f64, rtt: u64, seconds: u64) -> (u32, Duration) {
        let start = Instant::now();
        let mut p = Pace::new(start);
        let (mut free, mut worst, mut sum) = (start, Duration::ZERO, 0u64);
        let mut acks: VecDeque<(u64, Instant, Duration)> = VecDeque::new();
        let mut key = true;
        for i in 0..seconds * 30 {
            let now = start + Duration::from_millis(i * 1000 / 30);
            while let Some((seq, at, took)) = acks.front().copied().filter(|a| a.1 <= now) {
                p.confirmed(seq, at);
                if i > seconds * 15 {
                    worst = worst.max(took);
                }
                acks.pop_front();
            }
            if i >= seconds * 15 {
                sum += p.bitrate as u64;
            }
            match p.verdict(key, now) {
                Verdict::Send => {
                    let bits = p.bitrate as f64 / 30.0 * if key { 4.0 } else { 0.9 };
                    free = free.max(now) + Duration::from_secs_f64(bits / line);
                    p.sent(i, now);
                    let there = free + Duration::from_millis(rtt);
                    acks.push_back((i, there, there - now));
                    key = i % 60 == 59;
                }
                Verdict::Skip => {}
                Verdict::NeedKey => key = true,
            }
        }
        ((sum / (seconds * 15)) as u32, worst)
    }

    #[test]
    fn quality_follows_the_line() {
        let (fast, delay) = run(100e6, 5, 30);
        assert_eq!(fast, MOST);
        assert!(delay < Duration::from_millis(50), "{delay:?}");
        for (line, rtt) in [(3e6, 60), (1e6, 150), (6e6, 20)] {
            let (rate, delay) = run(line, rtt, 60);
            assert!((rate as f64) < line * 1.1, "{rate} on {line}");
            assert!(rate as f64 > line * 0.25, "{rate} on {line}");
            let most = Duration::from_millis(rtt) + 2 * LATE;
            assert!(delay < most, "{delay:?} on {line}");
        }
    }

    #[test]
    fn a_gap_ends_with_a_complete_picture() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut p = Pace::new(t);
        assert_eq!(p.verdict(false, t), Verdict::NeedKey);
        assert_eq!(p.verdict(true, t), Verdict::Send);
        p.sent(1, t);
        p.confirmed(1, at(20));
        p.sent(2, at(100));
        assert_eq!(p.verdict(false, at(200)), Verdict::Send);
        assert_eq!(p.verdict(false, at(500)), Verdict::Skip);
        assert_eq!(p.verdict(true, at(510)), Verdict::Skip);
        p.confirmed(2, at(600));
        assert_eq!(p.verdict(false, at(610)), Verdict::NeedKey);
        assert_eq!(p.verdict(true, at(620)), Verdict::Send);
        assert_eq!(p.verdict(false, at(630)), Verdict::Send);
        assert!(p.bitrate < FIRST);
    }
}
