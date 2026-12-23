//! Devices with different versions of the app: an unknown request gets an answer, and each side
//! learns what the other one can do. The "other version" here is a bare endpoint that speaks
//! exactly the JSON written in the test.
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr};
use serde_json::{json, Value};
use zima_connect_net::{Event, Node, NodeConfig, ALPN};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

fn cfg(dir: &Path, name: &str) -> NodeConfig {
    NodeConfig {
        data_dir: dir.join(name).join("data"),
        download_dir: dir.join(name).join("dl"),
        device_name: name.into(),
        platform: "test".into(),
        internet: false,
        hub: None,
    }
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("zc-versions-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap()
}

async fn write(s: &mut SendStream, v: &Value) {
    let data = serde_json::to_vec(v).unwrap();
    let len = (data.len() as u32).to_be_bytes();
    s.write_all(&len).await.unwrap();
    s.write_all(&data).await.unwrap();
}

async fn read(r: &mut RecvStream) -> Option<Value> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await.ok()?;
    let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
    r.read_exact(&mut buf).await.ok()?;
    serde_json::from_slice(&buf).ok()
}

/// One request the way every version sends it; `None` when the other side just hangs up.
async fn ask(ep: &Endpoint, to: &EndpointAddr, req: Value) -> Option<Value> {
    let conn = ep.connect(to.clone(), ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    write(&mut s, &req).await;
    s.finish().unwrap();
    tokio::time::timeout(Duration::from_secs(10), read(&mut r))
        .await
        .expect("no answer in time")
}

/// (address, secret) of a pairing code.
fn open_ticket(ticket: &str) -> (EndpointAddr, String) {
    let raw = B64.decode(ticket.strip_prefix("zc1-").unwrap()).unwrap();
    let v: Value = serde_json::from_slice(&raw).unwrap();
    (
        serde_json::from_value(v["addr"].clone()).unwrap(),
        v["secret"].as_str().unwrap().into(),
    )
}

fn ticket_for(ep: &Endpoint) -> String {
    let t = json!({ "addr": ep.addr(), "secret": "s" });
    format!("zc1-{}", B64.encode(t.to_string()))
}

/// Pair a bare endpoint with the node; returns the node's address and its answer.
async fn pair(ep: &Endpoint, node: &Node, extra: Value) -> (EndpointAddr, Value) {
    let (addr, secret) = open_ticket(&node.pairing_ticket().await.unwrap());
    let mut req = json!({ "t": "pair", "secret": secret, "name": "raw", "platform": "test" });
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    let answer = ask(ep, &addr, req).await.expect("pairing answered");
    assert_eq!(answer["t"], "pair_ok");
    (addr, answer)
}

/// Accept one request.
async fn accept(ep: &Endpoint) -> (Connection, SendStream, RecvStream, Value) {
    let conn = ep.accept().await.unwrap().await.unwrap();
    let (s, mut r) = conn.accept_bi().await.unwrap();
    let req = read(&mut r).await.unwrap();
    (conn, s, r, req)
}

/// Answer one request and wait until the other side has read it.
async fn answer(ep: &Endpoint, reply: Value) -> Value {
    let (conn, mut s, _r, req) = accept(ep).await;
    write(&mut s, &reply).await;
    s.finish().unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    req
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_request_gets_an_answer() {
    let t = tmp("unknown");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &node, json!({})).await;
    // A request from the future, and a known one with an unknown operation.
    for req in [
        json!({ "t": "teleport", "where": "moon" }),
        json!({ "t": "sms", "op": { "op": "translate" } }),
    ] {
        let a = ask(&ep, &addr, req).await.expect("an answer");
        // `err` with a `message` is what every version understands.
        assert_eq!(a["t"], "err");
        let m = a["message"].as_str().unwrap();
        assert!(m.contains("newer version"), "{m}");
    }
    // Nonsense is no request; and the node still works.
    assert!(ask(&ep, &addr, json!([1, 2])).await.is_none());
    assert_eq!(
        ask(&ep, &addr, json!({ "t": "ping" })).await.unwrap()["t"],
        "ok"
    );
}

/// The answer also arrives when the unknown request is followed by a lot of data.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_request_with_data_is_stopped_at_once() {
    let t = tmp("data");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &node, json!({})).await;
    let conn = ep.connect(addr, ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    write(&mut s, &json!({ "t": "hologram", "size": 50_000_000 })).await;
    let sending = async {
        let block = vec![0u8; 1 << 20];
        while s.write_all(&block).await.is_ok() {}
    };
    tokio::time::timeout(Duration::from_secs(3), sending)
        .await
        .expect("told to stop");
    assert_eq!(read(&mut r).await.expect("an answer")["t"], "err");
}

#[tokio::test(flavor = "multi_thread")]
async fn both_sides_learn_what_the_other_can_do() {
    let t = tmp("about");
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    let (aid, bid) = (a.id().to_string(), b.id().to_string());
    assert!(a.about(&bid).is_none());
    b.pair(&a.pairing_ticket().await.unwrap()).await.unwrap();
    for about in [a.about(&bid), b.about(&aid)] {
        let about = about.expect("known after the first exchange");
        assert!(about.level >= 2);
        assert!(about.can("unknown_reply"));
        assert!(!about.can("teleport"));
    }
}

/// An older version ignores what it does not know, and is recognised by saying nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_version_keeps_working() {
    let t = tmp("older");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let id = ep.id().to_string();
    let mut events = node.subscribe();
    let (addr, _) = pair(&ep, &node, json!({})).await;
    let text = json!({ "t": "clipboard", "text": "hi" });
    assert_eq!(ask(&ep, &addr, text).await.unwrap()["t"], "ok");
    assert!(matches!(events.recv().await, Ok(Event::Paired { .. })));
    assert!(matches!(events.recv().await, Ok(Event::Clipboard { .. })));
    assert!(node.about(&id).is_none());

    // The other direction: the old fields are where they always were.
    let old = endpoint().await;
    let oid = old.id().to_string();
    let ticket = ticket_for(&old);
    let reply = json!({ "t": "pair_ok", "name": "old", "platform": "test" });
    let (paired, req) = tokio::join!(node.pair(&ticket), answer(&old, reply));
    assert_eq!(paired.unwrap().name, "old");
    assert_eq!(req["t"], "pair");
    assert_eq!(req["secret"], "s");
    assert_eq!(req["name"], "a");
    assert!(node.about(&oid).is_none());
}

/// What a device says is refreshed: after going back to an older version it is not trusted.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_word_counts() {
    let t = tmp("last");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let id = ep.id().to_string();
    let about = json!({ "about": { "level": 7, "can": ["teleport"], "more": 1 } });
    let (addr, answer) = pair(&ep, &node, about).await;
    assert!(answer["about"]["level"].as_u64().unwrap() >= 2);
    assert_eq!(node.about(&id).unwrap().level, 7);
    assert!(node.about(&id).unwrap().can("teleport"));
    ask(&ep, &addr, json!({ "t": "ping" })).await.unwrap();
    assert!(node.about(&id).is_none());
    // A damaged or absurd introduction does not spoil the request.
    for about in [json!("x"), json!({ "level": 3, "can": vec!["x"; 5000] })] {
        let a = ask(&ep, &addr, json!({ "t": "ping", "about": about })).await;
        assert_eq!(a.unwrap()["t"], "ok");
        assert!(node.about(&id).is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_learns_and_leaves_nothing() {
    let t = tmp("stranger");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = open_ticket(&node.pairing_ticket().await.unwrap());
    let about = json!({ "level": 7, "can": [] });
    let a = ask(&ep, &addr, json!({ "t": "ping", "about": about }))
        .await
        .unwrap();
    assert_eq!(a["t"], "err");
    assert!(a.get("about").is_none());
    assert!(node.about(&ep.id().to_string()).is_none());
}

/// Hanging up without an answer (older versions) and an unknown answer (newer ones) are explained.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_is_told_about_different_versions() {
    let t = tmp("told");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let ticket = ticket_for(&ep);
    // The end of the answer may arrive before the end of the connection, or together with it.
    for stream_first in [true, false] {
        let hang_up = async {
            let (conn, mut s, ..) = accept(&ep).await;
            if stream_first {
                s.finish().unwrap();
                let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            }
            conn.close(0u32.into(), b"");
        };
        let (r, ()) = tokio::join!(node.pair(&ticket), hang_up);
        let m = r.unwrap_err().to_string();
        assert!(m.contains("older version"), "{m}");
    }

    let (r, _) = tokio::join!(node.pair(&ticket), answer(&ep, json!({ "t": "maybe" })));
    let m = r.unwrap_err().to_string();
    assert!(m.contains("newer version"), "{m}");

    // The usual errors stay as they were.
    let refused = json!({ "t": "err", "message": "no" });
    let (r, _) = tokio::join!(node.pair(&ticket), answer(&ep, refused));
    assert_eq!(r.unwrap_err().to_string(), "pairing refused: no");
}

/// The server and its devices introduce themselves the same way.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_takes_part() {
    let t = tmp("server");
    let mut c = cfg(&t, "hub");
    c.hub = Some("Home".into());
    let hub = Node::start(c).await.unwrap();
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let code = hub
        .hub_admin(zima_connect_net::AdminOp::CreateInvite {
            user_id: None,
            new_user_name: Some("Eva".into()),
        })
        .await
        .unwrap()
        .unwrap();
    a.join(&code, Some("Eva".into())).await.unwrap();
    assert!(a.about(&hub.id().to_string()).is_some());
    assert!(hub.about(&a.id().to_string()).is_some());
    a.sync().await.unwrap();
    assert!(a.about(&hub.id().to_string()).is_some());
}

/// Sending a big file to someone who stops it: the reason is read, not just "stopped".
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_sender_still_reads_the_answer() {
    let t = tmp("stopped");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let ep = endpoint().await;
    let ticket = ticket_for(&ep);
    let reply = json!({ "t": "pair_ok", "name": "raw", "platform": "test" });
    let (paired, _) = tokio::join!(node.pair(&ticket), answer(&ep, reply));
    let id = paired.unwrap().id;
    let big = t.join("big.bin");
    std::fs::write(&big, vec![0u8; 20_000_000]).unwrap();
    let refuse = async {
        let (conn, mut s, mut r, req) = accept(&ep).await;
        assert_eq!(req["t"], "file");
        r.stop(0u32.into()).unwrap();
        write(&mut s, &json!({ "t": "err", "message": "no room" })).await;
        s.finish().unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    };
    let (r, ()) = tokio::join!(node.send_file(&id, &big), refuse);
    assert_eq!(r.unwrap_err().to_string(), "no room");
}
