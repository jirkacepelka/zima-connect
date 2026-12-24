//! Refusals carry a code, so nothing has to be decided by an English sentence.
mod raw;

use raw::*;
use serde_json::{json, Value};
use zima_connect_net::{Code, Node, Refused};

/// The server answers `sync` with this error; is the node still in the household?
async fn after(name: &str, error: Value) -> (bool, Refused) {
    let node = Node::start(cfg(&tmp(name), "a")).await.unwrap();
    let hub = endpoint().await;
    join(&hub, &node).await;
    let (r, _) = tokio::join!(node.sync(), answer(&hub, error));
    let refused = r.unwrap_err().downcast::<Refused>().unwrap();
    (node.is_joined(), refused)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_is_recognised_by_the_code() {
    let (joined, e) = after(
        "code",
        json!({ "t": "err", "message": "zařízení sem nepatří", "code": "not_member" }),
    )
    .await;
    assert!(!joined);
    assert_eq!(e.code, Code::NotMember);
    assert_eq!(e.to_string(), "zařízení sem nepatří");
}

/// Forgetting the household is serious: a sentence that only looks similar must not cause it.
#[tokio::test(flavor = "multi_thread")]
async fn another_error_with_the_same_words_changes_nothing() {
    let m = "“not part of this household” is no valid name";
    let e = json!({ "t": "err", "message": m, "code": "not_allowed" });
    assert!(after("words", e).await.0);
    // A code from the future means "some other reason".
    let e = json!({ "t": "err", "message": "x", "code": "too_sunny" });
    let (joined, e) = after("future", e).await;
    assert!(joined);
    assert_eq!(e.code, Code::Other);
}

/// Servers up to 0.5.5 send only the sentence.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_server_is_still_understood() {
    let e = json!({ "t": "err", "message": "device is not part of this household" });
    assert!(!after("old", e).await.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_says_why_it_refuses() {
    let node = Node::start(cfg(&tmp("why"), "a")).await.unwrap();
    let ep = endpoint().await;
    let (addr, _) = open_ticket(&node.pairing_ticket().await.unwrap());
    let ping = ask(&ep, &addr, json!({ "t": "ping" })).await.unwrap();
    assert_eq!(ping["code"], "not_paired");
    let bad = json!({ "t": "pair", "secret": "no", "name": "x", "platform": "x" });
    assert_eq!(ask(&ep, &addr, bad).await.unwrap()["code"], "bad_code");
    pair(&ep, &node, json!({})).await;
    let r = json!({ "t": "remote", "input": { "k": "text", "text": "x" } });
    assert_eq!(ask(&ep, &addr, r).await.unwrap()["code"], "not_allowed");
    let r = ask(&ep, &addr, json!({ "t": "teleport" })).await.unwrap();
    assert_eq!(r["code"], "unknown_request");
}
