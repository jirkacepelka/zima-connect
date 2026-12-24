//! JNI bridge for the Android app.
//!
//! The whole API is two functions so there is no code generation to keep in sync:
//!
//! * `Native.call(method, argsJson) -> resultJson` — `{"ok": …}` or `{"err": "…"}`
//! * `Native.nextEvent(timeoutMs) -> eventJson | ""` — incoming clipboard, files, notifications…
//!
//! Both block, so Kotlin calls them from a background dispatcher.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::JNIEnv;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::runtime::Runtime;
use tokio::sync::broadcast;
use zima_connect_net::localsend::{self, LocalSend, LsEvent};
use zima_connect_net::{next_event as next_event_of, Next};
use zima_connect_net::{
    AdminOp, Cap, Event, Format, Node, NodeConfig, Picture, RemoteInput, SmsOp,
};

static RT: OnceLock<Runtime> = OnceLock::new();
static NODE: OnceLock<Node> = OnceLock::new();
static LS: OnceLock<LocalSend> = OnceLock::new();
static LS_EVENTS: OnceLock<tokio::sync::Mutex<broadcast::Receiver<LsEvent>>> = OnceLock::new();
static EVENTS: OnceLock<Mutex<broadcast::Receiver<Event>>> = OnceLock::new();

fn rt() -> &'static Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

fn ls() -> anyhow::Result<&'static LocalSend> {
    LS.get()
        .ok_or_else(|| anyhow::anyhow!("LocalSend is not running"))
}

fn node() -> anyhow::Result<&'static Node> {
    NODE.get()
        .ok_or_else(|| anyhow::anyhow!("node not started"))
}

#[derive(Deserialize, Default)]
struct Args {
    #[serde(default)]
    data_dir: String,
    #[serde(default)]
    download_dir: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    user_name: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    app: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    op: Option<AdminOp>,
    #[serde(default)]
    input: Option<RemoteInput>,
    #[serde(default)]
    seconds: u64,
    #[serde(default)]
    percent: u8,
    #[serde(default)]
    hue: u16,
    #[serde(default)]
    call_id: u64,
    #[serde(default)]
    sms_op: Option<SmsOp>,
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    charging: bool,
    #[serde(default)]
    accept: bool,
    #[serde(default)]
    caps: Option<Vec<Cap>>,
}

/// Run one API call. Public so it can be tested on the desktop.
pub fn call(method: &str, args_json: &str) -> String {
    let result = rt().block_on(async { dispatch(method, args_json).await });
    match result {
        Ok(v) => json!({ "ok": v }).to_string(),
        Err(e) => json!({ "err": format!("{e:#}") }).to_string(),
    }
}

async fn dispatch(method: &str, args_json: &str) -> anyhow::Result<Value> {
    let a: Args = if args_json.trim().is_empty() {
        Args::default()
    } else {
        serde_json::from_str(args_json)?
    };

    if method == "init" {
        if let Some(n) = NODE.get() {
            return Ok(json!({ "id": n.id().to_string() }));
        }
        let n = Node::start(NodeConfig {
            data_dir: PathBuf::from(&a.data_dir),
            download_dir: PathBuf::from(&a.download_dir),
            device_name: a.device_name,
            platform: "android".into(),
            internet: true,
            hub: None,
        })
        .await?;
        let id = n.id().to_string();
        let problems = n.problems();
        n.set_active(false); // until the app is on the screen
        let _ = EVENTS.set(Mutex::new(n.subscribe()));
        let _ = NODE.set(n);
        return Ok(json!({ "id": id, "problems": problems }));
    }

    let n = node()?;
    Ok(match method {
        // LocalSend: show up for LocalSend users nearby and send to them.
        "ls_start" => {
            if LS.get().is_none() {
                let cfg = |port: u16| localsend::Config {
                    data_dir: PathBuf::from(&a.data_dir),
                    receive_dir: PathBuf::from(&a.download_dir),
                    alias: a.device_name.clone(),
                    model: "Android".into(),
                    device_type: "mobile".into(),
                    port,
                    discovery: true,
                };
                let ls = match LocalSend::start(cfg(localsend::PORT)).await {
                    Ok(l) => l,
                    Err(_) => LocalSend::start(cfg(0)).await?,
                };
                let _ = LS_EVENTS.set(tokio::sync::Mutex::new(ls.subscribe()));
                let _ = LS.set(ls);
            }
            Value::Null
        }
        "ls_peers" => serde_json::to_value(ls()?.peers())?,
        // Be visible to LocalSend users nearby for this many seconds; 0 hides the phone.
        "ls_show" => {
            ls()?.show_for(Duration::from_secs(a.seconds));
            Value::Null
        }
        // Seconds left, or null.
        "ls_visible" => serde_json::to_value(ls()?.visible_for().map(|d| d.as_secs()))?,
        "ls_look" => {
            ls()?.look_around();
            Value::Null
        }
        "ls_send" => {
            let l = ls()?;
            let peer = l
                .peers()
                .into_iter()
                .find(|p| p.fingerprint == a.id)
                .ok_or_else(|| anyhow::anyhow!("that device is no longer nearby"))?;
            let paths: Vec<PathBuf> = a
                .path
                .split('\n')
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
            l.send(&peer, &paths).await?;
            Value::Null
        }
        "ls_decide" => {
            ls()?.decide(&a.id, a.accept)?;
            Value::Null
        }
        // Waits (up to 30 s) for the next LocalSend event; null when none came.
        "ls_event" => {
            let rx = LS_EVENTS
                .get()
                .ok_or_else(|| anyhow::anyhow!("LocalSend is not running"))?;
            let mut rx = rx.lock().await;
            match tokio::time::timeout(Duration::from_secs(30), next_event_of(&mut rx)).await {
                Ok(Some(Next::Event(ev))) => serde_json::to_value(ev)?,
                Ok(Some(Next::Missed(n))) => lagged(n),
                _ => Value::Null,
            }
        }
        "contacts" => serde_json::to_value(n.contacts())?,
        "household" => match (n.household_info(), n.household_snapshot()) {
            (Some(info), Some(snapshot)) => json!({ "info": info, "snapshot": snapshot }),
            _ => Value::Null,
        },
        "ping" => {
            let d = tokio::time::timeout(Duration::from_secs(3), n.ping(&a.id)).await??;
            json!({ "rtt_ms": d.as_millis() as u64 })
        }
        "join" => {
            let info = n.join(a.code.trim(), a.user_name).await?;
            json!(info.household)
        }
        "leave" => {
            n.leave_household_async().await;
            Value::Null
        }
        "admin" => {
            let op = a.op.ok_or_else(|| anyhow::anyhow!("missing op"))?;
            json!(n.admin(op).await?)
        }
        "pairing_code" => json!(n.pairing_ticket().await?),
        "pair" => json!(n.pair(a.code.trim()).await?.name),
        // What a directly paired device may do on this phone.
        "peer_caps" => {
            let caps = a.caps.ok_or_else(|| anyhow::anyhow!("missing caps"))?;
            n.set_peer_caps(&a.id, caps)?;
            Value::Null
        }
        "unpair" => {
            n.unpair(&a.id)?;
            Value::Null
        }
        "send_clipboard" => serde_json::to_value(n.send_clipboard(&a.id, a.text).await?)?,
        "send_file" => serde_json::to_value(n.send_file(&a.id, Path::new(&a.path)).await?)?,
        "send_notification" => serde_json::to_value(
            n.send_notification(&a.id, &a.app, &a.title, &a.body)
                .await?,
        )?,
        "ring" => {
            n.ring(&a.id).await?;
            Value::Null
        }
        "ring_stop" => {
            n.ring_stop(&a.id).await?;
            Value::Null
        }
        "rename_device" => {
            n.rename_device(&a.device_name).await?;
            Value::Null
        }
        // The phone answers a request about the files it shares.
        "files_reply" => {
            n.files_reply(a.call_id, a.value.unwrap_or(Value::Null))?;
            Value::Null
        }
        // Sharing the screen was turned off.
        "screen_end" => {
            n.screen_end();
            Value::Null
        }
        // The phone answers a request about its screen.
        "screen_reply" => {
            n.screen_reply(a.call_id, a.value.unwrap_or(Value::Null))?;
            Value::Null
        }
        // The phone answers a request another device made of its line.
        "phone_reply" => {
            n.phone_reply(a.call_id, a.value.unwrap_or(Value::Null))?;
            Value::Null
        }
        // The phone tells another device that its call state changed.
        "phone_push" => {
            n.phone_push(&a.id, &a.title, &a.path, a.user_name.clone())
                .await?;
            Value::Null
        }
        // The phone answers a question another device asked about its text messages.
        "sms_reply" => {
            n.sms_reply(a.call_id, a.value.unwrap_or(Value::Null))?;
            Value::Null
        }
        "sms_push" => {
            n.sms_push(&a.id, &a.path, a.user_name.clone(), &a.text)
                .await?;
            Value::Null
        }
        "sms" => {
            let op = a.sms_op.ok_or_else(|| anyhow::anyhow!("missing op"))?;
            n.sms(&a.id, op).await?
        }
        "set_color" => {
            n.set_my_color(a.hue).await?;
            Value::Null
        }
        "send_url" => {
            n.send_url(&a.id, &a.text).await?;
            Value::Null
        }
        "send_battery" => {
            n.send_battery(&a.id, a.percent, a.charging).await?;
            Value::Null
        }
        "send_remote" => {
            let input = a.input.ok_or_else(|| anyhow::anyhow!("missing input"))?;
            n.send_remote(&a.id, input).await?;
            Value::Null
        }
        "shelf_list" => serde_json::to_value(n.shelf_list().await?)?,
        "shelf_put" => serde_json::to_value(n.shelf_put(Path::new(&a.path)).await?)?,
        "shelf_get" => json!(n.shelf_get(&a.id).await?.to_string_lossy()),
        // Download into `path` (the app's cache folder) for previews.
        "shelf_cache" => json!(n
            .shelf_get_in(&a.id, Path::new(&a.path))
            .await?
            .to_string_lossy()),
        "shelf_delete" => {
            n.shelf_delete(&a.id).await?;
            Value::Null
        }
        // Is the app on the screen? Then the server may announce changes over an open connection.
        "active" => {
            n.set_active(a.accept);
            Value::Null
        }
        "pull_inbox" => json!(n.pull_inbox().await?),
        other => anyhow::bail!("unknown method {other}"),
    })
}

/// Events were lost because the app was too slow: it should load its state again.
fn lagged(missed: u64) -> Value {
    json!({ "kind": "lagged", "missed": missed })
}

/// Wait up to `timeout_ms` for the next event; `None` on timeout.
pub fn next_event(timeout_ms: u64) -> Option<String> {
    let rx = EVENTS.get()?;
    let mut rx = rx.lock().ok()?;
    rt().block_on(async {
        match tokio::time::timeout(Duration::from_millis(timeout_ms), next_event_of(&mut rx)).await
        {
            Ok(Some(Next::Event(ev))) => serde_json::to_string(&ev).ok(),
            Ok(Some(Next::Missed(n))) => Some(lagged(n).to_string()),
            _ => None,
        }
    })
}

fn get(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(|j| j.into()).unwrap_or_default()
}

fn out(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_dev_zimaconnect_Native_call(
    mut env: JNIEnv,
    _class: JClass,
    method: JString,
    args: JString,
) -> jstring {
    let m = get(&mut env, &method);
    let a = get(&mut env, &args);
    let r = std::panic::catch_unwind(|| call(&m, &a))
        .unwrap_or_else(|_| json!({ "err": "internal error" }).to_string());
    out(&mut env, &r)
}

/// The next picture of the phone's screen. Returns what the viewers need from the encoder: the
/// bitrate in the lower 32 bits (0 = nobody watches), above them 1 for "a key frame now".
pub fn screen_picture(p: Picture) -> i64 {
    let Ok(n) = node() else { return 0 };
    let w = n.screen_picture(p);
    w.bitrate.unwrap_or(0) as i64 | (w.key as i64) << 32
}

#[no_mangle]
pub extern "system" fn Java_dev_zimaconnect_Native_screenPicture(
    mut env: JNIEnv,
    _class: JClass,
    data: JByteArray,
    key: jboolean,
    ts: jlong,
    codec: JString,
    width: jint,
    height: jint,
) -> jlong {
    let codec = get(&mut env, &codec);
    let Ok(data) = env.convert_byte_array(&data) else {
        return 0;
    };
    let p = Picture {
        key: key != 0,
        ts: ts.max(0) as u64,
        data,
        format: Format {
            codec,
            width: width.max(0) as u32,
            height: height.max(0) as u32,
        },
    };
    std::panic::catch_unwind(|| screen_picture(p)).unwrap_or(0)
}

#[no_mangle]
pub extern "system" fn Java_dev_zimaconnect_Native_nextEvent(
    mut env: JNIEnv,
    _class: JClass,
    timeout_ms: jlong,
) -> jstring {
    let r = std::panic::catch_unwind(|| next_event(timeout_ms.max(0) as u64))
        .ok()
        .flatten()
        .unwrap_or_default();
    out(&mut env, &r)
}
