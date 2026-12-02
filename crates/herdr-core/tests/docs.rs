#![cfg(unix)]

mod common;

use common::*;
use serde_json::json;

#[test]
fn a_subscription_can_ask_for_documents_by_name() {
    let s = Session::new();
    let live = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    // One subscriber names a document, the other asks for everything.
    let mut named = s.connect();
    let snapshot = named.call(1, "events.subscribe", json!({"docs": ["app"]}));
    assert_eq!(snapshot["result"]["terminals"], json!([]));
    let mut all = s.connect();
    let snapshot = all.call(1, "events.subscribe", json!({}));
    assert_eq!(snapshot["result"]["terminals"][0]["address"], live);
    c.call(2, "doc.set", json!({"name": "other", "value": 1, "version": 0}));
    c.call(3, "doc.set", json!({"name": "app", "value": 2, "version": 0}));
    // The named subscriber skipped `other`: its first document event is `app`.
    let named_event = next_event(&mut named, |m| m["params"]["type"] == "doc");
    assert_eq!(named_event["params"]["data"]["name"], "app");
    // The unfiltered one hears both, in order.
    let first = next_event(&mut all, |m| m["params"]["type"] == "doc");
    let second = next_event(&mut all, |m| m["params"]["type"] == "doc");
    assert_eq!(first["params"]["data"]["name"], "other");
    assert_eq!(second["params"]["data"]["name"], "app");
}

#[test]
fn documents_are_versioned_persisted_and_evented() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    assert_eq!(c.call(1, "doc.get", json!({"name": "app"}))["result"], json!({"value": null, "version": 0}));
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({}));
    let value = json!({"terminal": "t1", "nested": [1, true, null]});
    assert_eq!(
        c.call(2, "doc.set", json!({"name": "app", "value": value, "version": 0}))["result"],
        json!({"version": 1})
    );
    let event = next_event(&mut events, |m| m["params"]["type"] == "doc");
    assert_eq!(event["params"]["data"], json!({"name": "app", "version": 1}));
    assert!(event["params"].get("terminal").is_none());
    let stale = c.call(3, "doc.set", json!({"name": "app", "value": "stale", "version": 0}));
    assert_eq!(stale["error"]["data"]["kind"], "conflict");
    assert!(stale["error"]["message"].as_str().unwrap().contains('1'));
    s.hc(&["server", "restart"]);
    s.json(&["server", "status"]);
    let mut c = s.connect();
    assert_eq!(c.call(4, "doc.get", json!({"name": "app"}))["result"], json!({"value": value, "version": 1}));
    assert_eq!(
        c.call(5, "doc.set", json!({"name": "app", "value": null, "version": 1}))["result"],
        json!({"version": 2})
    );
    assert_eq!(c.call(6, "doc.get", json!({"name": "app"}))["result"], json!({"value": null, "version": 2}));
    s.hc(&["server", "stop"]);
    s.json(&["server", "status"]);
    assert_eq!(s.connect().call(7, "doc.get", json!({"name": "app"}))["result"]["version"], 2);
}

#[test]
fn updating_one_legacy_document_leaves_the_rest_untouched() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    std::fs::create_dir_all(&state).unwrap();
    let legacy = json!({"app": {"value": "before", "version": 4}, "other": {"value": null, "version": 3}});
    let path = state.join("docs.json");
    let baseline = serde_json::to_vec(&legacy).unwrap();
    std::fs::write(&path, &baseline).unwrap();
    let pid = s.json(&["server", "status"])["pid"].as_i64().unwrap() as i32;
    let mut c = s.connect();
    assert_eq!(
        c.call(1, "doc.set", json!({"name": "app", "value": "after", "version": 4}))["result"],
        json!({"version": 5})
    );
    assert_eq!(std::fs::read(&path).unwrap(), baseline, "unrelated documents were rewritten");

    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    wait_until("core no longer listens", || !s.connect_ok());
    s.json(&["server", "status"]);
    let mut c = s.connect();
    assert_eq!(c.call(1, "doc.get", json!({"name": "app"}))["result"], json!({"value": "after", "version": 5}));
    assert_eq!(c.call(2, "doc.get", json!({"name": "other"}))["result"], legacy["other"]);
    s.json(&["server", "stop"]);
    let mut rolled_back: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(rolled_back, json!({"app": {"value": "after", "version": 5}, "other": legacy["other"]}));
    // The old release only knows docs.json. Its later writes beat the overlay on re-upgrade.
    rolled_back["app"] = json!({"value": null, "version": 6});
    std::fs::write(&path, serde_json::to_vec(&rolled_back).unwrap()).unwrap();
    s.json(&["server", "status"]);
    assert_eq!(s.connect().call(1, "doc.get", json!({"name": "app"}))["result"], rolled_back["app"]);
}

#[test]
fn a_failed_document_checkpoint_does_not_prevent_stop_or_lose_the_document() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    assert_eq!(
        c.call(1, "doc.set", json!({"name": "app", "value": "new", "version": 0}))["result"],
        json!({"version": 1})
    );
    let blocked = s.root.join("state/herdr-core/test/docs.tmp");
    std::fs::create_dir(&blocked).unwrap();
    assert_eq!(s.json(&["server", "stop"])["stopped"], true);
    std::fs::remove_dir(blocked).unwrap();
    s.json(&["server", "status"]);
    assert_eq!(s.connect().call(1, "doc.get", json!({"name": "app"}))["result"], json!({"value": "new", "version": 1}));
}

#[test]
fn deletion_forgets_the_name_but_never_reuses_its_old_version() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let mut c = s.connect();
    c.call(1, "doc.set", json!({"name": "app", "value": "first", "version": 0}));
    let second = c.call(2, "doc.set", json!({"name": "app", "value": "second", "version": 1}));
    let overlay_version = second["result"]["version"].as_u64().unwrap();

    // An older release can update only the checkpoint, leaving a stale per-name file.
    s.json(&["server", "stop"]);
    let state = s.root.join("state/herdr-core/test");
    let checkpoint_path = state.join("docs.json");
    let checkpoint = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&checkpoint_path).unwrap()).unwrap();
    assert_eq!(checkpoint()["app"]["version"], overlay_version);
    let old = overlay_version + 1;
    let latest = json!({"value": "checkpoint", "version": old});
    std::fs::write(&checkpoint_path, json!({"app": latest}).to_string()).unwrap();
    let path = state.join("docs/doc-app.json");
    let overlay = std::fs::read(&path).unwrap();

    let server = s.json(&["server", "start"]);
    let blocked = state.join("docs-floor.tmp");
    std::fs::create_dir(&blocked).unwrap();
    let mut c = s.connect();
    assert_eq!(
        c.call(3, "doc.delete", json!({"name": "app", "version": old - 1}))["error"]["data"]["kind"],
        "conflict"
    );
    assert!(path.is_file());
    assert_eq!(checkpoint()["app"]["version"], old);
    assert_eq!(c.call(4, "doc.delete", json!({"name": "app", "version": old}))["error"]["data"]["kind"], "internal");
    assert!(path.is_file());
    assert_eq!(checkpoint()["app"]["version"], old);
    std::fs::remove_dir(blocked).unwrap();

    let retired_checkpoint = state.join(".docs-retired");
    std::fs::create_dir(&retired_checkpoint).unwrap();
    let deletion = json!({"name": "app", "version": old});
    let blocked_delete = c.call(4, "doc.delete", deletion.clone());
    assert_eq!(blocked_delete["error"]["data"]["kind"], "internal", "{blocked_delete}");
    assert_eq!(checkpoint()["app"], latest);
    assert!(path.is_file());
    std::fs::remove_dir(&retired_checkpoint).unwrap();

    // If only the checkpoint moves, even a crash must keep the current version.
    let retired = state.join("docs/.retired");
    std::fs::create_dir(&retired).unwrap();
    let blocked_delete = c.call(4, "doc.delete", deletion.clone());
    assert_eq!(blocked_delete["error"]["data"]["kind"], "internal", "{blocked_delete}");
    assert!(!checkpoint_path.exists());
    assert_eq!(c.call(5, "doc.get", json!({"name": "app"}))["result"], latest);
    let pid = server["pid"].as_i64().unwrap() as libc::pid_t;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    wait_until("core socket closed after kill", || !s.connect_ok());
    std::fs::remove_dir(&retired).unwrap();
    let server = s.json(&["server", "start"]);
    let mut c = s.connect();
    assert_eq!(c.call(5, "doc.get", json!({"name": "app"}))["result"], latest);

    assert_eq!(c.call(4, "doc.delete", deletion)["result"], json!({"removed": "app"}));
    assert_eq!(std::fs::read_dir(state.join("docs")).unwrap().count(), 0, "no per-name tombstones");
    assert!(!path.exists());
    assert!(!checkpoint_path.exists());
    assert_eq!(c.call(5, "doc.get", json!({"name": "app"}))["result"], json!({"value": null, "version": 0}));
    let stale = json!({"name": "app", "value": "stale", "version": old});
    assert_eq!(c.call(6, "doc.set", stale.clone())["error"]["data"]["kind"], "conflict");
    assert_eq!(c.call(7, "doc.delete", json!({"name": "app", "version": old}))["error"]["data"]["kind"], "conflict");

    // A crash cannot rely on the clean-stop checkpoint to finish the deletion.
    let pid = server["pid"].as_i64().unwrap() as libc::pid_t;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    wait_until("core socket closed after kill", || !s.connect_ok());
    // Simulate a process that died after the durable move but before scratch cleanup.
    std::fs::write(&retired, overlay).unwrap();
    s.json(&["server", "start"]);
    assert!(!retired.exists(), "startup collects interrupted retirement");
    let mut c = s.connect();
    assert_eq!(c.call(8, "doc.get", json!({"name": "app"}))["result"], json!({"value": null, "version": 0}));
    let created = c.call(9, "doc.set", json!({"name": "app", "value": "new", "version": 0}));
    assert!(created["result"]["version"].as_u64().unwrap() > old, "{created}");
    assert_eq!(c.call(10, "doc.set", stale)["error"]["data"]["kind"], "conflict");
}

#[test]
fn listing_a_prefix_includes_legacy_and_null_documents_until_they_are_deleted() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    std::fs::create_dir_all(&state).unwrap();
    let file = state.join("docs.json");
    let other = json!({"value": "keep", "version": 6});
    std::fs::write(&file, json!({"a.legacy": {"value": true, "version": 9}, "other": other}).to_string()).unwrap();

    s.json(&["server", "start"]);
    let mut c = s.connect();
    let version = c.call(1, "doc.set", json!({"name": "a.new", "value": null, "version": 0}))["result"]["version"]
        .as_u64()
        .unwrap();
    let prefix = json!({"prefix": "a."});
    assert_eq!(
        c.call(2, "doc.list", prefix.clone())["result"],
        json!({"docs": [{"name": "a.legacy", "version": 9}, {"name": "a.new", "version": version}]})
    );
    assert_eq!(c.call(3, "doc.list", json!({"prefix": "none."}))["result"], json!({"docs": []}));
    assert_eq!(
        c.call(4, "doc.delete", json!({"name": "a.legacy", "version": 9}))["result"],
        json!({"removed": "a.legacy"})
    );
    assert_eq!(c.call(5, "doc.list", prefix)["result"], json!({"docs": [{"name": "a.new", "version": version}]}));
    assert_eq!(c.call(6, "doc.get", json!({"name": "other"}))["result"], other);
    assert!(!file.exists(), "delete retires the checkpoint instead of rewriting it");
    assert!(state.join("docs/doc-other.json").is_file(), "unrelated legacy record survives independently");
    s.json(&["server", "stop"]);
    let legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(legacy, json!({"other": other, "a.new": {"value": null, "version": version}}));
}

#[test]
fn corrupt_documents_are_quarantined_without_stopping_the_core() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("docs.json"), b"{broken").unwrap();
    s.json(&["server", "status"]);
    assert_eq!(std::fs::read(state.join("docs.json.bad")).unwrap(), b"{broken");
    let mut c = s.connect();
    assert_eq!(c.call(1, "doc.get", json!({"name": "app"}))["result"], json!({"value": null, "version": 0}));
    assert_eq!(c.call(2, "doc.set", json!({"name": "app", "value": true, "version": 0}))["result"]["version"], 1);
}

#[test]
fn exactly_one_client_can_write_a_version() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let writers: Vec<_> = (0..2)
        .map(|value| {
            let mut c = s.connect();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                c.call(1, "doc.set", json!({"name": "app", "value": value, "version": 0}))
            })
        })
        .collect();
    let replies: Vec<_> = writers.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(replies.iter().filter(|r| r["result"]["version"] == 1).count(), 1);
    assert_eq!(replies.iter().filter(|r| r["error"]["data"]["kind"] == "conflict").count(), 1);
}

#[test]
fn terminal_filtered_subscribers_do_not_hear_document_changes() {
    let s = Session::new();
    let terminal = s.json(&["run", "--bg", "sleep", "30"])["address"].as_str().unwrap().to_string();
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    let mut c = s.connect();
    c.call(1, "doc.set", json!({"name": "app", "value": true, "version": 0}));
    c.call(2, "terminal.label", json!({"terminal": terminal, "labels": {"test": "yes"}}));
    let event = next_event(&mut events, |m| m["method"] == "event");
    assert_eq!(event["params"]["type"], "labels");
}

#[test]
fn documents_reject_invalid_names_and_oversized_values() {
    let s = Session::new();
    s.json(&["server", "status"]);
    let mut c = s.connect();
    for name in ["", "bad/name", "t1"] {
        assert_eq!(c.call(1, "doc.get", json!({"name": name}))["error"]["data"]["kind"], "invalid_params");
    }
    let result = c.call(2, "doc.set", json!({"name": "app", "value": "x".repeat(1024 * 1024), "version": 0}));
    assert_eq!(result["error"]["data"]["kind"], "invalid_params");
    assert_eq!(c.call(3, "doc.get", json!({"name": "app"}))["result"]["version"], 0);
}

#[test]
fn reconnecting_a_machine_tells_document_readers_to_refetch() {
    let remote = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &remote)]));
    s.env.push(("HC_RECONNECT_MS".into(), "200".into()));
    s.json(&["machine", "add", "rohan"]);
    run(&s, &["sleep", "100"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"docs": ["app"]}));
    let mut c = s.connect();
    c.call(1, "doc.set", json!({"on": "rohan", "name": "app", "value": "before", "version": 0}));
    next_event(&mut events, |m| m["params"]["type"] == "doc");

    std::fs::write(s.root.join("down"), "").unwrap();
    remote.hc(&["server", "restart"]);
    wait_until("remote unreachable", || s.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    remote.json(&["server", "status"]);
    assert_eq!(
        remote.connect().call(2, "doc.set", json!({"name": "app", "value": "during gap", "version": 1}))["result"]["version"],
        2
    );
    std::fs::remove_file(s.root.join("down")).unwrap();
    let missed = next_event(&mut events, |m| m["method"] == "missed");
    assert!(missed["params"]["seq"].is_u64());
    assert_eq!(missed["params"]["terminals"], json!([]));
    assert_eq!(
        c.call(3, "doc.get", json!({"on": "rohan", "name": "app"}))["result"],
        json!({"value": "during gap", "version": 2})
    );
}

#[test]
fn documents_work_through_another_core_without_rewriting_json() {
    let remote = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &remote)]));
    s.json(&["machine", "add", "rohan"]);
    wait_until("connected", || s.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    s.json(&["machine", "rename", "rohan", "desktop"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({}));
    let mut c = s.connect();
    let value = json!({"terminal": "t1", "parent": "t2", "nested": {"address": "t3"}});
    assert_eq!(
        c.call(1, "doc.set", json!({"on": "desktop", "name": "app", "value": value, "version": 0}))["result"]["version"],
        1
    );
    assert_eq!(
        c.call(2, "doc.get", json!({"on": "desktop", "name": "app"}))["result"],
        json!({"value": value, "version": 1})
    );
    let event = next_event(&mut events, |m| m["params"]["type"] == "doc");
    assert_eq!(event["params"]["data"], json!({"name": "app", "version": 1}));
    assert_eq!(event["params"]["machine"], "desktop");
    assert_eq!(c.call(3, "doc.get", json!({"name": "app"}))["result"]["version"], 0);
    assert_eq!(
        c.call(4, "doc.list", json!({"on": "desktop", "prefix": ""}))["result"],
        json!({"docs": [{"name": "app", "version": 1}]})
    );
    assert_eq!(
        c.call(5, "doc.delete", json!({"on": "desktop", "name": "app", "version": 1}))["result"],
        json!({"removed": "app"})
    );
    let event = next_event(&mut events, |m| m["params"]["type"] == "doc");
    assert_eq!(event["params"]["data"], json!({"name": "app", "version": 0}));
    assert_eq!(event["params"]["machine"], "desktop");
}
