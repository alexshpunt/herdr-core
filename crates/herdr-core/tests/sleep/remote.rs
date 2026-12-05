use crate::common::*;
use serde_json::{Value, json};

fn local_with_machines(machines: &[(&str, &Session)]) -> Session {
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, machines));
    local.env.push(("HC_RECONNECT_MS".into(), "200".into()));
    for (name, _) in machines {
        local.json(&["machine", "add", name]);
    }
    local
}

#[test]
fn forwarded_sleep_refusal_preserves_details_and_localizes_the_blocker() {
    let remote = Session::new();
    let local = local_with_machines(&[("rohan", &remote)]);
    let parent = run(&remote, &["--keep", "sleep", "100"]);
    remote.json(&["keep", &parent, "--", "sleep", "100"]);
    let child = run(&remote, &["--parent", &parent, "--name", "worker", "sleep", "100"]);

    let owner = remote.connect().call(1, "terminal.sleep", json!({"terminal": parent}))["error"].clone();
    assert_eq!(owner["data"]["reason"], "live_child");
    assert_eq!(owner["data"]["blocker_count"], 1);
    assert_eq!(owner["data"]["blocker"], json!({"terminal": child, "name": "worker", "program": "sleep"}));
    let remote_address = format!("rohan/{parent}");
    let from_remote = local.connect().call(1, "terminal.sleep", json!({"terminal": remote_address}))["error"].clone();
    let mut expected = owner;
    expected["data"]["blocker"]["terminal"] = json!(format!("rohan/{child}"));
    assert_eq!(from_remote, expected);

    let (_, cli) = local.err(&["--json", "sleep", &remote_address]);
    let mut expected_cli = expected["data"].clone();
    expected_cli["message"] = expected["message"].clone();
    assert_eq!(cli, json!({"error": expected_cli}));
}

#[test]
fn sleep_refusal_counts_mirrored_children_after_local_children() {
    let rohan = Session::new();
    let apple = Session::new();
    let local = local_with_machines(&[("rohan", &rohan), ("apple", &apple)]);
    let parent = run(&local, &["--keep", "sleep", "100"]);
    local.json(&["keep", &parent, "--", "sleep", "100"]);
    let start_mirror = |on| {
        let out = local
            .cmd()
            .env("HC_TERMINAL_ID", &parent)
            .args(["--json", "run", "--bg", "--on", on, "--name", "remote-worker", "/bin/sleep", "100"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let mirrors = [start_mirror("rohan"), start_mirror("apple")];
    let child = run(&local, &["--parent", &parent, "sleep", "100"]);
    let snapshot = || local.connect().call(1, "events.subscribe", json!({}))["result"]["terminals"].clone();
    wait_until("the remote child is mirrored with its local parent", || {
        let snapshot = snapshot();
        mirrors.iter().all(|mirror| {
            snapshot.as_array().unwrap().iter().any(|t| t["address"] == mirror["address"] && t["parent"] == parent)
        })
    });

    let refusal = || local.connect().call(1, "terminal.sleep", json!({"terminal": parent}))["error"]["data"].clone();
    let both = refusal();
    assert_eq!(both["blocker"]["terminal"], child);
    assert_eq!(both["blocker_count"], 3);
    local.json(&["kill", &child]);
    let mirrored_only = refusal();
    assert_eq!(
        mirrored_only["blocker"],
        json!({"terminal": mirrors[1]["address"], "name": "remote-worker", "program": "sleep"})
    );
    assert_eq!(mirrored_only["blocker_count"], 2);
}
