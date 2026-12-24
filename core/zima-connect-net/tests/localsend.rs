use std::time::Duration;
use zima_connect_net::localsend::{Config, LocalSend, LsEvent};

async fn node(dir: &std::path::Path, name: &str) -> LocalSend {
    LocalSend::start(Config {
        data_dir: dir.join(name).join("data"),
        receive_dir: dir.join(name).join("in"),
        alias: name.into(),
        model: "test".into(),
        device_type: "desktop".into(),
        port: 0,
        discovery: false,
    })
    .await
    .unwrap()
}

/// Two nodes speak the LocalSend protocol: ask, accept, upload; and a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn send_and_receive() {
    let tmp = std::env::temp_dir().join(format!("zc-ls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp); // left over from a process with the same number
    let a = node(&tmp, "alice").await;
    let b = node(&tmp, "bob").await;
    let peer = a.peer_at("127.0.0.1".parse().unwrap(), b.port(), true);
    b.show_for(Duration::from_secs(60));

    let src = tmp.join("hello.txt");
    std::fs::create_dir_all(&tmp).unwrap();
    let payload = "hello localsend\n".repeat(50_000); // ~800 KB
    std::fs::write(&src, &payload).unwrap();

    // Bob accepts.
    let bob = b.clone();
    let mut ev = b.subscribe();
    let acc = tokio::spawn(async move {
        let mut got = None;
        while let Ok(e) = ev.recv().await {
            match e {
                LsEvent::Incoming {
                    session,
                    from,
                    files,
                } => {
                    assert_eq!(from, "alice");
                    assert_eq!(files[0].name, "hello.txt");
                    bob.decide(&session, true).unwrap();
                }
                LsEvent::Received { path, size, .. } => {
                    got = Some((path, size));
                    break;
                }
                _ => {}
            }
        }
        got.unwrap()
    });
    a.send(&peer, std::slice::from_ref(&src)).await.unwrap();
    let (path, size) = tokio::time::timeout(Duration::from_secs(10), acc)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(size as usize, payload.len());
    assert_eq!(std::fs::read_to_string(path).unwrap(), payload);

    // Bob declines.
    let bob = b.clone();
    let mut ev = b.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = ev.recv().await {
            if let LsEvent::Incoming { session, .. } = e {
                bob.decide(&session, false).unwrap();
                break;
            }
        }
    });
    let err = a.send(&peer, &[src]).await.unwrap_err();
    assert!(err.to_string().contains("declined"), "{err}");
}

/// Nobody can offer files unless the user made the device visible, and that ends by itself.
#[tokio::test(flavor = "multi_thread")]
async fn hidden_unless_asked_for() {
    let tmp = std::env::temp_dir().join(format!("zc-ls-h-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp); // left over from a process with the same number
    let a = node(&tmp, "alice").await;
    let b = node(&tmp, "bob").await;
    let peer = a.peer_at("127.0.0.1".parse().unwrap(), b.port(), true);
    let src = tmp.join("x.txt");
    std::fs::write(&src, "x").unwrap();

    let mut ev = b.subscribe();
    assert!(b.visible_for().is_none());
    assert!(a.send(&peer, std::slice::from_ref(&src)).await.is_err());
    assert!(ev.try_recv().is_err(), "a hidden device was asked");

    b.show_for(Duration::from_millis(1500));
    assert!(b.visible_for().is_some());
    let bob = b.clone();
    let says_yes = tokio::spawn(async move {
        let Ok(LsEvent::Incoming { session, .. }) = ev.recv().await else {
            panic!()
        };
        bob.decide(&session, true).unwrap();
        ev
    });
    a.send(&peer, std::slice::from_ref(&src)).await.unwrap();
    says_yes.await.unwrap();

    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(b.visible_for().is_none());
    let mut ev = b.subscribe();
    assert!(a.send(&peer, &[src]).await.is_err());
    assert!(ev.try_recv().is_err());
}

/// Needs working multicast on this machine, so it is not part of the normal run.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn discovery_by_multicast() {
    let tmp = std::env::temp_dir().join(format!("zc-ls-d-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp); // left over from a process with the same number
    let mk = |name: &str| Config {
        data_dir: tmp.join(name).join("data"),
        receive_dir: tmp.join(name).join("in"),
        alias: name.into(),
        model: "test".into(),
        device_type: "desktop".into(),
        port: 0,
        discovery: true,
    };
    let a = LocalSend::start(mk("alice")).await.unwrap();
    let b = LocalSend::start(mk("bob")).await.unwrap();
    // Alice wants to send, Bob to receive.
    b.show_for(Duration::from_secs(60));
    a.look_around();
    for _ in 0..20 {
        if a.peers().iter().any(|p| p.alias == "bob") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("not found: {:?} / {:?}", a.peers(), b.peers());
}
