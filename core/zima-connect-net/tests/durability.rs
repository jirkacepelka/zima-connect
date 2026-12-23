//! Power cuts, full disks and damaged files must not cost anybody their devices.
use std::path::{Path, PathBuf};

use zima_connect_net::{AdminOp, Node, NodeConfig};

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

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("zc-durability-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn code(hub: &Node, person: &str) -> String {
    let id = hub
        .hub_admin(AdminOp::CreateUser {
            name: person.into(),
        })
        .await
        .unwrap();
    hub.hub_admin(AdminOp::CreateInvite {
        user_id: id,
        new_user_name: None,
    })
    .await
    .unwrap()
    .unwrap()
}

/// Cut the file in half, like a power cut in the middle of a write.
fn cut(p: &Path) {
    let b = std::fs::read(p).unwrap();
    std::fs::write(p, &b[..b.len() / 2]).unwrap();
}

/// Nothing can be saved over `p` any more, like on a full disk.
fn block(p: &Path) {
    std::fs::create_dir(
        p.with_file_name(format!("{}.tmp", p.file_name().unwrap().to_str().unwrap())),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_household_survives_damaged_files() {
    let t = tmp("household");
    let hub = Node::start(cfg(&t, "hub", true)).await.unwrap();
    let pc = Node::start(cfg(&t, "pc", false)).await.unwrap();
    pc.join(&code(&hub, "Jiri").await, None).await.unwrap();
    hub.shutdown().await;
    pc.shutdown().await;
    drop((hub, pc));

    cut(&t.join("hub/data/hub.json"));
    cut(&t.join("pc/data/household.json"));
    let hub = Node::start(cfg(&t, "hub", true)).await.unwrap();
    let pc = Node::start(cfg(&t, "pc", false)).await.unwrap();
    assert_eq!(hub.hub_dashboard().unwrap().devices.len(), 1);
    assert_eq!(hub.hub_dashboard().unwrap().users[0].name, "Jiri");
    assert!(pc.is_joined());
    assert!(pc.problems().is_empty(), "nothing was lost");
}

/// An empty household would tell every device "you do not belong here" and they would all leave.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_does_not_start_with_an_empty_household() {
    let t = tmp("server");
    let data = t.join("hub/data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("hub.json"), "{\"household\":\"Ho").unwrap();
    for _ in 0..2 {
        let e = Node::start(cfg(&t, "hub", true)).await.err().unwrap();
        assert!(format!("{e:#}").contains("hub.json"), "{e:#}");
    }
    assert_eq!(
        std::fs::read_to_string(data.join("hub.json")).unwrap(),
        "{\"household\":\"Ho"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_pairings_survive_and_losses_are_reported() {
    let t = tmp("peers");
    let a = Node::start(cfg(&t, "a", false)).await.unwrap();
    let b = Node::start(cfg(&t, "b", false)).await.unwrap();
    b.pair(&a.pairing_ticket().await.unwrap()).await.unwrap();
    a.shutdown().await;
    drop(a);
    let file = t.join("a/data/peers.json");
    cut(&file);
    let a = Node::start(cfg(&t, "a", false)).await.unwrap();
    assert_eq!(a.peers().len(), 1);
    assert!(a.problems().is_empty());
    a.shutdown().await;
    drop(a);

    // Damaged and no second copy: start, but say so and keep the damaged file.
    std::fs::remove_file(t.join("a/data/peers.json.bak")).unwrap();
    std::fs::write(&file, "[{\"id\"").unwrap();
    let a = Node::start(cfg(&t, "a", false)).await.unwrap();
    assert!(a.peers().is_empty());
    assert_eq!(a.problems().len(), 1, "{:?}", a.problems());
    let kept = std::fs::read_dir(t.join("a/data"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("damaged"))
        .any(|e| std::fs::read(e.path()).unwrap() == b"[{\"id\"");
    assert!(kept, "the damaged file is kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_that_cannot_be_saved_does_not_count() {
    let t = tmp("fullpeers");
    let a = Node::start(cfg(&t, "a", false)).await.unwrap();
    let b = Node::start(cfg(&t, "b", false)).await.unwrap();
    block(&t.join("a/data/peers.json"));
    assert!(b.pair(&a.pairing_ticket().await.unwrap()).await.is_err());
    assert!(a.peers().is_empty());
    assert!(b.peers().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_change_that_cannot_be_saved_does_not_count() {
    let t = tmp("fullhub");
    let hub = Node::start(cfg(&t, "hub", true)).await.unwrap();
    code(&hub, "Jiri").await;
    let before = hub.hub_dashboard().unwrap().version;
    block(&t.join("hub/data/hub.json"));
    let r = hub
        .hub_admin(AdminOp::CreateUser { name: "Eva".into() })
        .await;
    assert!(r.is_err());
    let d = hub.hub_dashboard().unwrap();
    assert_eq!((d.users.len(), d.version), (1, before));
}

/// New rules (someone was removed) take effect even when they cannot be saved right now.
#[tokio::test(flavor = "multi_thread")]
async fn household_changes_apply_on_a_full_disk() {
    let t = tmp("fullpc");
    let hub = Node::start(cfg(&t, "hub", true)).await.unwrap();
    let pc = Node::start(cfg(&t, "pc", false)).await.unwrap();
    pc.join(&code(&hub, "Jiri").await, None).await.unwrap();
    block(&t.join("pc/data/household.json"));
    hub.hub_admin(AdminOp::CreateUser { name: "Eva".into() })
        .await
        .unwrap();
    pc.sync().await.unwrap();
    assert_eq!(pc.household_info().unwrap().users.len(), 2);
}
