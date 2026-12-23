//! What a directly paired device may do is decided by the device that receives the request.
use std::path::{Path, PathBuf};
use std::time::Duration;

use zima_connect_net::{Cap, Event, FilesOp, Node, NodeConfig, PhoneOp, RemoteInput, SmsOp};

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
    let d = std::env::temp_dir().join(format!("zc-permissions-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// `a` can reach `b` by its id (mDNS needs a moment).
async fn reach(a: &Node, b: &Node) -> String {
    let id = b.id().to_string();
    for _ in 0..40 {
        if a.ping(&id).await.is_ok() {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("not reachable");
}

fn click() -> RemoteInput {
    RemoteInput::Click {
        button: "left".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_pairing_may_only_send_files_text_and_ring() {
    let t = tmp("new");
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    b.pair(&a.pairing_ticket().await.unwrap()).await.unwrap();
    // Both sides are careful: the one that showed the code and the one that used it.
    for (from, to) in [(&a, &b), (&b, &a)] {
        let mut events = to.subscribe();
        let id = reach(from, to).await;
        from.send_clipboard(&id, "hi".into()).await.unwrap();
        from.ring(&id).await.unwrap();
        let f = t.join("x.txt");
        std::fs::write(&f, "x").unwrap();
        from.send_file(&id, &f).await.unwrap();

        let e = from.send_remote(&id, click()).await.unwrap_err();
        assert!(e.to_string().contains("does not allow"), "{e}");
        assert!(from.sms(&id, SmsOp::Threads).await.is_err());
        assert!(from.phone(&id, PhoneOp::State).await.is_err());
        let list = FilesOp::List { path: "/".into() };
        assert!(from.files(&id, list).await.is_err());
        let screen = zima_connect_net::ScreenOp::Status;
        assert!(from.screen(&id, screen).await.is_err());
        assert!(from.send_battery(&id, 5, false).await.is_err());
        assert!(from.send_notification(&id, "a", "b", "c").await.is_err());
        // Nothing of that reached the app.
        while let Ok(ev) = events.try_recv() {
            assert!(
                matches!(
                    ev,
                    Event::Clipboard { .. } | Event::Ring { .. } | Event::FileReceived { .. }
                ),
                "{ev:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_is_given_per_device_and_kept() {
    let t = tmp("grant");
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    let c = Node::start(cfg(&t, "c")).await.unwrap();
    for x in [&a, &c] {
        b.pair(&x.pairing_ticket().await.unwrap()).await.unwrap();
    }
    let (aid, cid) = (a.id().to_string(), c.id().to_string());
    b.set_peer_caps(&aid, vec![Cap::Remote]).unwrap();
    let granted = |n: &Node, id: &str| {
        let c = n.contacts().into_iter().find(|c| c.id == id).unwrap();
        (c.granted, c.legacy)
    };
    assert_eq!(granted(&b, &aid), (Some(vec![Cap::Remote]), false));
    let default = vec![Cap::Files, Cap::Clipboard, Cap::Ring];
    assert_eq!(granted(&b, &cid), (Some(default), false));
    assert!(b.set_peer_caps("nobody", vec![]).is_err());

    b.shutdown().await;
    drop(b);
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    let id = reach(&a, &b).await;
    a.send_remote(&id, click()).await.unwrap();
    assert!(a.send_clipboard(&id, "no".into()).await.is_err());
    let id = reach(&c, &b).await;
    assert!(c.send_remote(&id, click()).await.is_err());

    // Pairing again does not change what the user chose.
    b.pair(&a.pairing_ticket().await.unwrap()).await.unwrap();
    assert_eq!(granted(&b, &aid), (Some(vec![Cap::Remote]), false));
}

/// Pairings from before permissions existed keep working until the user decides.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_pairing_keeps_working() {
    let t = tmp("old");
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    b.pair(&a.pairing_ticket().await.unwrap()).await.unwrap();
    b.shutdown().await;
    drop(b);
    let aid = a.id().to_string();
    let old = format!("[{{\"id\":\"{aid}\",\"name\":\"a\",\"platform\":\"test\"}}]");
    std::fs::write(t.join("b/data/peers.json"), old).unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    let c = b.contacts().remove(0);
    assert_eq!((c.granted, c.legacy), (Some(Cap::ALL.to_vec()), true));
    let id = reach(&a, &b).await;
    a.send_remote(&id, click()).await.unwrap();
    b.set_peer_caps(&aid, vec![Cap::Files]).unwrap();
    assert!(!b.contacts()[0].legacy);
    assert!(a.send_remote(&id, click()).await.is_err());
}
