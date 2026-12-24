use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use crate::household::{AdminOp, SignedSnapshot};
use crate::mailbox::{Entry, Item};
use crate::shelf::{Audience, ShelfItem};

/// What another device asks of a phone's text messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SmsOp {
    /// The conversations, newest first.
    Threads,
    /// The messages of one conversation.
    Thread {
        id: String,
    },
    Send {
        to: String,
        body: String,
    },
}

/// What another device asks of a phone's line.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PhoneOp {
    /// Place a call to this number.
    Dial { number: String },
    /// Pick up the ringing call.
    Answer,
    /// Turn the ringing call down.
    Decline,
    /// End the current call.
    HangUp,
    /// Mute or unmute the phone's microphone.
    Mute { on: bool },
    /// Ask what the line is doing right now.
    State,
}

/// What another device asks of a phone's screen. Positions are fractions of the screen (0 to 1).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ScreenOp {
    /// What is shared right now: { sharing, control, width, height }.
    Status,
    /// Ask the phone's owner to start sharing (the phone shows a request).
    Ask,
    /// H.264 video: everything after picture number `after` (-1 = start with a key frame) as
    /// { codec, width, height, frames: [{ seq, key, ts, data (base64, Annex B) }] }.
    /// Waits a moment when nothing is new, so asking again at once streams.
    Video {
        after: i64,
    },
    /// The same as one continuous stream, see `screen.rs`. Needs "screen_stream".
    Watch,
    Tap {
        x: f32,
        y: f32,
    },
    /// Press and hold.
    Hold {
        x: f32,
        y: f32,
    },
    Swipe {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        ms: u32,
    },
    /// "back" | "home" | "recents" | "notifications"
    Key {
        name: String,
    },
}

/// What another device asks of the files a device shares (read-only). Paths start with `/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FilesOp {
    /// The entries of a folder as { entries: [{ name, dir, size, mtime }] }.
    List { path: String },
    /// { dir, size, mtime }
    Stat { path: String },
    /// A piece of a file as { size, eof, raw }, followed by `raw` raw bytes. For devices without
    /// "raw_files" it is { size, eof, data (base64) }, at most 768 kB at a time.
    Read { path: String, offset: u64, len: u64 },
}

/// Things one device can do on another by remote control.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum RemoteInput {
    Move {
        dx: i32,
        dy: i32,
    },
    /// "left" | "right" | "middle" | "double"
    Click {
        button: String,
    },
    Scroll {
        dy: i32,
    },
    Text {
        text: String,
    },
    /// "enter" | "backspace" | "esc" | "tab" | "left" | "right" | "up" | "down" | "space" | …
    Key {
        key: String,
    },
    /// "play_pause" | "next" | "prev" | "vol_up" | "vol_down" | "mute"
    Media {
        action: String,
    },
}

const MAX_MSG: u32 = 4 * 1024 * 1024;

/// How far this version's protocol got. 1 = everything up to 0.5.5, which does not say so.
///
/// To stay compatible: a new request, answer or operation gets a name in [`FEATURES`] and is sent
/// only to a device that announced it. A new optional field needs nothing, older versions skip it.
const LEVEL: u32 = 2;

/// What this version can do on top of level 1.
const FEATURES: &[&str] = &[
    // An unknown request is answered with an error instead of a closed connection.
    "unknown_reply",
    // Any number of requests on one connection, from both sides.
    "keep",
    // The server says when something changed ([`Request::Changed`]).
    "push",
    // Pieces of files as raw bytes after the answer ([`FilesOp::Read`]).
    "raw_files",
    // The screen as a continuous stream ([`ScreenOp::Watch`]).
    "screen_stream",
];

/// What another device said about its version, see [`crate::Node::about`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    pub level: u32,
    #[serde(default)]
    pub can: Vec<String>,
}

impl About {
    fn this_version() -> Self {
        Self {
            level: LEVEL,
            can: FEATURES.iter().map(|f| f.to_string()).collect(),
        }
    }

    pub fn can(&self, feature: &str) -> bool {
        self.can.iter().any(|c| c == feature)
    }

    /// The introduction in a message; `None` from older versions, and when it makes no sense.
    pub(crate) fn of(frame: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Intro {
            about: About,
        }
        let about = serde_json::from_slice::<Intro>(frame).ok()?.about;
        let sane = about.can.len() <= 256 && about.can.iter().all(|c| c.len() <= 64);
        sane.then_some(about)
    }
}

/// A message together with what this version can do. Older versions skip the extra field.
#[derive(Serialize)]
struct Introduced<'a, T> {
    #[serde(flatten)]
    msg: &'a T,
    about: About,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Request {
    // -- direct 1:1 pairing (works without any server) --
    Pair {
        secret: String,
        name: String,
        platform: String,
    },
    // -- device to device --
    Ping,
    Clipboard {
        text: String,
    },
    Ring,
    RingStop,
    /// Ask a phone for its text messages (the phone answers through the app).
    Sms {
        op: SmsOp,
    },
    /// A phone tells its owner's other devices that a text message arrived.
    SmsPush {
        address: String,
        name: Option<String>,
        body: String,
    },
    /// Use a phone's line (dial, answer, hang up); the phone's app answers.
    Phone {
        op: PhoneOp,
    },
    /// A phone tells its owner's other devices that its call state changed.
    PhonePush {
        state: String,
        number: String,
        name: Option<String>,
    },
    /// Browse the files another device shares; that device's app answers.
    Files {
        op: FilesOp,
    },
    /// Look at and control a phone's screen; the phone's app answers.
    Screen {
        op: ScreenOp,
    },
    /// Open a link on the other device.
    OpenUrl {
        url: String,
    },
    /// Battery level push.
    Battery {
        percent: u8,
        charging: bool,
    },
    Remote {
        input: RemoteInput,
    },
    Notify {
        app: String,
        title: String,
        body: String,
    },
    /// Followed by exactly `size` raw bytes on the same stream.
    File {
        name: String,
        size: u64,
    },
    // -- device to hub --
    Join {
        code: String,
        name: String,
        platform: String,
        user_name: Option<String>,
    },
    Sync {
        have: u64,
    },
    Admin {
        op: AdminOp,
    },
    /// Server to device: something changed or waits for you, come and look. Needs "push".
    Changed,
    /// This device leaves the household (removes itself from the server).
    Leave,
    /// This device got a new name.
    Rename {
        name: String,
    },
    /// The person using this device picked a colour for themselves.
    Color {
        hue: u16,
    },
    // -- shelf (hub) --
    /// Followed by exactly `size` raw bytes.
    ShelfPut {
        name: String,
        size: u64,
        #[serde(default)]
        audience: Audience,
    },
    ShelfList,
    /// Followed (in the reply) by the raw bytes.
    ShelfGet {
        id: String,
    },
    ShelfDelete {
        id: String,
    },
    // -- offline queue (hub) --
    /// Leave an item for an offline device. Files are followed by raw bytes.
    Deposit {
        to: String,
        item: Item,
    },
    Inbox,
    /// Followed (in the reply) by the raw bytes when the item is a file.
    Fetch {
        id: String,
    },
    Ack {
        id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Response {
    Ok,
    Json {
        value: serde_json::Value,
    },
    PairOk {
        name: String,
        platform: String,
    },
    Joined {
        snapshot: SignedSnapshot,
    },
    Snapshot {
        snapshot: SignedSnapshot,
    },
    NotModified,
    InviteCode {
        code: String,
    },
    Created {
        id: String,
    },
    Queued,
    Shelf {
        items: Vec<ShelfItem>,
    },
    ShelfItem {
        item: ShelfItem,
    },
    Inbox {
        entries: Vec<Entry>,
    },
    Entry {
        entry: Entry,
    },
    Err {
        /// For people, in English.
        message: String,
        /// For the program. Older versions do not send it and skip it.
        #[serde(default, skip_serializing_if = "Code::is_other")]
        code: Code,
    },
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// The devices do not know each other.
    NotPaired,
    /// The device does not belong to the household (any more).
    NotMember,
    /// The devices know each other, but this was not allowed.
    NotAllowed,
    /// The pairing or join code is wrong, used or expired.
    BadCode,
    NotFound,
    /// Too large, or there is no room.
    Full,
    /// The app on the other device did not answer in time.
    NoAnswer,
    UnknownRequest,
    /// Everything else, also codes from newer versions.
    #[default]
    #[serde(other)]
    Other,
}

impl Code {
    fn is_other(&self) -> bool {
        *self == Code::Other
    }
}

/// The other device answered, and the answer was no. In an `anyhow::Error` it can be found with
/// `downcast_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: Code,
    pub message: String,
}

impl Refused {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        let message = message.into();
        Self { code, message }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

impl From<Refused> for Response {
    fn from(r: Refused) -> Self {
        Response::Err {
            message: r.message,
            code: r.code,
        }
    }
}

impl Response {
    pub fn refuse(code: Code, message: impl Into<String>) -> Self {
        Refused::new(code, message).into()
    }

    /// The answer for an operation that failed; its code is kept.
    pub fn failed(e: anyhow::Error) -> Self {
        match e.downcast::<Refused>() {
            Ok(r) => r.into(),
            Err(e) => Self::refuse(Code::Other, e.to_string()),
        }
    }
}

pub async fn write_msg<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, msg: &T) -> Result<()> {
    let data = serde_json::to_vec(msg)?;
    w.write_all(&(data.len() as u32).to_be_bytes()).await?;
    w.write_all(&data).await?;
    Ok(())
}

/// [`write_msg`] that also says what this version can do.
pub async fn write_introduced<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    msg: &T,
) -> Result<()> {
    let about = About::this_version();
    write_msg(w, &Introduced { msg, about }).await
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    read_frame_within(r, Duration::MAX).await
}

/// Give up when nothing (or almost nothing) comes for `pause`.
pub async fn read_frame_within<R: AsyncRead + Unpin>(
    r: &mut R,
    pause: Duration,
) -> Result<Vec<u8>> {
    let slow = |_| anyhow!("the message did not arrive in time");
    let mut len = [0u8; 4];
    timeout(pause, r.read_exact(&mut len))
        .await
        .map_err(slow)??;
    let len = u32::from_be_bytes(len);
    if len > MAX_MSG {
        bail!("message too large");
    }
    // Memory grows with what really arrives, not with what was announced.
    let (mut buf, len) = (Vec::new(), len as usize);
    while buf.len() < len {
        let have = buf.len();
        buf.resize(len.min(have + 64 * 1024), 0);
        let part = r.read_exact(&mut buf[have..]);
        timeout(pause, part).await.map_err(slow)??;
    }
    Ok(buf)
}

/// `None`: a well-formed message that this version does not know.
pub fn parse<T: DeserializeOwned>(frame: &[u8]) -> Result<Option<T>> {
    #[derive(Deserialize)]
    struct Tag {
        #[serde(rename = "t")]
        _t: String,
    }
    match serde_json::from_slice(frame) {
        Ok(m) => Ok(Some(m)),
        Err(_) if serde_json::from_slice::<Tag>(frame).is_ok() => Ok(None),
        Err(e) => Err(e.into()),
    }
}
