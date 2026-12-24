//! Files of another device travel as they are, not wrapped in text; older versions still get them
//! their way.
mod raw;

use std::path::PathBuf;

use base64::Engine;
use raw::*;
use serde_json::{json, Value};
use zima_connect_net::{localfs, Cap, Event, Node, ALPN};

const B: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

fn content(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 251) as u8).collect()
}

/// A device that shares a folder, as the apps do it.
async fn sharing(t: &std::path::Path) -> (Node, PathBuf) {
    let node = Node::start(cfg(t, "phone")).await.unwrap();
    let dir = t.join("shared");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("big.bin"), content(3_000_000)).unwrap();
    std::fs::write(dir.join("empty"), "").unwrap();
    let (me, roots) = (node.clone(), vec![("Shared".to_string(), dir.clone())]);
    let mut ev = node.subscribe();
    tokio::spawn(async move {
        while let Ok(e) = ev.recv().await {
            if let Event::FilesRequest { req_id, op, .. } = e {
                me.files_reply(req_id, localfs::answer(&roots, &op))
                    .unwrap();
            }
        }
    });
    (node, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn between_new_versions() {
    let t = tmp("files-new");
    let (phone, _) = sharing(&t).await;
    let pc = Node::start(cfg(&t, "pc")).await.unwrap();
    pc.pair(&phone.pairing_ticket().await.unwrap())
        .await
        .unwrap();
    let (id, pc_id) = (phone.id().to_string(), pc.id().to_string());
    phone.set_peer_caps(&pc_id, vec![Cap::Storage]).unwrap();

    let to = t.join("copied");
    let p = pc.download(&id, "/big.bin", &to).await.unwrap();
    assert_eq!(p, to.join("big.bin"));
    assert_eq!(std::fs::read(p).unwrap(), content(3_000_000));
    let p = pc.download(&id, "/empty", &to).await.unwrap();
    assert_eq!(std::fs::read(p).unwrap(), b"");
    let piece = pc.read_file(&id, "/big.bin", 2_999_990, 100).await.unwrap();
    assert_eq!(piece, content(3_000_000)[2_999_990..]);
    assert!(pc.download(&id, "/none", &to).await.is_err());
    assert_eq!(std::fs::read_dir(&to).unwrap().count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_the_wire() {
    let t = tmp("files-wire");
    let (phone, dir) = sharing(&t).await;
    let ep = endpoint().await;
    let (addr, _) = pair(&ep, &phone, json!({})).await;
    phone
        .set_peer_caps(&ep.id().to_string(), vec![Cap::Storage])
        .unwrap();
    let op = json!({ "op": "read", "path": "/big.bin", "offset": 5, "len": 1u64 << 40 });

    // Up to 0.5.5: base64, 768 kB at most.
    let a = ask(&ep, &addr, json!({ "t": "files", "op": op }))
        .await
        .unwrap();
    let v = &a["value"];
    let data = B.decode(v["data"].as_str().unwrap()).unwrap();
    assert_eq!(data, content(3_000_000)[5..5 + 768 * 1024]);
    assert_eq!((&v["size"], &v["eof"]), (&json!(3_000_000), &json!(false)));
    let private = dir.file_name().unwrap().to_str().unwrap();
    assert!(!a.to_string().contains(private), "{private} got out");

    // From a device that can take the bytes themselves.
    let conn = ep.connect(addr, ALPN).await.unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    let about = json!({ "level": 2, "can": ["raw_files"] });
    write(&mut s, &json!({ "t": "files", "op": op, "about": about })).await;
    s.finish().unwrap();
    let a = read(&mut r).await.unwrap();
    assert_eq!(a["value"]["raw"], 2_999_995);
    assert!(a["value"].get("data").is_none());
    assert!(!a.to_string().contains(private));
    let rest = r.read_to_end(4_000_000).await.unwrap();
    assert_eq!(rest, content(3_000_000)[5..]);
}

/// A phone with 0.5.5: small pieces in base64, one after another.
#[tokio::test(flavor = "multi_thread")]
async fn from_an_older_version() {
    let t = tmp("files-old");
    let pc = Node::start(cfg(&t, "pc")).await.unwrap();
    let phone = endpoint().await;
    let ticket = ticket_for(&phone);
    let hello = json!({ "t": "pair_ok", "name": "old", "platform": "android" });
    let (peer, _) = tokio::join!(pc.pair(&ticket), answer(&phone, hello));
    fn reply(req: &Value) -> Value {
        let from = req["op"]["offset"].as_u64().unwrap() as usize;
        let len = req["op"]["len"].as_i64().unwrap().min(1000) as usize;
        let all = content(2500);
        let part = &all[from..(from + len).min(2500)];
        let eof = from + part.len() >= 2500;
        json!({ "t": "json", "value": { "data": B.encode(part), "size": 2500, "eof": eof } })
    }
    let seen = serve(&phone, reply);
    let id = peer.unwrap().id;
    let p = pc
        .download(&id, "/x/y.bin", &t.join("copied"))
        .await
        .unwrap();
    assert_eq!(std::fs::read(p).unwrap(), content(2500));
    assert_eq!(seen.requests.lock().unwrap().len(), 3);
}
