#![cfg(unix)]
mod common;

use common::*;
use serde_json::json;

#[test]
fn restart_replaces_a_busy_held_program_in_place_without_ending_its_child() {
    let s = Session::new();
    let parent = run(&s, &["sleep", "100"]);
    let cwd = s.root.join("start");
    let last_cwd = s.root.join("last");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&last_cwd).unwrap();
    let body = script(
        &s,
        &format!(
            "cd '{}'; trap 'echo clean-exit; exit 0' HUP; sleep 100 & echo $! > '{}/descendant'; r state=working; wait",
            last_cwd.display(),
            s.root.display()
        ),
    );
    let mut rpc = s.connect();
    let started = rpc.call(
        1,
        "terminal.run",
        json!({
            "argv": ["sh", "-c", body], "keep": true, "parent": parent,
            "cwd": cwd, "env": {"HC_RESTART_FIXTURE": "fixture-env"}, "labels": {"role": "fixture"}
        }),
    );
    let t = started["result"]["address"].as_str().expect("started terminal");
    let child = run(&s, &["--parent", t, "--no-notify", "sleep", "100"]);
    let child_before = get(&s, &child);
    assert_eq!(child_before["die_with_parent"], true);
    let recovery = "printf 'recovered %s in %s\\n' \"$HC_RESTART_FIXTURE\" \"$PWD\"; exec sleep 100";
    s.json(&["keep", t, "--", "sh", "-c", recovery]);
    rpc.call(2, "terminal.sleep_options", json!({"terminal": t, "hold": true}));
    wait_until("working program and foreground cwd", || {
        let t = get(&s, t);
        t["status"]["state"] == "working" && t["foreground"]["cwd"] == json!(last_cwd)
    });
    let descendant: i64 = std::fs::read_to_string(s.root.join("descendant")).unwrap().trim().parse().unwrap();
    assert!(pid_alive(descendant));
    let before = get(&s, t);
    assert_eq!(before["restartable"], true);
    assert_eq!(s.err(&["sleep", t]).1["error"]["kind"], "not_eligible");

    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let after = s.json(&["restart", t]);
    for field in ["address", "cwd", "created_ms", "labels", "parent", "recover"] {
        assert_eq!(after[field], before[field], "{field}");
    }
    assert_eq!(after["state"], "live");
    assert_eq!(after["restartable"], true);
    assert_eq!(after["hold"], false);
    assert_ne!(after["pid"], before["pid"]);
    let mut phase = |wanted| {
        let event = next_event(&mut events, |e| {
            matches!(
                e["params"]["type"].as_str(),
                Some("sleep_options" | "slept" | "waking" | "woke" | "finished" | "lost")
            )
        });
        assert_eq!(event["params"]["type"], wanted, "{event}");
        event["params"]["data"].clone()
    };
    assert!(phase("slept")["at"].is_number());
    assert_eq!(phase("sleep_options")["hold"], false);
    let waking = phase("waking");
    let woke = phase("woke");
    assert!(waking["wake_attempt_id"].is_string());
    assert_eq!(waking["wake_attempt_id"], woke["wake_attempt_id"]);
    assert_eq!(woke["pid"], after["pid"]);
    wait_until("recovered process in last cwd and original environment", || {
        let output = text(&s, t);
        output.contains("clean-exit") && output.contains(&format!("recovered fixture-env in {}", last_cwd.display()))
    });
    assert!(!pid_alive(descendant));
    let child_after = get(&s, &child);
    assert_eq!(child_after["parent"], t);
    assert_eq!(child_after["pid"], child_before["pid"]);
    assert_eq!(child_after["state"], "live");
}

#[test]
fn restart_failed_recovery_is_a_failed_wake_and_leaves_the_session_file() {
    let s = Session::new();
    let file = s.root.join("session.jsonl");
    let session = b"{\"type\":\"session\"}\n";
    std::fs::write(&file, session).unwrap();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let recovery = s.root.join("missing");
    s.json(&["keep", &t, "--", recovery.to_str().unwrap(), "--session", file.to_str().unwrap()]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let (code, error) = s.err(&["restart", &t]);
    assert_ne!(code, 0);
    assert_eq!(error["error"]["kind"], "spawn_failed");
    let record = get(&s, &t);
    assert_eq!(record["state"], "asleep");
    assert_eq!(record["restartable"], true);
    assert!(record["wake_error"].is_string());
    assert!(record["wake_attempt_id"].is_string());
    let mut event = |kind| next_event(&mut events, |e| e["params"]["type"] == kind)["params"]["data"].clone();
    assert!(event("slept")["at"].is_number());
    assert_eq!(event("waking")["wake_attempt_id"], record["wake_attempt_id"]);
    assert_eq!(event("wake_failed")["wake_attempt_id"], record["wake_attempt_id"]);
    assert_eq!(std::fs::read(file).unwrap(), session);
}

#[test]
fn restart_rejects_ineligible_terminals_and_wakes_an_asleep_terminal() {
    let s = Session::new();
    let plain = run(&s, &["sleep", "100"]);
    let t = run(&s, &["--keep", "sleep", "100"]);
    for address in [&plain, &t] {
        assert_eq!(get(&s, address)["restartable"], false);
        assert_eq!(s.err(&["restart", address]).1["error"]["kind"], "not_eligible");
    }
    s.json(&["keep", &t, "--", "sleep", "100"]);
    let projected = s.connect().call(1, "terminal.get", json!({"terminal": t, "fields": ["restartable"]}));
    assert_eq!(projected["result"], json!({"restartable": true}));
    assert_eq!(s.json(&["sleep", &t])["restartable"], true);
    let woke = s.json(&["restart", &t]);
    assert_eq!(woke["state"], "live");
    assert_eq!(woke["address"], t);
    s.json(&["keep", &t, "--no-recover"]);
    assert_eq!(get(&s, &t)["restartable"], false);
    assert_eq!(s.err(&["restart", &t]).1["error"]["kind"], "not_eligible");
    s.json(&["keep", &t, "--", "sleep", "100"]);
    let finished = s.json(&["kill", &t]);
    assert_eq!(finished["state"], "finished");
    assert_eq!(finished["restartable"], false);
    assert_eq!(s.err(&["restart", &t]).1["error"]["kind"], "not_eligible");
}
