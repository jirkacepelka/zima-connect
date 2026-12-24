//! What was delivered once is not delivered again, even if the server offers it again.
mod raw;

use std::time::Duration;

use raw::*;
use zima_connect_net::{AdminOp, Delivery, Event, Node};

#[tokio::test(flavor = "multi_thread")]
async fn an_item_is_delivered_only_once() {
    let t = tmp("replay");
    let mut c = cfg(&t, "hub");
    c.hub = Some("Home".into());
    let hub = Node::start(c).await.unwrap();
    let a = Node::start(cfg(&t, "a")).await.unwrap();
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    for n in [&a, &b] {
        let op = AdminOp::CreateInvite {
            user_id: None,
            new_user_name: Some(n.device_name()),
        };
        let code = hub.hub_admin(op).await.unwrap().unwrap();
        n.join(&code, None).await.unwrap();
    }
    a.sync().await.unwrap();
    let id = b.id().to_string();
    b.shutdown().await;
    drop(b);
    let d = a.send_clipboard(&id, "once".into()).await.unwrap();
    assert_eq!(d, Delivery::Queued);
    let f = t.join("f.txt");
    std::fs::write(&f, "file").unwrap();
    assert_eq!(a.send_file(&id, &f).await.unwrap(), Delivery::Queued);

    // A server restored from a backup, or a bad one, has the items again under other ids.
    let dir = t.join("hub").join("data").join("mailbox");
    let saved: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(e.path()).unwrap())
        })
        .collect();
    let again = |tag: &str| {
        for (name, bytes) in &saved {
            let (id, ext) = name.split_once('.').unwrap();
            let new = format!("{tag}{}", &id[2..]);
            let bytes = match ext {
                "json" => String::from_utf8_lossy(bytes)
                    .replace(id, &new)
                    .into_bytes(),
                _ => bytes.clone(),
            };
            std::fs::write(dir.join(format!("{new}.{ext}")), bytes).unwrap();
        }
    };
    let events = |mut rx: tokio::sync::broadcast::Receiver<Event>| async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut n = 0;
        while let Ok(e) = rx.try_recv() {
            n += matches!(e, Event::Clipboard { .. } | Event::FileReceived { .. }) as usize;
        }
        n
    };

    let b = Node::start(cfg(&t, "b")).await.unwrap();
    let rx = b.subscribe();
    // Asking twice at once does not help either.
    let (x, y) = tokio::join!(b.pull_inbox(), b.pull_inbox());
    assert_eq!(x.unwrap() + y.unwrap(), 2);
    assert_eq!(events(rx).await, 2);

    let rx = b.subscribe();
    again("aa");
    assert_eq!(b.pull_inbox().await.unwrap(), 0);
    assert_eq!(events(rx).await, 0);
    assert_eq!(
        hub.hub_mailbox_stats().unwrap().0,
        0,
        "taken off the server"
    );

    // Also after a restart.
    b.shutdown().await;
    drop(b);
    let b = Node::start(cfg(&t, "b")).await.unwrap();
    let rx = b.subscribe();
    again("bb");
    b.pull_inbox().await.unwrap();
    assert_eq!(events(rx).await, 0);
}
