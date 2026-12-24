//! Strangers cannot use up the device: few connections, little time, one request at a time.
mod raw;

use std::time::{Duration, Instant};

use raw::*;
use serde_json::json;
use zima_connect_net::{Node, ALPN};

#[tokio::test(flavor = "multi_thread")]
async fn silent_strangers_are_sent_away_and_do_not_block_others() {
    let node = Node::start(cfg(&tmp("silent"), "a")).await.unwrap();
    let friend = endpoint().await;
    let (addr, _) = pair(&friend, &node, json!({})).await;

    let started = Instant::now();
    let mut open = Vec::new();
    let mut refused = 0;
    for _ in 0..60 {
        let ep = endpoint().await;
        match ep.connect(addr.clone(), ALPN).await {
            Ok(c) => open.push((ep, c)),
            Err(_) => refused += 1,
        }
    }
    // (A refusal may arrive just after the connection looked open.)
    tokio::time::sleep(Duration::from_millis(500)).await;
    let closed = |c: &iroh::endpoint::Connection| c.close_reason().is_some();
    refused += open.iter().filter(|(_, c)| closed(c)).count();
    assert!(refused >= 20, "only {refused} refused");
    // A paired device gets through all the same.
    let a = ask(&friend, &addr, json!({ "t": "ping" })).await.unwrap();
    assert_eq!(a["t"], "ok");
    // And nobody stays without saying anything.
    for (_, c) in &open {
        tokio::time::timeout(Duration::from_secs(14), c.closed())
            .await
            .expect("closed after a while");
    }
    assert!(started.elapsed() > Duration::from_secs(8));
}

/// Announcing 4 MB and sending nothing, even by a paired device.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_does_not_come_is_given_up() {
    let node = Node::start(cfg(&tmp("slow"), "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &node, json!({})).await;
    let conn = ep.connect(addr, ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    s.write_all(&(4_000_000u32).to_be_bytes()).await.unwrap();
    let gone = tokio::time::timeout(Duration::from_secs(14), read(&mut r));
    assert!(gone.await.expect("given up").is_none());
}

/// The limit is for the request, not for the file after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_file_still_arrives() {
    let node = Node::start(cfg(&tmp("file"), "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &node, json!({})).await;
    let conn = ep.connect(addr, ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    write(&mut s, &json!({ "t": "file", "name": "x.txt", "size": 12 })).await;
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        s.write_all(b"x").await.unwrap();
    }
    s.finish().unwrap();
    assert_eq!(read(&mut r).await.unwrap()["t"], "ok");
}
