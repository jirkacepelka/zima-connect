//! The server deletes its only copy when an item is acknowledged, so that must not happen while
//! the item could still be delivered.
use std::path::{Path, PathBuf};
use std::time::Duration;

use zima_connect_net::{AdminOp, Cap, Delivery, Event, Node, NodeConfig};

fn cfg(dir: &Path, name: &str, hub: bool) -> NodeConfig {
    NodeConfig {
        data_dir: dir.join(name).join("data"),
        download_dir: dir.join(name).join("dl"),
        device_name: name.into(),
        platform: "test".into(),
        internet: false,
        hub: hub.then(|| "Home".to_string()),
    }
}

struct Home {
    dir: PathBuf,
    hub: Node,
    pc: Node,
    me: String,
    phone_id: String,
}

/// One person with a computer and a phone; the phone is offline.
async fn home(name: &str) -> Home {
    let dir = std::env::temp_dir().join(format!("zc-retry-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let hub = Node::start(cfg(&dir, "hub", true)).await.unwrap();
    let pc = Node::start(cfg(&dir, "pc", false)).await.unwrap();
    let phone = Node::start(cfg(&dir, "phone", false)).await.unwrap();
    let me = hub
        .hub_admin(AdminOp::CreateUser {
            name: "Jiri".into(),
        })
        .await
        .unwrap()
        .unwrap();
    for d in [&pc, &phone] {
        let op = AdminOp::CreateInvite {
            user_id: Some(me.clone()),
            new_user_name: None,
        };
        let code = hub.hub_admin(op).await.unwrap().unwrap();
        d.join(&code, None).await.unwrap();
    }
    pc.sync().await.unwrap();
    let phone_id = phone.id().to_string();
    phone.shutdown().await;
    Home {
        dir,
        hub,
        pc,
        me,
        phone_id,
    }
}

impl Home {
    async fn send_file(&self) {
        let f = self.dir.join("photo.jpg");
        std::fs::write(&f, vec![9u8; 200_000]).unwrap();
        let d = self.pc.send_file(&self.phone_id, &f).await.unwrap();
        assert_eq!(d, Delivery::Queued);
    }

    fn waiting(&self) -> usize {
        self.hub.hub_mailbox_stats().unwrap().0
    }

    async fn phone(&self) -> Node {
        Node::start(cfg(&self.dir, "phone", false)).await.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cannot_be_saved_stays_on_the_server() {
    let h = home("full").await;
    h.send_file().await;
    let phone = h.phone().await;
    let mut events = phone.subscribe();
    // Nothing can be saved, like on a full disk.
    let dl = h.dir.join("phone/dl");
    std::fs::remove_dir(&dl).unwrap();
    std::fs::write(&dl, "in the way").unwrap();
    assert_eq!(phone.pull_inbox().await.unwrap(), 0);
    assert_eq!(h.waiting(), 1, "the only copy was thrown away");

    // There is room again.
    std::fs::remove_file(&dl).unwrap();
    std::fs::create_dir(&dl).unwrap();
    phone.pull_inbox().await.unwrap();
    let path = loop {
        match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
            Ok(Ok(Event::FileReceived { path, .. })) => break path,
            Ok(Ok(_)) => {}
            e => panic!("the file never came: {e:?}"),
        }
    };
    assert_eq!(std::fs::read(path).unwrap(), vec![9u8; 200_000]);
    assert_eq!(h.waiting(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_nobody_listens_for_stays_on_the_server() {
    let h = home("deaf").await;
    h.pc.send_clipboard(&h.phone_id, "hello".into())
        .await
        .unwrap();
    let phone = h.phone().await; // the app has not subscribed yet
    assert_eq!(phone.pull_inbox().await.unwrap(), 0);
    assert_eq!(h.waiting(), 1);
    let mut events = phone.subscribe();
    phone.pull_inbox().await.unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Event::Clipboard { text, .. } = events.recv().await.unwrap() {
                break text;
            }
        }
    });
    assert_eq!(ev.await.unwrap(), "hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn unusable_and_forbidden_items_are_dropped() {
    let h = home("bad").await;
    h.send_file().await;
    h.send_file().await;
    // The first one is damaged on the server and can never be decrypted.
    let bin = std::fs::read_dir(h.dir.join("hub/data/mailbox"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "bin"))
        .unwrap();
    let mut b = std::fs::read(&bin).unwrap();
    let n = b.len() / 2;
    b[n] ^= 1;
    std::fs::write(&bin, b).unwrap();
    let phone = h.phone().await;
    let _events = phone.subscribe();
    assert_eq!(phone.pull_inbox().await.unwrap(), 1);
    assert_eq!(h.waiting(), 0);

    // Files are not allowed any more.
    phone.shutdown().await;
    h.send_file().await;
    let rule = AdminOp::SetRule {
        from_user: h.me.clone(),
        to_user: h.me.clone(),
        cap: Cap::Files,
        allow: false,
    };
    h.hub.hub_admin(rule).await.unwrap();
    let phone = h.phone().await;
    phone.sync().await.unwrap();
    let _events = phone.subscribe();
    assert_eq!(phone.pull_inbox().await.unwrap(), 0);
    assert_eq!(h.waiting(), 0);
}
