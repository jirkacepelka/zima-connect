//! A bare endpoint that speaks exactly the JSON written in a test, like another version of the app.
#![allow(dead_code)]
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr};
use serde_json::{json, Value};
use zima_connect_net::{Node, NodeConfig, ALPN};

pub const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub fn cfg(dir: &Path, name: &str) -> NodeConfig {
    NodeConfig {
        data_dir: dir.join(name).join("data"),
        download_dir: dir.join(name).join("dl"),
        device_name: name.into(),
        platform: "test".into(),
        internet: false,
        hub: None,
    }
}

pub fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("zc-versions-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

pub async fn endpoint() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap()
}

pub async fn write(s: &mut SendStream, v: &Value) {
    let data = serde_json::to_vec(v).unwrap();
    let len = (data.len() as u32).to_be_bytes();
    s.write_all(&len).await.unwrap();
    s.write_all(&data).await.unwrap();
}

pub async fn read(r: &mut RecvStream) -> Option<Value> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await.ok()?;
    let mut buf = vec![0u8; u32::from_be_bytes(len) as usize];
    r.read_exact(&mut buf).await.ok()?;
    serde_json::from_slice(&buf).ok()
}

/// One request the way every version sends it; `None` when the other side just hangs up.
pub async fn ask(ep: &Endpoint, to: &EndpointAddr, req: Value) -> Option<Value> {
    let conn = ep.connect(to.clone(), ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    write(&mut s, &req).await;
    s.finish().unwrap();
    tokio::time::timeout(Duration::from_secs(10), read(&mut r))
        .await
        .expect("no answer in time")
}

/// (address, secret) of a pairing code.
pub fn open_ticket(ticket: &str) -> (EndpointAddr, String) {
    let raw = B64.decode(ticket.strip_prefix("zc1-").unwrap()).unwrap();
    let v: Value = serde_json::from_slice(&raw).unwrap();
    (
        serde_json::from_value(v["addr"].clone()).unwrap(),
        v["secret"].as_str().unwrap().into(),
    )
}

pub fn ticket_for(ep: &Endpoint) -> String {
    let t = json!({ "addr": ep.addr(), "secret": "s" });
    format!("zc1-{}", B64.encode(t.to_string()))
}

/// Pair a bare endpoint with the node; returns the node's address and its answer.
pub async fn pair(ep: &Endpoint, node: &Node, extra: Value) -> (EndpointAddr, Value) {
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
pub async fn accept(ep: &Endpoint) -> (Connection, SendStream, RecvStream, Value) {
    let conn = ep.accept().await.unwrap().await.unwrap();
    let (s, mut r) = conn.accept_bi().await.unwrap();
    let req = read(&mut r).await.unwrap();
    (conn, s, r, req)
}

/// Answer one request and wait until the other side has read it.
pub async fn answer(ep: &Endpoint, reply: Value) -> Value {
    let (conn, mut s, _r, req) = accept(ep).await;
    write(&mut s, &reply).await;
    s.finish().unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    req
}

/// A bare endpoint as the household server: the node joins it.
pub async fn join(hub: &Endpoint, node: &Node) {
    use zima_connect_net::{Device, Role, SignedSnapshot, Snapshot, User};
    let snapshot = Snapshot {
        version: 1,
        household: "Home".into(),
        hub: hub.id().to_string(),
        users: vec![User {
            id: "u".into(),
            name: "Eva".into(),
            role: Role::Owner,
            hue: None,
        }],
        devices: vec![Device {
            id: node.id().to_string(),
            user_id: "u".into(),
            name: "a".into(),
            platform: "test".into(),
        }],
        rules: vec![],
        relay: None,
    };
    let signed = SignedSnapshot::sign(&snapshot, hub.secret_key()).unwrap();
    let code = json!({ "addr": hub.addr(), "secret": "s" });
    let code = format!("zch1-{}", B64.encode(code.to_string()));
    let reply = json!({ "t": "joined", "snapshot": signed });
    let (joined, _) = tokio::join!(node.join(&code, None), answer(hub, reply));
    joined.unwrap();
}

/// What a [`Server`] saw.
#[derive(Default)]
pub struct Seen {
    pub connections: std::sync::atomic::AtomicUsize,
    pub open: std::sync::Mutex<Vec<Connection>>,
    pub requests: std::sync::Mutex<Vec<Value>>,
}

impl Seen {
    pub fn connections(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Answer every request with `reply(request)`, any number of them on one connection.
pub fn serve(ep: &Endpoint, reply: fn(&Value) -> Value) -> std::sync::Arc<Seen> {
    let seen = std::sync::Arc::new(Seen::default());
    let (ep, s) = (ep.clone(), seen.clone());
    tokio::spawn(async move {
        while let Some(i) = ep.accept().await {
            let Ok(conn) = i.await else { continue };
            s.connections
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            s.open.lock().unwrap().push(conn.clone());
            let s = s.clone();
            tokio::spawn(async move {
                while let Ok((mut w, mut r)) = conn.accept_bi().await {
                    let s = s.clone();
                    tokio::spawn(async move {
                        let Some(req) = read(&mut r).await else {
                            return;
                        };
                        let a = reply(&req);
                        s.requests.lock().unwrap().push(req);
                        write(&mut w, &a).await;
                        let _ = w.finish();
                    });
                }
            });
        }
    });
    seen
}
