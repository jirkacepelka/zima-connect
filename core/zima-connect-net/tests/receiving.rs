//! A file gets its name only when it is complete.
mod raw;

use std::path::Path;
use std::time::Duration;

use raw::*;
use serde_json::json;
use zima_connect_net::{Event, Node, ALPN};

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn half_a_file_never_looks_like_a_file() {
    let t = tmp("half");
    let node = Node::start(cfg(&t, "a")).await.unwrap();
    let dl = t.join("a").join("dl");
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &node, json!({})).await;
    let mut events = node.subscribe();

    let conn = ep.connect(addr.clone(), ALPN).await.unwrap();
    let (mut s, _r) = conn.open_bi().await.unwrap();
    let req = json!({ "t": "file", "name": "photo.jpg", "size": 1000 });
    write(&mut s, &req).await;
    s.write_all(&[1; 500]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let now = names(&dl);
    assert_eq!(now.len(), 1);
    assert!(now[0].ends_with(".part"), "{now:?}");
    conn.close(0u32.into(), b"");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(names(&dl), Vec::<String>::new());
    assert!(events.try_recv().is_err());

    // Two with the same name at the same moment: both are kept.
    let send = |byte: u8| {
        let (ep, addr, req) = (ep.clone(), addr.clone(), req.clone());
        async move {
            let conn = ep.connect(addr, ALPN).await.unwrap();
            let (mut s, mut r) = conn.open_bi().await.unwrap();
            write(&mut s, &req).await;
            s.write_all(&[byte; 1000]).await.unwrap();
            s.finish().unwrap();
            assert_eq!(read(&mut r).await.unwrap()["t"], "ok");
        }
    };
    tokio::join!(send(2), send(3));
    assert_eq!(names(&dl), ["photo (1).jpg", "photo.jpg"]);
    let mut first: Vec<u8> = Vec::new();
    for _ in 0..2 {
        let Ok(Event::FileReceived { path, size, .. }) = events.recv().await else {
            panic!()
        };
        let b = std::fs::read(path).unwrap();
        assert!(size == 1000 && b.len() == 1000);
        first.push(b[0]);
    }
    first.sort();
    assert_eq!(first, [2, 3]);
}

/// Left behind by a crash: old ones go away at the start, anything else stays.
#[tokio::test(flavor = "multi_thread")]
async fn remains_of_a_crash_are_removed() {
    let t = tmp("crash");
    let dl = t.join("a").join("dl");
    std::fs::create_dir_all(&dl).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
    for n in ["x.zc-0011aabb.part", "movie.part", "y.zc-0011aabc.part"] {
        let f = std::fs::File::create(dl.join(n)).unwrap();
        if !n.starts_with('y') {
            f.set_modified(old).unwrap();
        }
    }
    let _node = Node::start(cfg(&t, "a")).await.unwrap();
    assert_eq!(names(&dl), ["movie.part", "y.zc-0011aabc.part"]);
}
