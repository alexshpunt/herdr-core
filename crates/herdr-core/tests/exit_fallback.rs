#![cfg(target_os = "linux")]
mod common;
#[path = "exit_fallback/fenced_recovery.rs"]
mod fenced_recovery;

use common::*;
use serde_json::{Value, json};

fn start(s: &Session) -> Value {
    s.json(&["server", "start"]);
    let reply = s.connect().call(
        1,
        "terminal.run",
        json!({
            "argv": ["/bin/sh", "-c", "cd \"$1\"; tty > \"$2\"; printf %s \"$HC_SCOPE\" > \"$3\"; echo root-history; read -r code; exit \"$code\"", "fixture", s.root.join("last"), s.root.join("tty"), s.root.join("scope")],
            "env": {"ONLY_IN_ROOT": "yes"},
            "keep": true,
            "bg": true,
            "exit_fallback": {"argv": ["/bin/sh", "-i"], "env_policy": "login"},
        }),
    );
    assert!(reply["result"]["exit_fallback"].is_object(), "{reply}");
    reply["result"].clone()
}

fn fixture() -> (Session, Value) {
    let s = Session::new();
    std::fs::create_dir(s.root.join("last")).unwrap();
    let record = start(&s);
    let terminal = record["address"].as_str().unwrap();
    wait_until("root ready", || text(&s, terminal).contains("root-history"));
    let reply = s.connect().call(1, "terminal.exit_fallback", json!({"terminal": terminal}));
    assert!(reply.get("result").is_some(), "{reply}");
    (s, record)
}

fn replaces_root(code: Option<i32>, signal: Option<i32>, while_disconnected: bool) {
    let (s, before) = fixture();
    let terminal = before["address"].as_str().unwrap();
    let pid = before["pid"].as_i64().unwrap() as i32;
    let tty = std::fs::read_to_string(s.root.join("tty")).unwrap();
    let viewer = (!while_disconnected).then(|| {
        let mut v = framed::Viewer::attach(&s, terminal, 100, 25, json!({}));
        v.shows("root-history");
        v
    });
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    if while_disconnected {
        let core = s.json(&["server", "status"])["pid"].as_i64().unwrap() as i32;
        assert_eq!(unsafe { libc::kill(core, libc::SIGKILL) }, 0);
        wait_until("core gone", || !s.connect_ok());
    }
    if let Some(signal) = signal {
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    } else {
        s.json(&["send", terminal, &code.unwrap().to_string()]);
    }
    if while_disconnected {
        wait_until("holder restarts the core", || s.connect_ok());
    } else {
        let event = next_event(&mut events, |e| {
            matches!(e["params"]["type"].as_str(), Some("exit_fallback_started" | "finished" | "lost"))
        });
        assert_eq!(event["params"]["type"], "exit_fallback_started", "{event}");
        assert_eq!(event["params"]["data"]["record"]["address"], terminal);
        assert_eq!(event["params"]["data"]["exit"], json!({"code": code, "signal": signal}));
    }
    wait_until("fallback shell adopted", || get(&s, terminal)["exit_fallback_started"].is_object());
    let after = get(&s, terminal);
    assert_ne!(after["pid"], pid);
    assert_eq!(after["state"], "live");
    assert_eq!(after["address"], before["address"]);
    assert!(after["exit_fallback"].is_null());
    assert_eq!(after["exit_fallback_started"], json!({"previous_pid": pid, "exit": {"code": code, "signal": signal}}));
    let mut viewer = match viewer {
        Some(viewer) => viewer,
        None => framed::Viewer::attach(&s, terminal, 100, 25, json!({})),
    };
    assert!(viewer.closed.is_none());
    viewer.shows("root-history");
    s.json(&[
        "send",
        terminal,
        "printf 'shell-cwd:%s\\nshell-tty:%s\\nshell-env:%s\\n' \"$PWD\" \"$(tty)\" \"${ONLY_IN_ROOT-unset}\"",
    ]);
    viewer.shows(&format!("shell-cwd:{}", s.root.join("last").display()));
    viewer.shows(&format!("shell-tty:{}", tty.trim()));
    viewer.shows("shell-env:unset");
    s.json(&["send", terminal, "exit"]);
    wait_until("fallback is one-shot", || get(&s, terminal)["state"] == "finished");
}

#[test]
fn sigkill_replaces_root() {
    replaces_root(None, Some(libc::SIGKILL), false);
}

#[test]
fn sigsegv_replaces_root() {
    replaces_root(None, Some(libc::SIGSEGV), false);
}

#[test]
fn oom_like_sigkill_replaces_root_even_without_core() {
    replaces_root(None, Some(libc::SIGKILL), true);
}

#[test]
fn nonzero_exit_replaces_root() {
    replaces_root(Some(42), None, false);
}

#[test]
fn zero_exit_replaces_root() {
    replaces_root(Some(0), None, false);
}

#[test]
fn explicit_kill_does_not_start_the_fallback() {
    let (s, before) = fixture();
    let after = s.json(&["kill", before["address"].as_str().unwrap()]);
    assert_eq!(after["reason"], "killed");
    assert!(after["exit_fallback_started"].is_null());
    let terminal = before["address"].as_str().unwrap();
    s.json(&["rm", terminal]);
    assert_eq!(s.err(&["get", terminal]).1["error"]["kind"], "not_found");
}

#[test]
fn restart_and_holder_loss_preserve_the_record_without_consuming_it() {
    let (s, before) = fixture();
    let terminal = before["address"].as_str().unwrap();
    s.json(&["server", "restart"]);
    assert_eq!(get(&s, terminal)["exit_fallback"], before["exit_fallback"]);
    assert_eq!(get(&s, terminal)["pid"], before["pid"]);
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
    assert_eq!(unsafe { libc::kill(holder, libc::SIGKILL) }, 0);
    wait_until("normal holder-loss relaunch", || {
        let after = get(&s, terminal);
        after["pid"].is_number() && after["pid"] != before["pid"]
    });
    let after = get(&s, terminal);
    assert_eq!(after["exit_fallback"], before["exit_fallback"]);
    assert!(after["exit_fallback_started"].is_null());
}

#[test]
fn can_arm_replace_refresh_and_clear_a_running_terminal() {
    let s = Session::new();
    let terminal = run(&s, &["--keep", "cat"]);
    let mut conn = s.connect();
    let fallback = |argv: &[&str]| json!({"argv": argv, "env_policy": "login"});
    let first = fallback(&["/bin/sh", "-i"]);
    let second = fallback(&["/bin/bash", "--noprofile", "-i"]);
    for (n, record) in [(1, &first), (2, &second)] {
        let reply = conn.call(n, "terminal.exit_fallback", json!({"terminal": terminal, "exit_fallback": record}));
        assert_eq!(&reply["result"]["exit_fallback"], record, "{reply}");
    }
    let sampled = conn.call(3, "terminal.exit_fallback", json!({"terminal": terminal}));
    assert_eq!(sampled["result"]["exit_fallback"], second);
    let cleared = conn.call(4, "terminal.exit_fallback", json!({"terminal": terminal, "exit_fallback": null}));
    assert!(cleared["result"].is_object(), "{cleared}");
    assert!(cleared["result"]["exit_fallback"].is_null());
    s.json(&["keys", &terminal, "ctrl+d"]);
    wait_until("ordinary exit after disarming", || get(&s, &terminal)["state"] == "finished");
    assert!(get(&s, &terminal)["exit_fallback_started"].is_null());
}

#[test]
fn sleep_wake_and_terminal_restart_use_the_recovery_command() {
    let (s, before) = fixture();
    let terminal = before["address"].as_str().unwrap();
    s.json(&["keep", terminal, "--", "/bin/sh", "-c", "echo wake-recovery; exec cat"]);
    let sleeping = s.json(&["sleep", terminal]);
    assert_eq!(sleeping["state"], "asleep");
    assert_eq!(sleeping["exit_fallback"], before["exit_fallback"]);
    let woke = s.json(&["wake", terminal]);
    assert_eq!(woke["state"], "live");
    assert_ne!(woke["pid"], before["pid"]);
    wait_until("wake recovery output", || text(&s, terminal).contains("wake-recovery"));
    let restarted = s.json(&["restart", terminal]);
    assert_ne!(restarted["pid"], woke["pid"]);
    assert_eq!(restarted["exit_fallback"], before["exit_fallback"]);
    assert!(restarted["exit_fallback_started"].is_null());
}

#[test]
fn commit_preserves_in_place_exec_and_routes_handoff_death_to_recovery() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let scope_file = s.root.join("scope");
    let before = s.connect().call(
        1,
        "terminal.run",
        json!({
            "argv": ["/bin/sh", "-c", "printf %s \"$HC_SCOPE\" > \"$1\"; exec cat", "fixture", scope_file],
            "keep": true, "exit_fallback": {"argv": ["/bin/sh", "-i"], "env_policy": "login"},
        }),
    )["result"]
        .clone();
    let terminal = before["address"].as_str().unwrap();
    wait_until("scope from the in-place exec", || scope_file.metadata().is_ok_and(|m| m.len() > 0));
    let scope = std::fs::read_to_string(scope_file).unwrap();
    assert_eq!(get(&s, terminal)["pid"], before["pid"]);
    assert_eq!(get(&s, terminal)["exit_fallback"], before["exit_fallback"]);
    let nonce = "e".repeat(32);
    let mut rpc = s.connect();
    for (n, operation) in [(1, "prepare"), (2, "commit")] {
        let reply = rpc.call(
            n,
            "terminal.input_fence",
            json!({
                "terminal": terminal, "scope": scope, "pid": before["pid"], "nonce": nonce,
                "operation": operation, "recover": ["/bin/sh", "-c", "echo fenced-recovery; exec cat"],
            }),
        );
        assert_eq!(reply["result"], json!({}), "{reply}");
    }
    let ready = report_ready(&s, terminal, &before["pid"], &scope);
    assert_eq!(ready["result"]["pid"], before["pid"], "{ready}");
    let refused = rpc.call(3, "terminal.send", json!({"terminal": terminal, "text": "still fenced"}));
    assert_eq!(refused["error"]["data"]["kind"], "unavailable", "{refused}");
    let pid = before["pid"].as_i64().unwrap() as i32;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    wait_until("recovery, not the fallback shell", || text(&s, terminal).contains("fenced-recovery"));
    let after = get(&s, terminal);
    assert_eq!(after["exit_fallback"], before["exit_fallback"]);
    assert!(after["exit_fallback_started"].is_null());
}

#[test]
fn raw_alternate_screen_does_not_leave_the_replacement_looking_like_the_old_root() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let root = r"printf 'main-history\n'; stty raw -echo; printf '\033[?1049h\033[?2004h\033]0;old-root\007\033]7501;state=working\007alt-app'; exec sleep 100";
    let started = s.connect().call(
        1,
        "terminal.run",
        json!({
            "argv": ["/bin/sh", "-c", root], "keep": true, "size": {"cols": 90, "rows": 24},
            "exit_fallback": {"argv": ["/bin/sh", "-i"], "env_policy": "login"},
        }),
    )["result"]
        .clone();
    let terminal = started["address"].as_str().unwrap();
    let pid = started["pid"].as_i64().unwrap() as i32;
    let mut viewer = framed::Viewer::attach(&s, terminal, 90, 24, json!({}));
    viewer.shows("alt-app");
    assert!(viewer.screen.alt_screen());
    assert_eq!(get(&s, terminal)["status"]["state"], "working");
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    viewer.until("fallback leaves alternate screen", |v| !v.screen.alt_screen());
    assert!(viewer.closed.is_none());
    assert!(!viewer.screen.dec_mode(2004));
    viewer.shows("main-history");
    // Use real viewer input; running stty would itself count as shell interaction.
    viewer.typed(b"echo shell-$((37+5))\r");
    viewer.shows("shell-42");
    s.json(&["server", "restart"]);
    let after = get(&s, terminal);
    assert!(after["exit_fallback_started"].is_object());
    assert!(after["status"].is_null());
    assert_eq!(after["reported"], false);
    assert_ne!(after["title"], "old-root");
}

fn report_ready(s: &Session, terminal: &str, pid: &Value, scope: &str) -> Value {
    s.connect().call(1, "terminal.recovery_ready", json!({"terminal": terminal, "pid": pid, "scope": scope}))
}

fn recovery_fixture() -> (Session, String, Value, String, String) {
    let (s, original) = fixture();
    let terminal = original["address"].as_str().unwrap().to_owned();
    let scope_file = s.root.join("recovery-scope");
    let tty_file = s.root.join("recovery-tty");
    let command = json!([
        "/bin/sh",
        "-c",
        "cd \"$1\"; tty > \"$2\"; printf %s \"$HC_SCOPE\" > \"$3\"; echo recovery-root; read -r code; exit \"$code\"",
        "fixture",
        s.root.join("last"),
        tty_file,
        scope_file,
    ]);
    let reply = s.connect().call(1, "terminal.keep", json!({"terminal": terminal, "recover": {"command": command}}));
    assert!(reply["result"]["recovery"].is_object(), "{reply}");
    kill_holder(&s);
    wait_until("recovered root ready to receive input", || {
        let rec = get(&s, &terminal);
        rec["pid"].is_number() && rec["pid"] != original["pid"] && text(&s, &terminal).contains("recovery-root")
    });
    let current = get(&s, &terminal);
    assert_eq!(current["recovery"]["state"], "running");
    assert!(current["recovery"]["stable_since_ms"].is_null(), "{current}");
    let scope = std::fs::read_to_string(scope_file).unwrap();
    let tty = std::fs::read_to_string(tty_file).unwrap().trim().to_owned();
    (s, terminal, current, scope, tty)
}

fn kill_holder(s: &Session) {
    let holder = s.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
    assert_eq!(unsafe { libc::kill(holder, libc::SIGKILL) }, 0);
}

fn ready_replacement(signal: Option<i32>, restart: bool) {
    let (s, terminal, current, scope, tty) = recovery_fixture();
    let mut viewer = framed::Viewer::attach(&s, &terminal, 100, 25, json!({}));
    viewer.shows("recovery-root");
    let wrong = report_ready(&s, &terminal, &current["pid"], "wrong-scope");
    assert_eq!(wrong["error"]["data"]["kind"], "invalid_params", "{wrong}");
    let wrong_pid = json!(current["pid"].as_u64().unwrap() + 1);
    let wrong = report_ready(&s, &terminal, &wrong_pid, &scope);
    assert_eq!(wrong["error"]["data"]["kind"], "invalid_params", "{wrong}");

    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    let ack = report_ready(&s, &terminal, &current["pid"], &scope);
    let stable_since = &ack["result"]["recovery"]["stable_since_ms"];
    assert!(stable_since.is_number(), "{ack}");
    let stable = next_event(&mut events, |e| e["params"]["type"] == "recovery.stable");
    assert_eq!(&stable["params"]["data"]["stable_since_ms"], stable_since);
    assert_eq!(
        report_ready(&s, &terminal, &current["pid"], &scope)["result"]["recovery"]["stable_since_ms"],
        *stable_since
    );

    if restart {
        s.json(&["server", "restart"]);
        assert_eq!(get(&s, &terminal)["recovery"]["stable_since_ms"], *stable_since);
        assert_eq!(get(&s, &terminal)["pid"], current["pid"]);
    }
    let pid = current["pid"].as_i64().unwrap() as i32;
    let code = if let Some(signal) = signal {
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        None
    } else {
        viewer.typed(b"0\r");
        Some(0)
    };
    wait_until("fallback shell adopted", || get(&s, &terminal)["exit_fallback_started"].is_object());
    let after = get(&s, &terminal);
    assert_ne!(after["pid"], pid);
    assert_eq!(after["state"], "live");
    assert_eq!(after["address"], current["address"]);
    assert_eq!(after["cwd"], json!(s.root.join("last")));
    assert!(after["recovery"].is_null());
    assert_eq!(after["exit_fallback_started"], json!({"previous_pid": pid, "exit": {"code": code, "signal": signal}}));

    let mut viewer = if restart { framed::Viewer::attach(&s, &terminal, 100, 25, json!({})) } else { viewer };
    viewer.shows("recovery-root");
    viewer.typed(b"printf 'shell-cwd:%s\\nshell-tty:%s\\n' \"$PWD\" \"$(tty)\"\r");
    viewer.shows(&format!("shell-cwd:{}", s.root.join("last").display()));
    viewer.shows(&format!("shell-tty:{tty}"));
}

#[test]
fn ready_recovery_can_exit_zero_to_the_original_pty() {
    ready_replacement(None, false);
}

#[test]
fn ready_recovery_survives_core_restart_and_sigkill_to_the_original_pty() {
    ready_replacement(Some(libc::SIGKILL), true);
}

#[test]
fn recovery_that_exits_zero_before_ready_retries() {
    let (s, terminal, current, _, _) = recovery_fixture();
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    s.json(&["send", &terminal, "0"]);
    let failed = next_event(&mut events, |e| {
        matches!(e["params"]["type"].as_str(), Some("recovery.failed" | "exit_fallback_started"))
    });
    assert_eq!(failed["params"]["type"], "recovery.failed", "{failed}");
    assert_eq!(failed["params"]["data"]["error"]["exit_code"], 0);
    wait_until("a fresh attempt runs", || {
        let rec = get(&s, &terminal);
        rec["pid"].is_number() && rec["pid"] != current["pid"] && rec["recovery"]["state"] == "running"
    });
    assert!(get(&s, &terminal)["exit_fallback_started"].is_null());
}

#[test]
fn ready_is_discoverable_and_is_a_no_op_for_an_ordinary_root() {
    let (s, before) = fixture();
    let terminal = before["address"].as_str().unwrap();
    let hello = s.connect().call(1, "hello", json!({}));
    assert!(hello["result"]["features"].as_array().unwrap().iter().any(|f| f == "exit_fallback_ready"));
    let scope = std::fs::read_to_string(s.root.join("scope")).unwrap();
    let reply = report_ready(&s, terminal, &before["pid"], &scope);
    assert_eq!(reply["result"]["pid"], before["pid"], "{reply}");
    assert!(reply["result"]["recovery"].is_null(), "{reply}");
    let reply = s.connect().call(1, "terminal.exit_fallback", json!({"terminal": terminal, "exit_fallback": null}));
    assert!(reply["result"].is_object(), "{reply}");
    let reply = report_ready(&s, terminal, &before["pid"], &scope);
    assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
}

#[test]
fn the_fallback_fact_survives_shell_relaunch_and_foreground_child_policy_updates() {
    let (s, before) = fixture();
    let terminal = before["address"].as_str().unwrap();
    s.json(&["send", terminal, "0"]);
    wait_until("fallback shell", || get(&s, terminal)["exit_fallback_started"].is_object());
    let shell = get(&s, terminal);
    let fact = &shell["exit_fallback_started"];
    assert_eq!(fact["previous_pid"], before["pid"]);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    kill_holder(&s);
    let relaunch = next_event(&mut events, |e| e["params"]["type"] == "restarted");
    let relaunched = &relaunch["params"]["data"];
    assert_ne!(relaunched["pid"], shell["pid"]);
    assert_eq!(relaunched["exit_fallback_started"], *fact);
    assert_eq!(get(&s, terminal)["exit_fallback_started"], *fact);

    // Run hc as a foreground child of the shell, without replacing the root.
    let bin = s.bin.to_str().unwrap().replace('\'', "'\\''");
    let command = ["/bin/sh", "-c", "exec cat"];
    s.json(&["send", terminal, &format!("'{bin}' keep {terminal} -- /bin/sh -c 'exec cat'")]);
    let armed = next_event(&mut events, |e| e["params"]["type"] == "keep");
    assert_eq!(armed["params"]["data"]["recover"], json!(command));
    let after = get(&s, terminal);
    assert_eq!(after["pid"], relaunched["pid"]);
    assert_eq!(after["exit_fallback_started"], *fact);
    assert!(armed["params"]["data"].get("exit_fallback_started").is_none());

    s.json(&["send", terminal, &format!("'{bin}' keep {terminal} --no-recover")]);
    let forgotten = next_event(&mut events, |e| e["params"]["type"] == "keep");
    assert!(forgotten["params"]["data"]["recover"].is_null());
    let after = get(&s, terminal);
    assert_eq!(after["pid"], relaunched["pid"]);
    assert!(after["recovery"].is_null());
    assert_eq!(after["exit_fallback_started"], *fact);

    let armed = s.json(&[&["keep", terminal, "--"], command.as_slice()].concat());
    assert_eq!(armed["exit_fallback_started"], *fact);
    let restarted = s.json(&["restart", terminal]);
    assert!(restarted["pid"].is_number());
    assert_ne!(restarted["pid"], relaunched["pid"]);
    assert!(restarted["exit_fallback_started"].is_null());
    assert_eq!(restarted["recovery"]["command"], json!(command));
}

#[test]
fn the_fallback_fact_survives_core_restart_until_a_recovery_program_launches() {
    let (s, before) = fixture();
    let terminal = before["address"].as_str().unwrap();
    s.json(&["send", terminal, "0"]);
    wait_until("fallback shell", || get(&s, terminal)["exit_fallback_started"].is_object());
    let shell = get(&s, terminal);
    let command = ["/bin/sh", "-c", "exec cat"];
    s.json(&[&["keep", terminal, "--"], command.as_slice()].concat());
    s.json(&["server", "restart"]);
    let after = get(&s, terminal);
    assert_eq!(after["pid"], shell["pid"]);
    assert_eq!(after["exit_fallback_started"], shell["exit_fallback_started"]);
    assert_eq!(after["recovery"]["command"], json!(command));

    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    kill_holder(&s);
    let relaunch = next_event(&mut events, |e| e["params"]["type"] == "restarted");
    let recovered = &relaunch["params"]["data"];
    assert!(recovered["pid"].is_number());
    assert_ne!(recovered["pid"], shell["pid"]);
    assert_eq!(recovered["argv"], json!(command));
    assert!(recovered.get("exit_fallback_started").is_none());
    assert!(get(&s, terminal)["exit_fallback_started"].is_null());
}
