use std::time::Duration;
use zima_connect_net::{AdminOp, Cap, Event, Node, NodeConfig};

fn cfg(dir: &std::path::Path, name: &str, hub: bool) -> NodeConfig {
    NodeConfig {
        data_dir: dir.join(name).join("data"),
        download_dir: dir.join(name).join("dl"),
        device_name: name.into(),
        platform: "test".into(),
        internet: false,
        hub: hub.then(|| "Home".to_string()),
    }
}

/// The administrator creates the first person in the dashboard and an invitation for their device.
async fn first_code(hub: &Node) -> String {
    let id = hub
        .hub_admin(AdminOp::CreateUser {
            name: "Jiri".into(),
        })
        .await
        .unwrap()
        .unwrap();
    hub.hub_admin(AdminOp::CreateInvite {
        user_id: Some(id),
        new_user_name: None,
    })
    .await
    .unwrap()
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn household_policy() {
    let tmp = std::env::temp_dir().join(format!("zc-house-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp); // left over from a process with the same number
    let hub = Node::start(cfg(&tmp, "hub", true)).await.unwrap();
    let me = Node::start(cfg(&tmp, "jiri-pc", false)).await.unwrap();
    let mom = Node::start(cfg(&tmp, "mama-phone", false)).await.unwrap();

    // No devices can join until the administrator invites them.
    assert!(hub.hub_dashboard().unwrap().invites.is_empty());
    let setup = first_code(&hub).await;
    let info = me.join(&setup, Some("Jiri".into())).await.unwrap();
    assert!(info.can_admin);
    // An invitation is single-use.
    assert!(mom.join(&setup, None).await.is_err());

    // Owner invites a new person.
    let code = me
        .admin(AdminOp::CreateInvite {
            user_id: None,
            new_user_name: Some("Mom".into()),
        })
        .await
        .unwrap()
        .unwrap();
    let mom_info = mom.join(&code, None).await.unwrap();
    assert_eq!(mom_info.me.name, "Mom");
    assert!(!mom_info.can_admin);
    // A member cannot administer.
    assert!(mom
        .admin(AdminOp::CreateInvite {
            user_id: None,
            new_user_name: None
        })
        .await
        .is_err());

    // Owner learns about Mom's phone.
    me.sync().await.unwrap();
    let mom_contact = me
        .contacts()
        .into_iter()
        .find(|c| c.name == "mama-phone")
        .unwrap();
    // Default policy between people: things done on purpose (files, clipboard, find my device),
    // but no automatic notification mirroring and no calls.
    assert_eq!(
        mom_contact.caps,
        vec![Cap::Files, Cap::Clipboard, Cap::Ring]
    );
    assert!(me
        .send_notification(&mom_contact.id, "Chat", "hi", "x")
        .await
        .is_err());

    // Photos to Mom work.
    let mut mom_events = mom.subscribe();
    let photo = tmp.join("holiday.jpg");
    std::fs::write(&photo, vec![1u8; 500_000]).unwrap();
    let mut ok = false;
    for _ in 0..20 {
        if me.send_file(&mom_contact.id, &photo).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(ok, "photo not delivered");
    let ev = tokio::time::timeout(Duration::from_secs(5), mom_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, Event::FileReceived { size: 500_000, .. }));

    // Mom's phone cannot mirror notifications to the owner (default policy).
    let me_contact = mom
        .contacts()
        .into_iter()
        .find(|c| c.name == "jiri-pc")
        .unwrap();
    assert!(mom
        .send_notification(&me_contact.id, "Chat", "hi", "x")
        .await
        .is_err());
    // Find my device works both ways by default, and can be stopped.
    assert!(mom.ring(&me_contact.id).await.is_ok());
    assert!(mom.ring_stop(&me_contact.id).await.is_ok());

    // Even if a sender ignored its own policy, the receiving side refuses.
    // Owner explicitly forbids Mom -> owner photos; Mom's stale copy must be refreshed on the receiver.
    let users = me.household_info().unwrap().users;
    let owner_id = users.iter().find(|u| u.name == "Jiri").unwrap().id.clone();
    let mom_id = users.iter().find(|u| u.name == "Mom").unwrap().id.clone();
    me.admin(AdminOp::SetRule {
        from_user: mom_id.clone(),
        to_user: owner_id.clone(),
        cap: Cap::Files,
        allow: false,
    })
    .await
    .unwrap();
    // Mom has NOT synced yet: her copy still allows it, but the receiver enforces the new rule.
    let err = mom
        .send_file(&me_contact.id, &photo)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("policy does not allow"), "{err}");

    // Allow notifications for the owner -> Mom only.
    me.admin(AdminOp::SetRule {
        from_user: owner_id.clone(),
        to_user: mom_id.clone(),
        cap: Cap::Notifications,
        allow: true,
    })
    .await
    .unwrap();
    me.send_notification(&mom_contact.id, "Photos", "New album", "Holiday")
        .await
        .unwrap();

    // Removing a device cuts it off.
    me.admin(AdminOp::RemoveDevice {
        id: mom_contact.id.clone(),
    })
    .await
    .unwrap();
    assert!(mom.sync().await.is_err());
    assert!(!mom.is_joined());
}
