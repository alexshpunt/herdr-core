#![cfg(target_os = "linux")]

mod common;

use common::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn the_registry_is_private_even_with_a_leftover_temp_file() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    run(&s, &["sleep", "600"]);
    let registry = state.join("terminals.json");
    assert_eq!(fs::metadata(&registry).unwrap().permissions().mode() & 0o777, 0o600);
    let tmp = state.join("terminals.tmp");
    fs::write(&tmp, b"leftover").unwrap();
    fs::set_permissions(tmp, fs::Permissions::from_mode(0o644)).unwrap();
    run(&s, &["sleep", "600"]);
    assert_eq!(fs::metadata(registry).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_linked_registry_temp_file_is_replaced_without_changing_its_target() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    let tmp = state.join("terminals.tmp");
    let other = s.root.join("other");
    run(&s, &["sleep", "600"]);
    fs::write(&other, b"keep this file").unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o640)).unwrap();
    for link in [fs::hard_link::<&std::path::Path, &std::path::Path>, symlink] {
        link(other.as_path(), tmp.as_path()).unwrap();
        run(&s, &["sleep", "600"]);
        assert!(fs::read(&other).unwrap() == b"keep this file", "linked target contents changed");
        assert_eq!(fs::metadata(&other).unwrap().permissions().mode() & 0o777, 0o640);
        let registry = state.join("terminals.json");
        assert!(fs::symlink_metadata(&registry).unwrap().is_file());
        assert_eq!(fs::metadata(registry).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

fn read_json(path: &std::path::Path) -> serde_json::Value {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
        Err(e) => panic!("read {}: {e}", path.display()),
    }
}

fn kill_core(s: &Session, keep_holder: bool) {
    let before = s.json(&["server", "status"]);
    let kill = |pid: &serde_json::Value| {
        assert_eq!(unsafe { libc::kill(pid.as_i64().unwrap() as i32, libc::SIGKILL) }, 0);
    };
    kill(&before["pid"]);
    if !keep_holder {
        kill(&before["holder"]["pid"]);
    }
    wait_until("old core gone", || !s.connect_ok());
}

#[test]
fn terminal_reports_persist_without_rewriting_the_checkpoint() {
    for keep_holder in [true, false] {
        let mut s = Session::new();
        s.env.push(("HC_HOLDER_GRACE_MS".into(), "60000".into()));
        let state = s.root.join("state/herdr-core/test");
        let body = script(
            &s,
            "w start; r state=working; w progress; r state=working:progress=50; w finish; r state=done; sleep 600",
        );
        let program = executable(&s, &format!("#!/bin/sh\n{body}"));
        let t = run(&s, &[&program]);
        let id = t.strip_prefix('t').unwrap();
        let registry = state.join("terminals.json");
        let snapshot = fs::read(&registry).unwrap();
        let overlay = state.join("facts").join(format!("{id}.json"));
        let assert_checkpoint_unchanged =
            || assert!(fs::read(&registry).unwrap() == snapshot, "terminal report rewrote the full checkpoint");

        touch(&s, "start");
        wait_until("working report on disk", || {
            assert_checkpoint_unchanged();
            read_json(&overlay)["facts"]["status"]["state"] == "working"
        });
        touch(&s, "progress");
        wait_until("same-word progress on disk", || {
            assert_checkpoint_unchanged();
            read_json(&overlay)["facts"]["status"]["progress"] == 50
        });
        touch(&s, "finish");
        wait_until("completed turn on disk", || {
            assert_checkpoint_unchanged();
            let saved = read_json(&overlay);
            saved["facts"]["turn"] == 1 && saved["facts"]["news"] == 1
        });

        let pid = get(&s, &t)["pid"].clone();
        kill_core(&s, keep_holder);
        let recovered = get(&s, &t);
        assert_eq!(recovered["turn"], 1, "completed turn must not be lost or counted twice");
        if keep_holder {
            assert_eq!(recovered["pid"], pid);
            assert_eq!(recovered["status"]["state"], "done");
        } else {
            assert_eq!(recovered["state"], "finished");
            assert_eq!(recovered["reason"], "stopped_by_restart");
            assert!(recovered["status"].is_null());
        }
        let news = if keep_holder { 1 } else { 2 }; // Losing the program adds the exit to its turn news.
        wait_until("news in the startup checkpoint", || read_json(&registry)["terminals"][id]["news"] == news);
    }
}

#[test]
fn notifying_and_acknowledging_a_parent_keep_the_same_checkpoint() {
    let mut s = Session::new();
    s.env.push(("HC_QUIET_MS".into(), "100".into()));
    s.env.push(("HC_HOLDER_GRACE_MS".into(), "60000".into()));
    let parent_program = script(&s, "stty -echo; r state=idle; while read -r line; do echo \"parent-got:$line\"; done");
    let parent = run(&s, &["sh", "-c", &parent_program]);
    wait_until("parent ready", || get(&s, &parent)["status"]["state"] == "idle");
    let child_program = script(&s, "w block; r state=working; r state=blocked; sleep 600");
    let child = run(&s, &["--parent", &parent, "sh", "-c", &child_program]);
    let id = child.strip_prefix('t').unwrap();
    let state = s.root.join("state/herdr-core/test");
    let registry = state.join("terminals.json");
    let snapshot = fs::read(&registry).unwrap();
    let overlay = state.join("facts").join(format!("{id}.json"));

    touch(&s, "block");
    let note = format!("parent-got:<hc>{child} is blocked");
    wait_until("parent receives the note", || text(&s, &parent).contains(&note));
    wait_until("delivery persisted", || read_json(&overlay)["facts"]["noted"] == 1);
    let response = s.cmd().env("HC_TERMINAL_ID", &parent).args(["get", &child]).output().unwrap();
    assert!(response.status.success(), "{}", String::from_utf8_lossy(&response.stderr));
    wait_until("acknowledgement persisted", || read_json(&overlay)["facts"]["seen"] == 1);
    assert!(fs::read(&registry).unwrap() == snapshot, "parent note rewrote the full checkpoint");

    kill_core(&s, true);
    assert_eq!(get(&s, &child)["turn"], 1);
    wait_until("news and delivery survive restart", || {
        let saved = read_json(&registry);
        let record = &saved["terminals"][id];
        record["news"] == 1 && record["seen"] == 1 && record["noted"] == 1
    });
    assert_eq!(text(&s, &parent).matches(&note).count(), 1);
}

#[test]
fn clean_stop_folds_terminal_facts_for_a_previous_core() {
    let Some(old) = std::env::var_os("HC_OLD_BIN").map(std::path::PathBuf::from) else {
        eprintln!("skipped: no HC_OLD_BIN (run scripts/upgrade-test.sh <previous release>)");
        return;
    };
    let mut s = Session::new();
    let body = script(&s, "w start; r state=working; r state=done; sleep 600");
    let t = run(&s, &["sh", "-c", &body]);
    let id = t.strip_prefix('t').unwrap();
    let state = s.root.join("state/herdr-core/test");
    let registry = state.join("terminals.json");
    let overlay = state.join("facts").join(format!("{id}.json"));
    touch(&s, "start");
    wait_until("turn persisted to overlay", || read_json(&overlay)["facts"]["turn"] == 1);
    s.json(&["label", &t, "team=rollback"]);
    let labels = state.join("labels").join(format!("{id}.json"));
    assert_eq!(read_json(&labels)["labels"]["team"], "rollback");
    let before = read_json(&registry);
    assert_eq!(before["terminals"][id]["turn"], 0);
    assert!(before["terminals"][id]["labels"]["team"].is_null());

    s.json(&["server", "stop"]);
    wait_until("clean stop", || !s.connect_ok());
    let saved = read_json(&registry);
    assert_eq!(saved["terminals"][id]["turn"], 1);
    assert_eq!(saved["terminals"][id]["news"], 2); // Turn and server stop.
    assert_eq!(saved["terminals"][id]["labels"]["team"], "rollback");
    assert!(!overlay.exists());
    assert!(!labels.exists());

    s.bin = old;
    let record = get(&s, &t);
    assert_eq!(record["turn"], 1);
    assert_eq!(record["state"], "finished");
    assert_eq!(record["reason"], "server_stop");
    assert_eq!(record["labels"]["team"], "rollback");
    s.json(&["server", "stop"]);
    wait_until("previous core exited", || !s.connect_ok());
    s.bin = BIN.into();
    assert_eq!(get(&s, &t)["turn"], 1);
}

#[test]
fn failed_registry_and_stderr_writes_do_not_stop_persistence() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    fs::create_dir_all(&state).unwrap();
    symlink("/dev/full", state.join("core.log")).unwrap();
    let before = run(&s, &["sleep", "600"]);
    let tmp = state.join("terminals.tmp");
    // Both the registry snapshot and its error diagnostic fail without needing a full disk.
    fs::create_dir(&tmp).unwrap();
    let (_, error) = s.err(&["--json", "run", "--bg", "--name", "during", "sleep", "600"]);
    fs::remove_dir(&tmp).unwrap();
    assert_eq!(error["error"]["kind"], "unavailable", "{error}");
    assert!(error["error"]["message"].as_str().unwrap().contains("may already have completed"), "{error}");
    wait_until("failed registry save retried without another mutation", || {
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(state.join("terminals.json")).unwrap()).unwrap();
        saved["terminals"].as_object().unwrap().len() == 2
    });
    let terminals = [before.as_str(), "during"];
    let pids: Vec<_> = terminals.iter().map(|id| get(&s, id)["pid"].clone()).collect();
    s.json(&["server", "restart"]);
    for (id, pid) in terminals.iter().zip(pids) {
        assert_eq!(get(&s, id)["pid"], pid, "{id} survives restart");
    }
}

#[test]
fn failed_environment_and_stderr_writes_do_not_block_restart() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    fs::create_dir_all(&state).unwrap();
    symlink("/dev/full", state.join("core.log")).unwrap();
    let t = run(&s, &["sleep", "600"]);
    let pid = get(&s, &t)["pid"].clone();
    fs::create_dir(state.join("restart-env.json")).unwrap();
    let first = s.json(&["server", "status"])["pid"].clone();
    assert_ne!(s.json(&["server", "restart"])["pid"], first);
    assert_eq!(get(&s, &t)["pid"], pid);
}

#[test]
fn server_stop_replies_when_its_registry_flush_times_out() {
    let s = Session::new();
    let state = s.root.join("state/herdr-core/test");
    fs::create_dir_all(&state).unwrap();
    symlink("/dev/full", state.join("core.log")).unwrap();
    s.json(&["server", "status"]);
    while !state.join("terminals.json").exists() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let tmp = state.join("terminals.tmp");
    // Opening a fifo for writing waits for a reader: a stalled disk.
    assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
    let mut stop = s.cmd();
    stop.args(["server", "stop"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut stop = stop.spawn().unwrap();
    // Past the stop's 10 s flush timeout, before the final flush's.
    std::thread::sleep(std::time::Duration::from_secs(15));
    assert!(stop.try_wait().unwrap().is_none(), "the registry write must still be stalled");
    let reader = fs::File::open(&tmp).unwrap();
    let stop = stop.wait_with_output().unwrap();
    drop(reader);
    let _ = fs::remove_file(&tmp);
    assert!(stop.status.success(), "{}", String::from_utf8_lossy(&stop.stderr));
    let stop: serde_json::Value = serde_json::from_slice(&stop.stdout).unwrap();
    assert_eq!(stop["stopped"], true);
}
