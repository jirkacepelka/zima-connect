//! The server tells its devices about a change at once; they do not have to keep asking.
mod raw;

use std::time::{Duration, Instant};

use raw::*;
use serde_json::{json, Value};
use zima_connect_net::{AdminOp, Delivery, Event, Node};

async fn hub(t: &std::path::Path) -> Node {
    let mut c = cfg(t, "hub");
    c.hub = Some("Home".into());
    Node::start(c).await.unwrap()
}

async fn invite(hub: &Node, name: &str) -> String {
    let op = AdminOp::CreateInvite {
        user_id: None,
        new_user_name: Some(name.into()),
    };
    hub.hub_admin(op).await.unwrap().unwrap()
}

/// Wait for `HouseholdUpdated` with this membership; how long it took.
async fn updated(rx: &mut tokio::sync::broadcast::Receiver<Event>, want: bool) -> Duration {
    let t = Instant::now();
    let wait = async {
        loop {
            if let Event::HouseholdUpdated { member } = rx.recv().await.unwrap() {
                if member == want {
                    return;
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("told in time");
    t.elapsed()
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_arrive_at_once() {
    let t = tmp("push");
    let hub = hub(&t).await;
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    a.join(&invite(&hub, "Eva").await, None).await.unwrap();
    // Joining from another device is already such a change.
    let mut rx = a.subscribe();
    b.join(&invite(&hub, "Jan").await, None).await.unwrap();
    updated(&mut rx, true).await;
    assert_eq!(a.contacts().len(), 1);

    // By another device, and by the administrator of the server.
    // (After the first look around, which every device does by itself 2 s after the start.)
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut rx = a.subscribe();
    b.rename_device("new name").await.unwrap();
    updated(&mut rx, true).await;
    assert_eq!(a.contacts()[0].name, "new name");
    let mut rx = b.subscribe();
    let id = b.id().to_string();
    hub.hub_admin(AdminOp::RemoveDevice { id }).await.unwrap();
    updated(&mut rx, false).await;
    assert!(!b.is_joined());
}

/// A device that is linked to the server but not reachable directly gets its item right away.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_item_is_announced() {
    let t = tmp("item");
    let hub = hub(&t).await;
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    a.join(&invite(&hub, "Eva").await, None).await.unwrap();
    let ep = endpoint().await;
    let code = invite(&hub, "Jan").await;
    let raw = base64::Engine::decode(&B64, code.strip_prefix("zch1-").unwrap()).unwrap();
    let code: Value = serde_json::from_slice(&raw).unwrap();
    let addr: iroh::EndpointAddr = serde_json::from_value(code["addr"].clone()).unwrap();
    let conn = ep.connect(addr, zima_connect_net::ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    let about = json!({ "level": 2, "can": ["keep", "push"] });
    let join = json!({ "t": "join", "code": code["secret"], "name": "raw", "platform": "test", "about": about });
    write(&mut s, &join).await;
    s.finish().unwrap();
    assert_eq!(read(&mut r).await.unwrap()["t"], "joined");

    a.sync().await.unwrap();
    let told = async {
        loop {
            let (mut w, mut r) = conn.accept_bi().await.unwrap();
            let req = read(&mut r).await.unwrap();
            write(&mut w, &json!({ "t": "ok", "about": about })).await;
            w.finish().unwrap();
            if req["t"] == "changed" {
                return;
            }
        }
    };
    let raw_id = ep.id().to_string();
    let send = a.send_clipboard(&raw_id, "hi".into());
    let (d, told) = tokio::join!(send, tokio::time::timeout(Duration::from_secs(15), told));
    assert_eq!(d.unwrap(), Delivery::Queued);
    told.expect("announced");
}

/// Only the own server may send a device to look for changes.
#[tokio::test(flavor = "multi_thread")]
async fn others_cannot_wake_a_device() {
    let node = Node::start(cfg(&tmp("wake"), "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &node, json!({})).await;
    let a = ask(&ep, &addr, json!({ "t": "changed" })).await.unwrap();
    assert_eq!(a["t"], "err");
}
