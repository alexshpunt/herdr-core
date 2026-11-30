#![cfg(unix)]
mod common;
use common::*;

#[test]
fn sleep_freezes_the_screen_across_restart_and_wake_resumes_in_place() {
    let s = Session::new();
    let t = run(&s, &["--keep", "--name", "sleeper", "sh", "-c", "echo before-sleep; exec sleep 100"]);
    s.json(&["keep", &t, "--", "sh", "-c", "echo after-wake; exec sleep 100"]);
    wait_until("initial output", || text(&s, &t).contains("before-sleep"));
    let old_pid = get(&s, &t)["pid"].as_i64().unwrap();
    let asleep = s.json(&["sleep", &t]);
    assert_eq!(asleep["state"], "asleep");
    assert!(asleep["slept_at"].is_number());
    assert!(!pid_alive(old_pid));
    assert!(text(&s, &t).contains("before-sleep"));
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, &t)["state"], "asleep");
    assert!(text(&s, &t).contains("before-sleep"));
    let awake = s.json(&["wake", &t]);
    assert_eq!(awake["state"], "live");
    assert_eq!(awake["address"], t);
    assert_eq!(awake["name"], "sleeper");
    wait_until("recovery output", || text(&s, &t).contains("after-wake"));
}

#[test]
fn wake_reports_a_started_program_even_if_it_exits_immediately() {
    use serde_json::json;
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &t, "--", "sh", "-c", "exit 0"]);
    s.json(&["sleep", &t]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    let awake = s.json(&["wake", &t]);
    assert_eq!(awake["state"], "live");
    next_event(&mut events, |e| e["params"]["type"] == "waking");
    next_event(&mut events, |e| e["params"]["type"] == "woke");
    wait_until("recovery program exits", || get(&s, &t)["state"] == "finished");
}

#[test]
fn sleep_rejects_plain_terminals() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    assert_eq!(s.err(&["sleep", &t]).1["error"]["kind"], "not_eligible");
    assert_eq!(get(&s, &t)["state"], "live");
}
#[test]
fn an_asleep_terminal_can_be_killed_and_removed() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    s.json(&["sleep", &t]);
    let killed = s.json(&["kill", &t]);
    assert_eq!(killed["state"], "finished");
    assert_eq!(killed["reason"], "killed");
    assert_eq!(s.json(&["rm", &t])["removed"], t);
}

#[test]
fn waking_a_previously_recovered_terminal_does_not_turn_its_exit_into_a_loss() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &t, "--", "sh", "-c", "read line; exit 0"]);
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(old as i32, libc::SIGTERM) }, 0);
    wait_until("loss recovery", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old));
    s.json(&["keep", &t, "--", "sh", "-c", "read line; exit 0"]);
    s.json(&["sleep", &t]);
    s.json(&["wake", &t]);
    s.json(&["send", &t, "finish"]);
    wait_until("normal exit", || get(&s, &t)["state"] == "finished");
    assert_eq!(get(&s, &t)["reason"], "exited");
}

#[test]
fn a_send_wakes_the_terminal_and_delivers_the_message() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &t, "--", "sh", "-c", "read line; echo received:$line; exec sleep 100"]);
    s.json(&["sleep", &t]);
    s.json(&["send", &t, "hello"]);
    wait_until("message delivered", || text(&s, &t).contains("received:hello"));
    assert_eq!(get(&s, &t)["state"], "live");
}

#[test]
fn failed_wake_leaves_the_screen_and_reports_the_error() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "echo frozen-screen; exec sleep 100"]);
    s.json(&["keep", &t, "--", "/no/such/recovery-command"]);
    wait_until("initial output", || text(&s, &t).contains("frozen-screen"));
    let mut events = s.connect();
    events.call(1, "events.subscribe", serde_json::json!({"terminal": t}));
    s.json(&["sleep", &t]);
    assert_eq!(s.err(&["wake", &t]).1["error"]["kind"], "spawn_failed");
    let r = get(&s, &t);
    assert_eq!(r["state"], "asleep");
    assert!(r["wake_error"].is_string());
    assert!(text(&s, &t).contains("frozen-screen"));
    next_event(&mut events, |e| e["params"]["type"] == "waking");
    let failure = next_event(&mut events, |e| e["params"]["type"] == "wake_failed");
    assert!(failure["params"]["data"]["reason"].is_string());
}
#[test]
fn asleep_attach_reports_state_and_frozen_screen_and_refuses_input() {
    use common::framed::{Framed, Viewer};
    use herdr_core::wire;
    use serde_json::json;
    use std::time::Duration;
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "echo frozen-screen; exec sleep 100"]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    let mut live = Viewer::attach(&s, &t, 80, 24, json!({}));
    live.shows("frozen-screen");
    s.json(&["sleep", &t]);
    live.until("sleep closes stream", |v| v.closed.is_some());
    assert_eq!(live.closed.as_ref().unwrap()["reason"], "slept");
    let mut frozen = Framed::open(&s);
    let reply = frozen.call("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24}));
    assert_eq!(reply["result"]["terminal"]["state"], "asleep");
    assert!(reply["result"]["terminal"]["slept_at"].is_number());
    assert_eq!(reply["result"]["automatic_input"], false);
    let channel = reply["result"]["channel"].as_u64().unwrap() as u32;
    let frame = frozen.stash.pop_front().or_else(|| frozen.read(Duration::from_secs(2))).expect("frozen screen");
    assert_eq!((frame.0, frame.1), (channel, wire::DATA));
    assert!(String::from_utf8_lossy(&frame.2).contains("frozen-screen"));
    frozen.send(channel, wire::DATA, b"ignored input\r");
    assert_eq!(s.err(&["keys", &t, "enter"]).1["error"]["kind"], "asleep");
    assert!(!text(&s, &t).contains("ignored input"));
    s.json(&["wake", &t]);
    let closed = frozen.read(Duration::from_secs(2)).expect("closed after wake");
    assert_eq!((closed.0, closed.1), (channel, wire::CLOSE));
}

#[test]
fn sleeping_screen_survives_an_unexpected_core_exit() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "echo crash-frozen; exec sleep 100"]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    wait_until("screen drawn", || text(&s, &t).contains("crash-frozen"));
    s.json(&["sleep", &t]);
    let pid = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    wait_until("core stopped", || !pid_alive(pid));
    s.json(&["server", "start"]);
    assert_eq!(get(&s, &t)["state"], "asleep");
    assert!(text(&s, &t).contains("crash-frozen"));
}

#[test]
fn sleep_ends_program_descendants_as_well_as_the_terminal_program() {
    let s = Session::new();
    let pidfile = s.root.join("descendant.pid");
    let body = format!("sleep 100 & echo $! > '{}'; wait", pidfile.display());
    let t = run(&s, &["--keep", "sh", "-c", &body]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    wait_until("descendant started", || {
        std::fs::read_to_string(&pidfile).is_ok_and(|s| s.trim().parse::<i64>().is_ok())
    });
    let child: i64 = std::fs::read_to_string(pidfile).unwrap().trim().parse().unwrap();
    assert!(pid_alive(child));
    s.json(&["sleep", &t]);
    wait_until("descendant ended", || !pid_alive(child));
}

#[test]
fn a_sleeping_child_still_ends_with_its_parent() {
    let s = Session::new();
    let parent = run(&s, &["sleep", "100"]);
    let child = run(&s, &["--keep", "--parent", &parent, "sleep", "100"]);
    s.json(&["keep", &child, "--", "sleep", "100"]);
    s.json(&["sleep", &child]);
    s.json(&["kill", &parent]);
    wait_until("child ends with parent", || get(&s, &child)["state"] == "finished");
}

#[test]
fn older_records_without_activity_get_a_full_idle_period_after_upgrade() {
    use serde_json::json;
    use std::time::Duration;
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    let mut rpc = s.connect();
    rpc.call(1, "server.sleep_settings", json!({"sleep_after": 3}));
    let pid = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    wait_until("core stopped", || !pid_alive(pid));
    let registry = s.root.join("state/herdr-core/test/terminals.json");
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    for record in state["terminals"].as_object_mut().unwrap().values_mut() {
        record.as_object_mut().unwrap().remove("activity_ms");
    }
    std::fs::write(&registry, serde_json::to_vec(&state).unwrap()).unwrap();
    s.json(&["server", "start"]);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(get(&s, &t)["state"], "live");
    wait_until("idle period passes", || get(&s, &t)["state"] == "asleep");
}

#[test]
fn a_hold_and_a_live_child_each_prevent_sleep() {
    use serde_json::json;
    let s = Session::new();
    let parent = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &parent, "--", "sleep", "100"]);
    let mut rpc = s.connect();
    rpc.call(1, "terminal.sleep_options", json!({"terminal": parent, "hold": true}));
    assert_eq!(s.err(&["sleep", &parent]).1["error"]["kind"], "not_eligible");
    rpc.call(2, "terminal.sleep_options", json!({"terminal": parent, "hold": false}));
    let child = run(&s, &["--parent", &parent, "sleep", "100"]);
    assert_eq!(s.err(&["sleep", &parent]).1["error"]["kind"], "not_eligible");
    s.json(&["kill", &child]);
    assert_eq!(s.json(&["sleep", &parent])["state"], "asleep");
}

#[test]
fn working_status_prevents_sleep_and_idle_status_survives_wake() {
    use serde_json::json;
    use std::time::Duration;
    let s = Session::new();
    let body = script(&s, "r state=working; w idle; r state=idle; sleep 100");
    let t = run(&s, &["--keep", "sh", "-c", &body]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    wait_until("working report", || get(&s, &t)["status"]["state"] == "working");
    let mut rpc = s.connect();
    rpc.call(1, "server.sleep_settings", json!({"sleep_after": 1}));
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(get(&s, &t)["state"], "live");
    assert_eq!(s.err(&["sleep", &t]).1["error"]["kind"], "not_eligible");
    touch(&s, "idle");
    wait_until("idle report", || get(&s, &t)["status"]["state"] == "idle");
    let asleep = s.json(&["sleep", &t]);
    assert_eq!(asleep["status"]["state"], "idle");
    let awake = s.json(&["wake", &t]);
    assert_eq!(awake["status"]["state"], "idle");
}

#[test]
fn timeout_override_and_hold_control_automatic_sleep_and_survive_restart() {
    use serde_json::json;
    use std::time::Duration;
    let s = Session::new();
    let t = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &t, "--", "sleep", "100"]);
    let mut rpc = s.connect();
    let held = rpc.call(1, "terminal.sleep_options", json!({"terminal": t, "sleep_after": 0, "hold": true}));
    assert_eq!(rpc.call(2, "server.sleep_settings", json!({"sleep_after": 1}))["result"]["sleep_after"], 1);
    assert_eq!(held["result"]["effective_sleep_after"], 0);
    assert_eq!(held["result"]["sleep_after_source"], "override");
    s.json(&["server", "restart"]);
    let r = get(&s, &t);
    assert_eq!(r["hold"], true);
    assert_eq!(r["sleep_after"], 0);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(get(&s, &t)["state"], "live");
    let mut rpc = s.connect();
    let changed = rpc.call(3, "terminal.sleep_options", json!({"terminal": t, "sleep_after": null, "hold": null}));
    assert_eq!(changed["result"]["effective_sleep_after"], 1);
    assert_eq!(changed["result"]["sleep_after_source"], "machine");
    assert_eq!(changed["result"]["hold"], false);
    wait_until("idle terminal sleeps", || get(&s, &t)["state"] == "asleep");
    let list = s.json(&["ls"]);
    assert_eq!(list["asleep"], 1);
    assert_eq!(list["hidden_finished"], 0);
}
