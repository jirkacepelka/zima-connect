//! One lasting connection per device, used by both sides; "online" follows from it.
mod raw;

use std::time::{Duration, Instant};

use raw::*;
use serde_json::{json, Value};
use zima_connect_net::{Event, Node, RemoteInput, ALPN};

fn today(req: &Value) -> Value {
    let about = json!({ "level": 2, "can": ["keep"] });
    match req["t"].as_str().unwrap() {
        "pair" => json!({ "t": "pair_ok", "name": "raw", "platform": "test", "about": about }),
        _ => json!({ "t": "ok", "about": about }),
    }
}

fn older(req: &Value) -> Value {
    let mut a = today(req);
    a.as_object_mut().unwrap().remove("about");
    a
}

fn step() -> RemoteInput {
    RemoteInput::Move { dx: 1, dy: 0 }
}

#[tokio::test(flavor = "multi_thread")]
async fn all_requests_share_one_connection() {
    let node = Node::start(cfg(&tmp("one"), "a")).await.unwrap();
    let ep = endpoint().await;
    let seen = serve(&ep, today);
    let id = node.pair(&ticket_for(&ep)).await.unwrap().id;
    for _ in 0..50 {
        node.send_remote(&id, step()).await.unwrap();
    }
    let many = (0..20).map(|_| node.ping(&id));
    for r in futures_util::future::join_all(many).await {
        r.unwrap();
    }
    assert_eq!(seen.connections(), 1);
    assert_eq!(seen.requests.lock().unwrap().len(), 71);
}

/// A phone at home often cannot be reached from outside, but it can reach us: use that.
#[tokio::test(flavor = "multi_thread")]
async fn the_other_side_uses_the_same_connection() {
    let node = Node::start(cfg(&tmp("both"), "a")).await.unwrap();
    let ep = endpoint().await;
    let id = ep.id().to_string();
    let (addr, secret) = open_ticket(&node.pairing_ticket().await.unwrap());
    let conn = ep.connect(addr, ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    let mut req = json!({ "t": "pair", "secret": secret, "name": "raw", "platform": "test" });
    req["about"] = json!({ "level": 2, "can": ["keep"] });
    write(&mut s, &req).await;
    s.finish().unwrap();
    assert_eq!(read(&mut r).await.unwrap()["t"], "pair_ok");

    let theirs = async {
        let (mut w, mut r) = conn.accept_bi().await.unwrap();
        assert_eq!(read(&mut r).await.unwrap()["t"], "ping");
        write(&mut w, &today(&json!({ "t": "ping" }))).await;
        w.finish().unwrap();
    };
    let (ping, ()) = tokio::join!(node.ping(&id), theirs);
    ping.unwrap();
}

/// Versions up to 0.5.5 answer one request per connection.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_device_gets_a_connection_per_request() {
    let node = Node::start(cfg(&tmp("older"), "a")).await.unwrap();
    let ep = endpoint().await;
    let seen = serve(&ep, older);
    let id = node.pair(&ticket_for(&ep)).await.unwrap().id;
    for _ in 0..3 {
        node.ping(&id).await.unwrap();
    }
    assert_eq!(seen.connections(), 4);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let open = seen.open.lock().unwrap();
    assert!(open.iter().all(|c| c.close_reason().is_some()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_made_again() {
    let node = Node::start(cfg(&tmp("again"), "a")).await.unwrap();
    let ep = endpoint().await;
    let seen = serve(&ep, today);
    let id = node.pair(&ticket_for(&ep)).await.unwrap().id;
    seen.open.lock().unwrap()[0].close(0u32.into(), b"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    node.ping(&id).await.unwrap();
    node.ping(&id).await.unwrap();
    assert_eq!(seen.connections(), 2);
}

/// The window asks often: the answer comes from what is known, not from new connections.
#[tokio::test(flavor = "multi_thread")]
async fn online_follows_the_connection() {
    let node = Node::start(cfg(&tmp("online"), "a")).await.unwrap();
    let ep = endpoint().await;
    let seen = serve(&ep, today);
    let id = node.pair(&ticket_for(&ep)).await.unwrap().id;
    assert!(node.online().await.contains_key(&id));
    let t = Instant::now();
    for _ in 0..200 {
        assert!(node.online().await.contains_key(&id));
    }
    assert!(t.elapsed() < Duration::from_millis(500));
    assert_eq!(seen.connections(), 1);
    assert!(seen.requests.lock().unwrap().len() < 10);

    ep.close().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!node.online().await.contains_key(&id));
}

/// Moves and clicks sent one after another arrive in that order.
#[tokio::test(flavor = "multi_thread")]
async fn order_is_kept() {
    let t = tmp("order");
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    b.pair(&a.pairing_ticket().await.unwrap()).await.unwrap();
    let (aid, bid) = (a.id().to_string(), b.id().to_string());
    a.set_peer_caps(&bid, zima_connect_net::Cap::ALL.to_vec())
        .unwrap();
    let mut ev = a.subscribe();
    for dx in 0..100 {
        b.send_remote(&aid, RemoteInput::Move { dx, dy: 0 })
            .await
            .unwrap();
    }
    for want in 0..100 {
        let Ok(Event::Remote { input, .. }) = ev.recv().await else {
            panic!()
        };
        assert!(matches!(input, RemoteInput::Move { dx, .. } if dx == want));
    }
}

/// After the pairing is removed nothing is left open.
#[tokio::test(flavor = "multi_thread")]
async fn removing_a_device_closes_its_connection() {
    let node = Node::start(cfg(&tmp("unpair"), "a")).await.unwrap();
    let ep = endpoint().await;
    let seen = serve(&ep, today);
    let id = node.pair(&ticket_for(&ep)).await.unwrap().id;
    node.unpair(&id).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(seen.open.lock().unwrap()[0].close_reason().is_some());
}
