//! Devices with different versions of the app: an unknown request gets an answer, and each side
//! learns what the other one can do.
mod raw;

use std::time::Duration;

use raw::*;
use serde_json::json;
use zima_connect_net::{Event, Node, ALPN};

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
