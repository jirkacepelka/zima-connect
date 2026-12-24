//! The screen of a phone as a continuous stream.
mod raw;

use std::time::{Duration, Instant};

use raw::*;
use serde_json::{json, Value};
use zima_connect_net::{Cap, Event, Format, Node, Picture, ScreenOp};

fn picture(n: u32, key: bool, size: usize) -> Picture {
    let mut data = vec![n as u8; size.max(4)];
    data[..4].copy_from_slice(&n.to_be_bytes());
    Picture {
        key,
        ts: n as u64 * 33_000,
        data,
        format: Format {
            codec: "avc1.42001f".into(),
            width: 720,
            height: 1600,
        },
    }
}

fn number(p: &Picture) -> u32 {
    u32::from_be_bytes(p.data[..4].try_into().unwrap())
}

/// A computer and a phone that shares its screen.
async fn pair_up(name: &str) -> (Node, Node, String) {
    let t = tmp(name);
    let pc = Node::start(cfg(&t, "pc")).await.unwrap();
    let phone = Node::start(cfg(&t, "phone")).await.unwrap();
    let ticket = phone.pairing_ticket().await.unwrap();
    pc.pair(&ticket).await.unwrap();
    let pc_id = pc.id().to_string();
    phone.set_peer_caps(&pc_id, vec![Cap::Screen]).unwrap();
    let (me, mut ev) = (phone.clone(), phone.subscribe());
    tokio::spawn(async move {
        while let Ok(e) = ev.recv().await {
            if let Event::ScreenRequest { req_id, op, .. } = e {
                assert!(matches!(op, ScreenOp::Watch));
                me.screen_reply(req_id, json!({ "ok": true })).unwrap();
            }
        }
    });
    let id = phone.id().to_string();
    (pc, phone, id)
}

/// Pictures 30 times a second, complete when asked for and at first.
fn film(phone: &Node, size: usize) -> tokio::task::JoinHandle<()> {
    let phone = phone.clone();
    tokio::spawn(async move {
        let (mut n, mut key) = (0, true);
        loop {
            n += 1;
            key = phone.screen_picture(picture(n, key, size)).key;
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_arrive_whole_and_in_order() {
    let (pc, phone, id) = pair_up("scr-order").await;
    assert_eq!(phone.screen_picture(picture(0, true, 9)).bitrate, None);
    let film = film(&phone, 20_000);
    let mut w = pc.watch_screen(&id).await.unwrap();
    let first = w.next().await.unwrap().unwrap();
    assert!(first.key);
    assert_eq!(first.format.height, 1600);
    let from = number(&first);
    for n in from + 1..from + 60 {
        assert_eq!(w.next().await.unwrap().unwrap(), picture(n, false, 20_000));
    }
    film.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    phone.screen_end();
    while let Some(p) = w.next().await.unwrap() {
        assert!(number(&p) > from);
    }
    // Nobody watches any more.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(phone.screen_picture(picture(0, true, 9)).bitrate, None);
}

/// A viewer that stops for a while continues with now, not with what it missed.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_viewer_does_not_fall_behind() {
    let (pc, phone, id) = pair_up("scr-slow").await;
    let film = film(&phone, 20_000);
    let mut w = pc.watch_screen(&id).await.unwrap();
    for _ in 0..30 {
        w.next().await.unwrap().unwrap();
    }
    tokio::time::sleep(Duration::from_secs(4)).await; // 120 pictures
    let (mut last, mut old, mut gap) = (0, 0, 0);
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        let p = w.next().await.unwrap().unwrap();
        let n = number(&p);
        if last != 0 && n != last + 1 {
            assert!(p.key, "a gap without a complete picture");
            gap += n - last;
        }
        old += (gap == 0) as u32;
        last = n;
    }
    assert!(gap > 80, "only {gap} left out");
    assert!(old < 25, "{old} old ones first");
    film.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn it_ends_with_the_permission_and_with_the_viewer() {
    let (pc, phone, id) = pair_up("scr-end").await;
    let film = film(&phone, 500);
    let mut w = pc.watch_screen(&id).await.unwrap();
    w.next().await.unwrap().unwrap();
    phone
        .set_peer_caps(&pc.id().to_string(), vec![Cap::Files])
        .unwrap();
    let end = async { while w.next().await.unwrap().is_some() {} };
    tokio::time::timeout(Duration::from_secs(8), end)
        .await
        .expect("ended");
    assert!(pc.watch_screen(&id).await.is_err());

    phone
        .set_peer_caps(&pc.id().to_string(), vec![Cap::Screen])
        .unwrap();
    let mut w = pc.watch_screen(&id).await.unwrap();
    w.next().await.unwrap().unwrap();
    drop(w);
    film.abort();
    let _ = film.await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    phone.screen_picture(picture(1, true, 9));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(phone.screen_picture(picture(2, false, 9)).bitrate, None);
}

/// A phone with 0.5.5 is asked again and again as before.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_phone() {
    let t = tmp("scr-old");
    let pc = Node::start(cfg(&t, "pc")).await.unwrap();
    let phone = endpoint().await;
    let ticket = ticket_for(&phone);
    let hello = json!({ "t": "pair_ok", "name": "old", "platform": "android" });
    let (peer, _) = tokio::join!(pc.pair(&ticket), answer(&phone, hello));
    fn reply(req: &Value) -> Value {
        if req["t"] == "ping" {
            return json!({ "t": "ok" });
        }
        let after = req["op"]["after"].as_i64().unwrap();
        let frame = |n: i64| json!({ "seq": n, "key": n == 0, "ts": n, "data": "AAAAAQ==" });
        json!({ "t": "json", "value": { "codec": "avc1.42001f", "width": 720, "height": 1600,
            "frames": [frame(after + 1), frame(after + 2)] } })
    }
    serve(&phone, reply);
    let mut w = pc.watch_screen(&peer.unwrap().id).await.unwrap();
    for n in 0..6 {
        let p = w.next().await.unwrap().unwrap();
        assert_eq!((p.ts, p.key, p.format.width), (n, n == 0, 720));
        assert_eq!(p.data, [0, 0, 0, 1]);
    }
}
