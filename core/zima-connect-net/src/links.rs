//! Connections to other devices: one lasting connection per device, used by both sides for any
//! number of requests, and which devices are online.
//!
//! Versions up to 0.5.5 answer one request per connection and do not announce "keep"; they get a
//! connection for each request as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use futures_util::future::join_all;
use futures_util::FutureExt;
use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream};
use iroh::{EndpointAddr, EndpointId};
use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;

use crate::proto::{parse, read_frame, write_introduced, About, Refused, Request, Response};
use crate::{ctx, seal, Body, Node, Unreachable, ALPN};

/// How long to wait for a connection, and for a sign that a request arrived.
const REACH: Duration = Duration::from_secs(8);
/// A connection that was silent for longer is checked before it gets a request. The other device
/// may have gone to sleep or moved to another network.
const FRESH: Duration = Duration::from_secs(10);
const CHECK: Duration = Duration::from_secs(3);
/// The side that made the connection closes it after this long without a request.
const IDLE: Duration = Duration::from_secs(120);
/// The same while the app is in the background on battery.
const IDLE_BACKGROUND: Duration = Duration::from_secs(5);
/// How long a device may take to say what it wants. Data after the request (files) has no limit.
pub(crate) const REQUEST: Duration = Duration::from_secs(10);
/// For an answer to a request that stays open (the app behind it may take 10 s).
const ANSWER: Duration = Duration::from_secs(15);
/// Connections from devices that are neither paired nor in the household (yet), all together,
/// and how long each may stay.
const STRANGERS: usize = 32;
/// Connections that did not prove yet who they come from.
const UNPROVEN: usize = 256;
const STRANGER: Duration = Duration::from_secs(30);
/// Connections from one known device. Versions up to 0.5.5 make one for each request.
const PER_DEVICE: usize = 64;
/// How often devices are checked while somebody looks at them.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// One connection.
pub(crate) struct Link {
    pub conn: Connection,
    dialed: bool,
    /// Stays open for more requests (both sides understand that).
    kept: AtomicBool,
    /// Streams in progress.
    busy: AtomicUsize,
    /// When the other side last asked or answered.
    seen: Mutex<Instant>,
}

impl Link {
    pub fn new(conn: Connection, dialed: bool) -> Arc<Self> {
        Arc::new(Self {
            conn,
            dialed,
            kept: AtomicBool::new(false),
            busy: AtomicUsize::new(0),
            seen: Mutex::new(Instant::now()),
        })
    }

    fn alive(&self) -> bool {
        self.conn.close_reason().is_none()
    }

    pub fn touch(&self) {
        *self.seen.lock().unwrap() = Instant::now();
    }

    fn silent(&self) -> Duration {
        self.seen.lock().unwrap().elapsed()
    }

    /// Mark a stream in progress until the result is dropped.
    pub fn busy(self: &Arc<Self>) -> Busy {
        self.busy.fetch_add(1, Ordering::SeqCst);
        Busy(self.clone())
    }
}

/// A stream in progress. A connection that is not kept ends with it.
pub(crate) struct Busy(Arc<Link>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
        if self.0.dialed && !self.0.kept.load(Ordering::SeqCst) {
            self.0.conn.close(0u32.into(), b"done");
        }
    }
}

/// Connecting to one device: one attempt at a time, and why the last one failed.
type Gate = Arc<tokio::sync::Mutex<Option<(Instant, String)>>>;

#[derive(Default)]
struct Watch {
    /// When somebody last looked. `None`: nobody does and nothing runs.
    wanted: Option<Instant>,
    /// Device -> round trip in ms, or `None` when it does not answer.
    devices: HashMap<String, Option<u64>>,
}

pub(crate) struct Links {
    unproven: Arc<Semaphore>,
    strangers: Semaphore,
    incoming: Mutex<HashMap<EndpointId, usize>>,
    open: Mutex<HashMap<EndpointId, Vec<Arc<Link>>>>,
    gates: Mutex<HashMap<EndpointId, Gate>>,
    watch: Mutex<Watch>,
    background: AtomicBool,
}

impl Default for Links {
    fn default() -> Self {
        Self {
            unproven: Arc::new(Semaphore::new(UNPROVEN)),
            strangers: Semaphore::new(STRANGERS),
            incoming: Mutex::default(),
            open: Mutex::default(),
            gates: Mutex::default(),
            watch: Mutex::default(),
            background: AtomicBool::new(false),
        }
    }
}

impl Links {
    pub fn is_active(&self) -> bool {
        !self.background.load(Ordering::SeqCst)
    }

    pub fn set_active(&self, active: bool) {
        self.background.store(!active, Ordering::SeqCst);
    }

    /// The newest working connection to each device.
    pub fn all(&self) -> Vec<Arc<Link>> {
        let g = self.open.lock().unwrap();
        g.values()
            .filter_map(|v| v.iter().rev().find(|l| l.alive()).cloned())
            .collect()
    }

    /// The newest working connection to a device.
    pub fn live(&self, id: &EndpointId) -> Option<Arc<Link>> {
        let g = self.open.lock().unwrap();
        g.get(id)?.iter().rev().find(|l| l.alive()).cloned()
    }

    pub fn close(&self, id: &EndpointId) {
        for l in self.open.lock().unwrap().remove(id).unwrap_or_default() {
            l.conn.close(0u32.into(), b"done");
        }
    }

    fn forget(&self, link: &Arc<Link>) {
        let id = link.conn.remote_id();
        let mut g = self.open.lock().unwrap();
        if let Some(v) = g.get_mut(&id) {
            v.retain(|l| !Arc::ptr_eq(l, link));
            if v.is_empty() {
                g.remove(&id);
                // Offline at once, not at the next check.
                if let Some(d) = self.watch.lock().unwrap().devices.get_mut(&id.to_string()) {
                    *d = None;
                }
            }
        }
    }
}

impl Node {
    fn can_keep(&self, id: &EndpointId) -> bool {
        self.about(&id.to_string()).is_some_and(|a| a.can("keep"))
    }

    /// Keep the connection for more requests from both sides.
    pub(crate) fn keep(&self, link: &Arc<Link>) {
        if link.kept.swap(true, Ordering::SeqCst) {
            return;
        }
        let links = &self.inner.links;
        links
            .open
            .lock()
            .unwrap()
            .entry(link.conn.remote_id())
            .or_default()
            .push(link.clone());
        if link.dialed {
            let (node, link) = (self.clone(), link.clone());
            tokio::spawn(async move { node.serve(&link).await });
        }
        let (node, link) = (self.clone(), link.clone());
        tokio::spawn(async move {
            while tokio::time::timeout(IDLE_BACKGROUND, link.conn.closed())
                .await
                .is_err()
            {
                let most = match node.inner.links.is_active() {
                    true => IDLE,
                    false => IDLE_BACKGROUND,
                };
                let idle = link.busy.load(Ordering::SeqCst) == 0 && link.silent() > most;
                let announces = node
                    .announcing_server()
                    .is_some_and(|l| Arc::ptr_eq(&l, &link));
                if link.dialed && idle && !announces {
                    link.conn.close(0u32.into(), b"idle");
                }
            }
            node.inner.links.forget(&link);
        });
    }

    async fn link_to(&self, addr: EndpointAddr) -> Result<Arc<Link>> {
        let id = addr.id;
        let links = &self.inner.links;
        if let Some(l) = links.live(&id) {
            if l.silent() < FRESH || self.answers(&l).await {
                return Ok(l);
            }
            l.conn.close(0u32.into(), b"lost");
        }
        let started = Instant::now();
        let gate = links.gates.lock().unwrap().entry(id).or_default().clone();
        let mut failed = gate.lock().await;
        // Somebody else may have connected, or failed to, while this waited.
        if let Some(l) = links.live(&id) {
            return Ok(l);
        }
        if let Some((_, why)) = failed.as_ref().filter(|(at, _)| *at > started) {
            return Err(Unreachable(why.clone()).into());
        }
        let connect = self.inner.endpoint.connect(addr, ALPN);
        let conn = match tokio::time::timeout(REACH, connect).await {
            Ok(Ok(c)) => c,
            other => {
                let why = match other {
                    Ok(Err(e)) => e.to_string(),
                    _ => "timeout".into(),
                };
                *failed = Some((Instant::now(), why.clone()));
                return Err(Unreachable(why).into());
            }
        };
        let link = Link::new(conn, true);
        if self.can_keep(&id) {
            self.keep(&link);
        }
        Ok(link)
    }

    /// Any answer will do, also a refusal.
    async fn answers(&self, link: &Arc<Link>) -> bool {
        let ping = self.converse(link, &Request::Ping, None);
        match tokio::time::timeout(CHECK, ping).await {
            Ok(Ok(_)) => true,
            Ok(Err(e)) => e.downcast_ref::<Refused>().is_some(),
            Err(_) => false,
        }
    }

    /// Ask and get the answer. A refusal is an error ([`Refused`]).
    pub(crate) async fn request(
        &self,
        addr: EndpointAddr,
        req: Request,
        body: Option<Body>,
    ) -> Result<Response> {
        Ok(self.call(addr, req, body).await?.0)
    }

    /// Like `request`, for answers followed by data. Keep `Busy` until the data is read.
    pub(crate) async fn call(
        &self,
        addr: EndpointAddr,
        req: Request,
        body: Option<Body>,
    ) -> Result<(Response, RecvStream, Busy)> {
        let link = self.link_to(addr).await?;
        let busy = link.busy();
        let (resp, recv) = self.converse(&link, &req, body).await?;
        self.keep_if_possible(&link);
        Ok((resp, recv, busy))
    }

    /// Like `call`, and go on sending on the same stream afterwards.
    pub(crate) async fn call_open(
        &self,
        addr: EndpointAddr,
        req: Request,
    ) -> Result<(Response, SendStream, RecvStream, Busy)> {
        let link = self.link_to(addr).await?;
        let busy = link.busy();
        let talk = async {
            let (mut send, mut recv) = ctx(link.conn.open_bi().await)?;
            write_introduced(&mut send, &req).await?;
            let resp = self.read_answer(&link, &mut recv).await?;
            Ok((resp, send, recv))
        };
        let (resp, send, recv) = tokio::time::timeout(ANSWER, talk)
            .await
            .unwrap_or_else(|_| Err(Unreachable("no answer".into()).into()))
            .map_err(|e| self.gone(&link, e))?;
        self.keep_if_possible(&link);
        Ok((resp, send, recv, busy))
    }

    fn keep_if_possible(&self, link: &Arc<Link>) {
        if self.can_keep(&link.conn.remote_id()) {
            self.keep(link);
        }
    }

    /// Ask over this connection or not at all.
    pub(crate) async fn ask(&self, link: &Arc<Link>, req: Request) -> Result<Response> {
        let _busy = link.busy();
        Ok(self.converse(link, &req, None).await?.0)
    }

    async fn converse(
        &self,
        link: &Arc<Link>,
        req: &Request,
        body: Option<Body>,
    ) -> Result<(Response, RecvStream)> {
        self.exchange(link, req, body)
            .await
            .map_err(|e| self.gone(link, e))
    }

    async fn exchange(
        &self,
        link: &Arc<Link>,
        req: &Request,
        body: Option<Body>,
    ) -> Result<(Response, RecvStream)> {
        let (mut send, mut recv) = ctx(link.conn.open_bi().await)?;
        write_introduced(&mut send, req).await?;
        let small = body.is_none();
        // The other side may answer (and stop listening) before it has everything.
        match send_body(&mut send, body).await {
            Ok(()) => ctx(send.finish())?,
            Err(e) => {
                let stopped = send.stopped().now_or_never();
                if !matches!(stopped, Some(Ok(Some(_)))) {
                    return Err(e);
                }
            }
        }
        // A device that vanished is noticed here, long before the connection times out. Once the
        // request has arrived the answer may take its time.
        let vanished = async {
            if !small || tokio::time::timeout(REACH, send.stopped()).await.is_ok() {
                std::future::pending::<()>().await;
            }
        };
        let resp = tokio::select! {
            r = self.read_answer(link, &mut recv) => r?,
            () = vanished => {
                link.conn.close(0u32.into(), b"lost");
                return Err(Unreachable("no answer".into()).into());
            }
        };
        Ok((resp, recv))
    }

    /// Tell a lost connection from other failures: then the item can wait on the server.
    fn gone(&self, link: &Link, e: anyhow::Error) -> anyhow::Error {
        if e.downcast_ref::<Refused>().is_some() || e.downcast_ref::<Unreachable>().is_some() {
            return e;
        }
        let known = self.about(&link.conn.remote_id().to_string()).is_some();
        match link.conn.close_reason() {
            // Older versions hang up for other reasons too.
            None => e,
            Some(ConnectionError::ApplicationClosed(_)) if !known => e,
            Some(why) => Unreachable(why.to_string()).into(),
        }
    }

    /// Read the answer to a request, and what the other side can do.
    async fn read_answer(&self, link: &Link, recv: &mut RecvStream) -> Result<Response> {
        let conn = &link.conn;
        let id = conn.remote_id().to_string();
        let frame = match read_frame(recv).await {
            Ok(f) => f,
            // Versions up to 0.5.5 hang up when they do not know the request.
            Err(e)
                if self.about(&id).is_none()
                    && (matches!(
                        conn.close_reason(),
                        Some(ConnectionError::ApplicationClosed(_))
                    ) || e
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof)) =>
            {
                bail!(
                    "the other device ended the connection without an answer. \
                     It may have an older version of Zima Connect"
                )
            }
            Err(e) => return Err(e),
        };
        link.touch();
        let Some(resp) = parse(&frame)? else {
            bail!("the other device has a newer version of Zima Connect. Update this one")
        };
        if let Response::Err { message, code } = resp {
            return Err(Refused { code, message }.into());
        }
        self.learn(&id, About::of(&frame));
        Ok(resp)
    }

    /// Is this device paired, in the household, or its server?
    fn knows(&self, id: &EndpointId) -> bool {
        let s = id.to_string();
        let member = |m: &crate::Membership| m.hub.id == *id || m.snapshot.device(&s).is_some();
        self.inner.store.lock().unwrap().contains(&s)
            || (self.inner.membership.lock().unwrap().as_ref()).is_some_and(member)
            || (self.inner.hub.as_ref()).is_some_and(|h| h.snapshot().device(&s).is_some())
    }

    pub(crate) fn spawn_accept_loop(&self) {
        let node = self.clone();
        tokio::spawn(async move {
            while let Some(incoming) = node.inner.endpoint.accept().await {
                let Ok(permit) = node.inner.links.unproven.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let node = node.clone();
                tokio::spawn(async move {
                    let proven = tokio::time::timeout(REQUEST, incoming).await;
                    drop(permit);
                    match proven {
                        Ok(Ok(conn)) => node.accepted(conn).await,
                        Ok(Err(e)) => tracing::debug!("incoming connection failed: {e:#}"),
                        Err(_) => {}
                    }
                });
            }
        });
    }

    async fn accepted(&self, conn: Connection) {
        let link = Link::new(conn, false);
        let id = link.conn.remote_id();
        if !self.knows(&id) {
            let Ok(_slot) = self.inner.links.strangers.try_acquire() else {
                link.conn.close(0u32.into(), b"busy");
                return;
            };
            // One request after another, until one makes it known (pairing, joining).
            let talk = async {
                while !self.knows(&id) {
                    let next = tokio::time::timeout(REQUEST, link.conn.accept_bi()).await;
                    let Ok(Ok((send, recv))) = next else {
                        return;
                    };
                    self.handle(&link, send, recv).await;
                }
            };
            let _ = tokio::time::timeout(STRANGER, talk).await;
            if !self.knows(&id) {
                // Let the last answer get there; nobody waits long for a silent one.
                let _ = tokio::time::timeout(Duration::from_millis(500), link.conn.closed()).await;
                link.conn.close(0u32.into(), b"");
                return;
            }
        }
        let incoming = &self.inner.links.incoming;
        {
            let mut g = incoming.lock().unwrap();
            let n = g.entry(id).or_default();
            if *n >= PER_DEVICE {
                link.conn.close(0u32.into(), b"too many connections");
                return;
            }
            *n += 1;
        }
        self.serve(&link).await;
        let mut g = incoming.lock().unwrap();
        if let Some(n) = g.get_mut(&id) {
            *n -= 1;
            if *n == 0 {
                g.remove(&id);
            }
        }
    }

    /// Answer the requests of the other side until the connection ends.
    async fn serve(&self, link: &Arc<Link>) {
        while let Ok((send, recv)) = link.conn.accept_bi().await {
            let (node, link) = (self.clone(), link.clone());
            tokio::spawn(async move { node.handle(&link, send, recv).await });
        }
    }

    async fn handle(&self, link: &Arc<Link>, send: SendStream, recv: RecvStream) {
        let _busy = link.busy();
        if let Err(e) = self.handle_stream(link, send, recv).await {
            tracing::debug!("request failed: {e:#}");
            // Versions up to 0.5.5 wait for the answer or the end of the connection.
            if !link.kept.load(Ordering::SeqCst) {
                link.conn.close(0u32.into(), b"");
            }
        }
    }

    // -- who is online -------------------------------------------------------------

    /// Devices that can be reached right now, with the round trip in ms. Returns at once except
    /// for devices it was not asked about before. While it is being called, the devices are
    /// checked in the background over their connections.
    pub async fn online(&self) -> HashMap<String, u64> {
        let ids: Vec<String> = self.contacts().into_iter().map(|c| c.id).collect();
        let (new, start) = {
            let mut w = self.inner.links.watch.lock().unwrap();
            let start = w.wanted.replace(Instant::now()).is_none();
            let new = ids.iter().filter(|i| !w.devices.contains_key(*i));
            (new.cloned().collect::<Vec<_>>(), start)
        };
        self.check(new).await;
        if start {
            let node = self.clone();
            tokio::spawn(async move { node.watch().await });
        }
        let w = self.inner.links.watch.lock().unwrap();
        ids.into_iter()
            .filter_map(|i| w.devices.get(&i).copied().flatten().map(|ms| (i, ms)))
            .collect()
    }

    async fn watch(&self) {
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            {
                let mut w = self.inner.links.watch.lock().unwrap();
                if w.wanted.is_none_or(|t| t.elapsed() > 3 * WATCH_EVERY) {
                    *w = Watch::default();
                    return;
                }
            }
            self.check(self.contacts().into_iter().map(|c| c.id).collect())
                .await;
        }
    }

    async fn check(&self, ids: Vec<String>) {
        join_all(ids.into_iter().map(|id| async move {
            let ms = match tokio::time::timeout(CHECK, self.ping(&id)).await {
                Ok(Ok(d)) => Some(d.as_millis() as u64),
                _ => None,
            };
            let mut w = self.inner.links.watch.lock().unwrap();
            w.devices.insert(id, ms);
        }))
        .await;
    }
}

async fn send_body(send: &mut SendStream, body: Option<Body>) -> Result<()> {
    match body {
        Some(Body::Plain(mut file, len)) => {
            let copied = tokio::io::copy(&mut file, send).await?;
            if copied != len {
                bail!("file changed while sending");
            }
        }
        Some(Body::Sealed {
            mut file,
            size,
            mut sealer,
        }) => {
            send.write_all(&sealer.header).await?;
            let mut remaining = size;
            let mut buf = vec![0u8; seal::CHUNK];
            loop {
                let n = remaining.min(seal::CHUNK as u64) as usize;
                file.read_exact(&mut buf[..n]).await?;
                remaining -= n as u64;
                let last = remaining == 0;
                send.write_all(&sealer.seal(&buf[..n], last)?).await?;
                if last {
                    break;
                }
            }
        }
        None => {}
    }
    Ok(())
}

pub(crate) fn peer_id(id: &str) -> Result<EndpointId> {
    id.parse().map_err(|e| anyhow!("bad peer id: {e}"))
}
