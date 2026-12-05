#![cfg(unix)]
mod common;
#[path = "sleep/remote.rs"]
mod remote;
use common::*;
#[tokio::test]
async fn changing_machine_timeout_concurrently_with_terminal_options_keeps_the_new_default() {
    use herdr_core::{api, paths::Paths, runtime::Core, terminals::NewTerminal};
    use serde_json::json;
    use std::{ffi::CString, io::Write, os::unix::ffi::OsStrExt, sync::mpsc, time::Duration};

    let s = Session::new();
    let paths = Paths {
        state: s.root.join("unit-state"),
        config: s.root.join("sleep-config.toml"),
        socket: s.root.join("unit-run/core.sock"),
        holder_socket: s.root.join("unit-run/holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = core.lock().reg.create(NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 1).unwrap();
    let config = core.paths.config.clone();
    let fifo = CString::new(config.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let worker = tokio::task::spawn_blocking({
        let core = core.clone();
        move || {
            let (opened_tx, opened_rx) = mpsc::channel();
            let (feed_tx, feed_rx) = mpsc::channel();
            let writer_path = config.clone();
            let writer = std::thread::spawn(move || {
                let mut pipe = std::fs::OpenOptions::new().write(true).open(writer_path).unwrap();
                opened_tx.send(()).unwrap();
                feed_rx.recv().unwrap();
                pipe.write_all(b"sleep_after = 900\n").unwrap();
            });
            let options_core = core.clone();
            let options = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async {
                    let call = api::Call { core: &options_core, conn: None, plain: None };
                    api::dispatch(&call, "terminal.sleep_options", json!({"terminal": format!("t{id}"), "hold": true}))
                        .await
                        .unwrap()
                })
            });
            opened_rx.recv_timeout(Duration::from_secs(10)).expect("options read the original config");
            let options_holds_lock = core.state.try_lock().is_err();
            std::fs::remove_file(&config).unwrap();
            std::fs::write(&config, "sleep_after = 900\n").unwrap();
            let setter_core = core.clone();
            let setter = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async {
                    let call = api::Call { core: &setter_core, conn: None, plain: None };
                    api::dispatch(&call, "server.sleep_settings", json!({"sleep_after": 42})).await.unwrap()
                })
            });
            if !options_holds_lock {
                setter.join().unwrap();
                feed_tx.send(()).unwrap();
                options.join().unwrap();
            } else {
                feed_tx.send(()).unwrap();
                options.join().unwrap();
                setter.join().unwrap();
            }
            writer.join().unwrap();
            assert_eq!(core.lock().reg.terminals[&id].effective_sleep_after, 42);
        }
    });
    worker.await.unwrap();
}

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

#[tokio::test]
async fn overlapping_wakes_share_an_attempt_that_survives_interrupted_startup() {
    use herdr_core::{api, paths::Paths, runtime::Core, terminals::NewTerminal};
    use serde_json::json;
    use std::{
        future::Future,
        task::{Context, Waker},
    };

    let s = Session::new();
    let paths = Paths {
        state: s.root.join("unit-state"),
        config: s.root.join("sleep-config.toml"),
        socket: s.root.join("unit-run/core.sock"),
        holder_socket: s.root.join("unit-run/holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = core.lock().reg.create(NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 1).unwrap();
    let terminal = {
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        t.state = "asleep".into();
        t.address.clone()
    };
    let call = api::Call { core: &core, conn: None, plain: None };
    let params = json!({"terminal": terminal});
    let mut first = std::pin::pin!(api::dispatch(&call, "terminal.wake", params.clone()));
    let mut second = std::pin::pin!(api::dispatch(&call, "terminal.wake", params));
    let attempt = || core.lock().reg.terminals[&id].wake_attempt_id.clone().expect("pending wake attempt");

    // Poll both RPCs on this thread before the scheduled holder launch can run.
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    let first_attempt = attempt();
    assert!(second.as_mut().poll(&mut cx).is_pending());
    assert_eq!(attempt(), first_attempt);

    let restarted = Paths {
        state: s.root.join("restarted-state"),
        config: s.root.join("sleep-config.toml"),
        socket: s.root.join("restarted-run/core.sock"),
        holder_socket: s.root.join("restarted-run/holder.sock"),
    };
    restarted.create_dirs().unwrap();
    // Load the checkpoint that a broker interrupted during this wake would see.
    let saved = serde_json::to_vec(&core.lock().reg).unwrap();
    std::fs::write(restarted.state.join("terminals.json"), saved).unwrap();
    let restarted = Core::start(restarted, api::CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let st = restarted.lock();
    let record = &st.reg.terminals[&id];
    assert_eq!(record.state, "asleep");
    assert_eq!(record.wake_error.as_deref(), Some("core restarted during wake"));
    assert_eq!(record.wake_attempt_id.as_deref(), Some(first_attempt.as_str()));
}

#[test]
fn failed_wake_leaves_the_screen_and_reports_the_error() {
    let s = Session::new();
    let t = run(&s, &["--keep", "sh", "-c", "echo frozen-screen; exec sleep 100"]);
    s.json(&["keep", &t, "--", "/no/such/recovery-command"]);
    wait_until("initial output", || text(&s, &t).contains("frozen-screen"));
    let mut events = s.connect();
    events.call(1, "events.subscribe", serde_json::json!({"terminal": t}));
    let slept = s.json(&["sleep", &t]);
    assert!(slept["wake_attempt_id"].is_null());
    let fail = |events: &mut common::Conn| {
        assert_eq!(s.err(&["wake", &t]).1["error"]["kind"], "spawn_failed");
        let record = get(&s, &t);
        assert_eq!(record["state"], "asleep");
        assert_eq!(record["slept_at"], slept["slept_at"]);
        assert!(record["wake_error"].is_string());
        assert!(text(&s, &t).contains("frozen-screen"));
        let waking = next_event(events, |e| e["params"]["type"] == "waking");
        let failure = next_event(events, |e| e["params"]["type"] == "wake_failed");
        let attempt = &record["wake_attempt_id"];
        assert!(attempt.as_str().is_some_and(|id| !id.is_empty()));
        assert_eq!(waking["params"]["data"]["wake_attempt_id"], *attempt);
        assert_eq!(failure["params"]["data"]["wake_attempt_id"], *attempt);
        assert_eq!(failure["params"]["data"]["reason"], record["wake_error"]);
        record
    };
    let first = fail(&mut events);
    let second = fail(&mut events);
    assert_eq!(first["wake_error"], second["wake_error"]);
    assert_ne!(first["wake_attempt_id"], second["wake_attempt_id"]);
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, &t)["wake_attempt_id"], second["wake_attempt_id"]);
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
fn sleep_refusal_names_the_first_live_child_without_its_arguments() {
    use serde_json::json;
    let s = Session::new();
    let parent = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &parent, "--", "sleep", "100"]);
    let mut rpc = s.connect();
    let refusal = |rpc: &mut Conn| rpc.call(1, "terminal.sleep", json!({"terminal": parent}))["error"].clone();

    rpc.call(1, "terminal.sleep_options", json!({"terminal": parent, "hold": true}));
    assert_eq!(refusal(&mut rpc)["data"], json!({"kind": "not_eligible", "hint": "try again when it is idle"}));
    rpc.call(1, "terminal.sleep_options", json!({"terminal": parent, "hold": false}));

    let shell = "/bin/sh";
    let sentinel = "argument-must-stay-private";
    let first = run(&s, &["--parent", &parent, "--name", "worker", shell, "-c", "exec /bin/sleep 100", sentinel]);
    // Cross t9/t10 so lexicographic sorting would select the wrong child.
    for _ in 3..10 {
        s.json(&["run", "true"]);
    }
    let second = run(&s, &["--parent", &parent, "sleep", "100"]);
    wait_until("child foreground changed from sh to sleep", || get(&s, &first)["foreground"]["name"] == "sleep");

    let error = refusal(&mut rpc);
    assert_eq!(
        error["data"],
        json!({
            "kind": "not_eligible",
            "hint": "try again when it is idle",
            "reason": "live_child",
            "blocker": {"terminal": first, "name": "worker", "program": "sleep"},
            "blocker_count": 2
        }),
    );
    let (exit, cli) = s.err(&["sleep", &parent, "--json"]);
    assert_eq!(exit, 1);
    let mut expected = error["data"].clone();
    expected["message"] = error["message"].clone();
    assert_eq!(cli, json!({"error": expected}));
    for body in [error.to_string(), cli.to_string()] {
        assert!(!body.contains(sentinel), "{body}");
        assert!(!body.contains("/bin/"), "{body}");
    }

    s.json(&["kill", &first]);
    let remaining = refusal(&mut rpc);
    assert_eq!(remaining["data"]["blocker"], json!({"terminal": second, "name": null, "program": "sleep"}));
    assert_eq!(remaining["data"]["blocker_count"], 1);
}

#[test]
fn a_waking_child_blocks_sleep_with_its_argv0_if_it_has_no_foreground() {
    use serde_json::json;
    let s = Session::new();
    let parent = run(&s, &["--keep", "sleep", "100"]);
    s.json(&["keep", &parent, "--", "sleep", "100"]);
    let child = run(&s, &["--keep", "--parent", &parent, "/bin/sleep", "100"]);
    s.json(&["keep", &child, "--", "/bin/sleep", "100"]);
    s.json(&["sleep", &child]);

    // Hold the real wake between reservation and the holder's spawn acknowledgement.
    struct FrozenHolder(i32);
    impl Drop for FrozenHolder {
        fn drop(&mut self) {
            unsafe { libc::kill(self.0, libc::SIGCONT) };
        }
    }
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
    std::thread::scope(|scope| {
        assert_eq!(unsafe { libc::kill(holder, libc::SIGSTOP) }, 0);
        let frozen = FrozenHolder(holder);
        let wake = scope.spawn(|| s.json(&["wake", &child]));
        wait_until("child is waking without a foreground", || {
            let record = get(&s, &child);
            record["state"] == "waking" && record["foreground"].is_null()
        });
        let result = s.connect().call(1, "terminal.sleep", json!({"terminal": parent}));
        assert_eq!(result["error"]["data"]["blocker"], json!({"terminal": child, "name": null, "program": "sleep"}));
        assert_eq!(result["error"]["data"]["blocker_count"], 1);
        drop(frozen);
        assert_eq!(wake.join().unwrap()["state"], "live");
    });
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
