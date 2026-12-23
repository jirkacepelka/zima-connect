//! The secret key is the device: losing it silently would void every pairing.
use std::path::PathBuf;

use zima_connect_net::{Node, NodeConfig};

fn cfg(name: &str) -> NodeConfig {
    let d = std::env::temp_dir().join(format!("zc-identity-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("data")).unwrap();
    NodeConfig {
        data_dir: d.join("data"),
        download_dir: d.join("dl"),
        device_name: name.into(),
        platform: "test".into(),
        internet: false,
        hub: None,
    }
}

fn key(c: &NodeConfig) -> PathBuf {
    c.data_dir.join("identity.key")
}

#[tokio::test]
async fn the_identity_stays_the_same() {
    let c = cfg("same");
    let a = Node::start(c.clone()).await.unwrap();
    let id = a.id();
    a.shutdown().await;
    drop(a);
    assert_eq!(std::fs::read(key(&c)).unwrap().len(), 32);
    assert_eq!(Node::start(c).await.unwrap().id(), id);
}

#[tokio::test]
async fn a_damaged_key_is_an_error_and_stays_untouched() {
    let c = cfg("damaged");
    for bad in [&b""[..], &[7u8; 20], &[7u8; 33]] {
        std::fs::write(key(&c), bad).unwrap();
        let e = Node::start(c.clone()).await.err().expect("must not start");
        let e = format!("{e:#}");
        assert!(e.contains("identity.key") && e.contains("damaged"), "{e}");
        assert_eq!(std::fs::read(key(&c)).unwrap(), bad);
    }
}

#[tokio::test]
async fn an_unreadable_key_is_an_error() {
    let c = cfg("unreadable");
    std::fs::create_dir(key(&c)).unwrap(); // exists, but reading it fails
    let e = Node::start(c.clone()).await.err().expect("must not start");
    assert!(format!("{e:#}").contains("could not read"), "{e:#}");
}

#[cfg(unix)]
#[tokio::test]
async fn only_this_user_can_read_the_key() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |c: &NodeConfig| {
        let m = std::fs::metadata(key(c)).unwrap();
        m.permissions().mode() & 0o777
    };
    let c = cfg("mode");
    Node::start(c.clone()).await.unwrap().shutdown().await;
    assert_eq!(mode(&c), 0o600);
    // A key written by an older version is repaired.
    std::fs::set_permissions(key(&c), std::fs::Permissions::from_mode(0o644)).unwrap();
    Node::start(c.clone()).await.unwrap().shutdown().await;
    assert_eq!(mode(&c), 0o600);
}
