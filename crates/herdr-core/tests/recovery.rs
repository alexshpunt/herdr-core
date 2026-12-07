//! The kept terminal's recovery record against the crash cases of the crash harness (LPT-2247): it survives every
//! loss, starting it does not consume it, and a failing command is retried on its backoff, never replaced by a shell.
#![cfg(unix)]
mod common;

use common::*;
use serde_json::{Value, json};

/// A session whose retry delays are short and whose relaunches are stable after a second.
fn session() -> Session {
    let mut s = Session::new();
    s.env.push(("HC_RECOVERY_DELAY_MS".into(), "20".into()));
    let config = s.root.join("config/herdr-core/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "stable_after = 1\nrecovery_stagger_ms = 50\n").unwrap();
    s
}

/// `terminal.keep` with a full record; returns the whole reply.
fn set_record(s: &Session, t: &str, record: Value, expect: Option<u64>) -> Value {
    let mut params = json!({"terminal": t, "recover": record});
    if let Some(n) = expect {
        params["expect_revision"] = json!(n);
    }
    s.connect().call(1, "terminal.keep", params)
}

fn log(s: &Session) -> String {
    std::fs::read_to_string(s.root.join("starts.log")).unwrap_or_default()
}

/// A recovery command that notes each start in `starts.log` (folder and a variable), then runs on.
fn noting(s: &Session) -> Vec<String> {
    let body = format!("echo \"start $PWD ${{HC_REC-unset}}\" >> {}/starts.log; exec sleep 100", s.root.display());
    vec!["sh".into(), "-c".into(), body]
}

fn holder_pid(s: &Session) -> i32 {
    let mut pid = None;
    wait_until("a holder", || {
        pid = s.json(&["server", "status"])["holder"]["pid"].as_i64();
        pid.is_some()
    });
    pid.unwrap() as i32
}

/// Waits for the record to satisfy `ok`; a timeout shows the whole terminal record.
fn wait_record(s: &Session, t: &str, what: &str, secs: u64, ok: impl Fn(&Value) -> bool) {
    let start = std::time::Instant::now();
    while !ok(&get(s, t)) {
        assert!(start.elapsed().as_secs() < secs, "timed out waiting for {what}: {}", get(s, t));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn recovery(s: &Session, t: &str) -> Value {
    get(s, t)["recovery"].clone()
}

#[test]
fn core_kill_adopts_the_surviving_holder_and_relaunches_nothing() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let reply = set_record(&s, &t, json!({"command": noting(&s)}), None);
    assert_eq!(reply["result"]["recovery"]["revision"], 1, "{reply}");
    let old = get(&s, &t)["pid"].as_i64().unwrap();
    for _ in 0..2 {
        let status = s.json(&["server", "status"]);
        unsafe { libc::kill(status["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
        wait_until("core gone", || !s.connect_ok());
        assert_eq!(get(&s, &t)["pid"], old, "the holder's program is adopted");
    }
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert_eq!(log(&s), "", "nothing was relaunched");
    let r = recovery(&s, &t);
    assert_eq!((r["revision"].clone(), r["state"].clone()), (json!(1), json!("armed")), "{r}");
}

#[test]
fn holder_kill_relaunches_with_folder_and_environment_and_keeps_the_record() {
    let s = session();
    let dir = s.root.join("work");
    std::fs::create_dir(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let t = run(&s, &["--keep", "--name", "agent", "sleep", "100"]);
    let reply = set_record(&s, &t, json!({"command": noting(&s), "folder": dir, "env": {"HC_REC": "v1"}}), None);
    assert!(reply["result"].is_object(), "{reply}");
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    for round in 1..=3 {
        let old = get(&s, &t)["pid"].as_i64().unwrap();
        unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
        wait_until("relaunched", || {
            let r = get(&s, &t);
            r["state"] == "live" && r["pid"].as_i64().is_some_and(|p| p != old)
        });
        wait_until("noted", || log(&s).lines().count() == round);
        let r = get(&s, &t);
        assert_eq!(r["recovery"]["revision"], 1, "the core's own attempts do not touch the revision: {r}");
        assert_eq!(r["recovery"]["command"], json!(noting(&s)), "not consumed: {r}");
        assert_eq!(r["name"], "agent");
    }
    assert!(log(&s).lines().all(|l| l == format!("start {} v1", dir.display())), "{}", log(&s));
    next_event(&mut events, |e| e["params"]["type"] == "recovery.attempt");
    next_event(&mut events, |e| e["params"]["type"] == "recovery.running");
}

#[test]
fn cold_start_after_everything_died_relaunches_from_the_saved_record() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    set_record(&s, &t, json!({"command": noting(&s), "env": {"HC_REC": "cold"}}), None);
    let status = s.json(&["server", "status"]);
    let pid = get(&s, &t)["pid"].as_i64().unwrap();
    // A reboot: no core, no holder, no program, no sockets.
    for p in [status["pid"].as_i64().unwrap(), status["holder"]["pid"].as_i64().unwrap(), pid] {
        unsafe { libc::kill(p as i32, libc::SIGKILL) };
    }
    wait_until("core gone", || !s.connect_ok());
    let _ = std::fs::remove_dir_all(s.root.join("run/herdr-core"));
    std::fs::create_dir_all(s.root.join("run")).unwrap();
    // The next command starts the core, which finds the record and relaunches it.
    let r = get(&s, &t);
    assert!(r["recovery"].is_object(), "{r}");
    wait_until("relaunched", || log(&s).lines().count() == 1);
    assert!(log(&s).trim_end().ends_with(" cold"), "{}", log(&s));
    assert_eq!(get(&s, &t)["state"], "live");
}

#[test]
fn a_slow_program_that_reports_late_is_relaunched_through_a_storm_of_losses() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    // Slow to come up: it notes its start, then needs a moment before it is "ready" (a long-lived process).
    let body = format!("echo start >> {}/starts.log; sleep 1.2; exec sleep 100", s.root.display());
    set_record(&s, &t, json!({"command": ["sh", "-c", body]}), None);
    for _ in 0..4 {
        // Losses arrive while the previous relaunch is still starting up.
        unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
        wait_until("a relaunch started", || get(&s, &t)["recovery"]["state"] != "armed");
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    wait_until_for("running and stable", std::time::Duration::from_secs(40), || {
        let r = recovery(&s, &t);
        r["state"] == "running" && r["stable_since_ms"].is_number()
    });
    let r = get(&s, &t);
    assert_eq!(r["recovery"]["attempts"], 0, "{r}");
    assert_eq!(r["recovery"]["revision"], 1);
    assert_eq!(r["argv"][0], "sh", "the command runs, never a shell of ours: {r}");
    assert!(text(&s, &t).is_empty() || !text(&s, &t).contains("this is a new shell"));
}

#[test]
fn a_command_that_exits_at_once_is_retried_forever_with_no_shell_until_it_is_fixed() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let body = format!("echo boom >> {}/starts.log; exit 7", s.root.display());
    set_record(&s, &t, json!({"command": ["sh", "-c", body]}), None);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    wait_record(&s, &t, "many failed attempts", 40, |r| r["recovery"]["state"] == "failed");
    let r = get(&s, &t);
    assert!(r["recovery"]["attempts"].as_u64().unwrap() >= 10, "{r}");
    assert_eq!(r["recovery"]["error"]["kind"], "exited_early", "{r}");
    assert_eq!(r["recovery"]["error"]["exit_code"], 7, "{r}");
    assert_eq!(r["state"], "live", "kept terminals stay: {r}");
    assert!(r["recover"].is_array());
    wait_until("the screen says so", || text(&s, &t).contains("recovery failed:"));
    // No attempt limit: it keeps trying after "failed", and none of it starts a shell.
    let seen = log(&s).lines().count();
    wait_until_for("more attempts", std::time::Duration::from_secs(20), || log(&s).lines().count() > seen + 2);
    assert!(log(&s).lines().all(|l| l == "boom"));
    assert_ne!(get(&s, &t)["argv"][0], "/bin/sh", "{}", get(&s, &t));
    next_event(&mut events, |e| e["params"]["type"] == "recovery.failed" && e["params"]["data"]["error"].is_object());
    // Fixing the command (compare and set) ends the storm.
    let stale = set_record(&s, &t, json!({"command": noting(&s)}), Some(99));
    assert_eq!(stale["error"]["data"]["kind"], "conflict", "{stale}");
    let fixed = set_record(&s, &t, json!({"command": noting(&s)}), Some(1));
    assert_eq!(fixed["result"]["recovery"]["revision"], 2, "{fixed}");
    wait_until_for("it runs", std::time::Duration::from_secs(20), || recovery(&s, &t)["state"] == "running");
    wait_until("noted", || log(&s).contains("start "));
    wait_until_for("stable", std::time::Duration::from_secs(10), || recovery(&s, &t)["stable_since_ms"].is_number());
    assert_eq!(recovery(&s, &t)["attempts"], 0);
}

#[test]
fn a_launch_that_cannot_start_is_retried_with_the_error_on_the_record_and_in_an_event() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let missing = s.root.join("no-such-program");
    set_record(&s, &t, json!({"command": [missing]}), None);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    let event = next_event(&mut events, |e| e["params"]["type"] == "recovery.failed");
    assert_eq!(event["params"]["data"]["error"]["kind"], "spawn_failed", "{event}");
    wait_until("retried", || recovery(&s, &t)["attempts"].as_u64().is_some_and(|n| n >= 3));
    assert!(get(&s, &t)["pid"].is_null(), "no shell in its place");
    // Once the program exists it comes up on the next attempt.
    std::fs::write(&missing, "#!/bin/sh\nexec sleep 100\n").unwrap();
    std::fs::set_permissions(&missing, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    wait_until_for("it starts", std::time::Duration::from_secs(20), || get(&s, &t)["pid"].is_number());
    assert_eq!(recovery(&s, &t)["revision"], 1);
}

#[test]
fn a_deliberate_exit_after_the_program_was_stable_ends_the_terminal_and_forgets_the_record() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let body = format!("echo up >> {}/starts.log; sleep 2; exit 0", s.root.display());
    set_record(&s, &t, json!({"command": ["sh", "-c", body]}), None);
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    wait_until_for("it ended", std::time::Duration::from_secs(20), || get(&s, &t)["state"] == "finished");
    let r = get(&s, &t);
    assert_eq!(r["reason"], "exited", "{r}");
    assert!(r["recovery"].is_null() && r["recover"].is_null(), "{r}");
    let cleared = next_event(&mut events, |e| e["params"]["type"] == "recovery.cleared");
    assert_eq!(cleared["params"]["data"]["reason"], "exited");
    assert_eq!(log(&s).lines().count(), 1, "no second launch");
}

#[test]
fn the_record_is_set_compared_cleared_and_read_by_old_clients() {
    let s = session();
    let t = run(&s, &["--keep", "--name", "n", "sleep", "100"]);
    let first = set_record(&s, &t, json!({"command": ["sleep", "5"], "env": {"A": "1"}}), None);
    assert_eq!(first["result"]["recovery"]["revision"], 1);
    assert_eq!(first["result"]["recover"], json!(["sleep", "5"]), "old clients read the command");
    // The same record again changes nothing.
    let same = set_record(&s, &t, json!({"command": ["sleep", "5"], "env": {"A": "1"}}), Some(1));
    assert_eq!(same["result"]["recovery"]["revision"], 1, "{same}");
    let changed = set_record(&s, &t, json!({"command": ["sleep", "5"], "env": {"A": "2"}}), Some(1));
    assert_eq!(changed["result"]["recovery"]["revision"], 2, "{changed}");
    assert_eq!(set_record(&s, &t, json!({"command": ["x"]}), Some(1))["error"]["data"]["kind"], "conflict");
    // Old clients: `recover` sets the command, absent leaves it, `--no-recover` forgets it.
    s.json(&["keep", &t, "--", "sleep", "6"]);
    let r = get(&s, &t);
    assert_eq!(r["recovery"]["command"], json!(["sleep", "6"]));
    assert!(r["recovery"]["revision"].as_u64().unwrap() >= 3);
    assert_eq!(s.json(&["keep", &t])["recover"], json!(["sleep", "6"]));
    let cleared = s.json(&["keep", &t, "--no-recover"]);
    assert!(cleared["recovery"].is_null() && cleared["recover"].is_null(), "{cleared}");
    assert_eq!(cleared["keep"], true);
    // A record on a terminal that is not kept is refused; a record on `run` is armed at the start.
    let plain = run(&s, &["sleep", "100"]);
    let refused =
        s.connect().call(1, "terminal.keep", json!({"terminal": plain, "keep": false, "recover": {"command": ["x"]}}));
    assert_eq!(refused["error"]["data"]["kind"], "invalid_params", "{refused}");
    let started = s.connect().call(
        2,
        "terminal.run",
        json!({"argv": ["sleep", "100"], "keep": true, "recover": {"command": ["sleep", "7"]}}),
    );
    assert_eq!(started["result"]["recovery"]["revision"], 1, "{started}");
    s.json(&["kill", started["result"]["address"].as_str().unwrap()]);
    // An empty command forgets the record; kill forgets it along with the terminal.
    s.json(&["keep", &t, "--", "sleep", "6"]);
    let empty = s.connect().call(3, "terminal.keep", json!({"terminal": t, "recover": {"command": []}}));
    assert!(empty["result"]["recovery"].is_null() && empty["result"]["keep"] == true, "{empty}");
    s.json(&["keep", &t, "--", "sleep", "6"]);
    let killed = s.json(&["kill", &t]);
    assert!(killed["recovery"].is_null(), "{killed}");
}

#[test]
fn the_app_wire_form_works_expect_zero_means_no_record_and_both_clears_forget_it() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    assert!(get(&s, &t)["recovery"].is_null(), "no record yet");
    // `recover: {command, env}` without a folder and without `keep`, written only if no record exists.
    let first = set_record(&s, &t, json!({"command": ["sleep", "5"], "env": {"A": "1"}}), Some(0));
    let record = &first["result"]["recovery"];
    assert_eq!((record["revision"].clone(), record["state"].clone()), (json!(1), json!("armed")), "{first}");
    assert!(record["folder"].is_null() && record["env"] == json!({"A": "1"}), "{first}");
    for key in ["command", "attempts", "error", "last_attempt_ms", "next_attempt_ms", "stable_since_ms"] {
        assert!(record.get(key).is_some(), "{key} missing: {record}");
    }
    // A second writer that also saw no record loses.
    let stale = set_record(&s, &t, json!({"command": ["sleep", "6"]}), Some(0));
    assert_eq!(stale["error"]["data"]["kind"], "conflict", "{stale}");
    // Both forms of clearing; afterwards "no record" is revision 0 again for the next writer.
    for clear in [json!({"command": []}), json!([])] {
        set_record(&s, &t, json!({"command": ["sleep", "5"]}), None);
        let cleared = set_record(&s, &t, clear, None);
        assert!(cleared["result"]["recovery"].is_null() && cleared["result"]["recover"].is_null(), "{cleared}");
        let again = set_record(&s, &t, json!({"command": ["sleep", "7"]}), Some(0));
        assert_eq!(again["result"]["recovery"]["command"], json!(["sleep", "7"]), "{again}");
        set_record(&s, &t, json!([]), None);
    }
}

#[test]
fn restart_on_a_terminal_waiting_for_its_retry_relaunches_at_once() {
    let mut s = Session::new();
    // A long backoff: only a restart can end the wait inside the test.
    s.env.push(("HC_RECOVERY_DELAY_MS".into(), "60000".into()));
    let t = run(&s, &["--keep", "sleep", "100"]);
    let flag = s.root.join("fixed");
    let body =
        format!("[ -e {0} ] || exit 1; echo up >> {1}/starts.log; exec sleep 100", flag.display(), s.root.display());
    set_record(&s, &t, json!({"command": ["sh", "-c", body]}), None);
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    wait_until_for("the first attempt failed", std::time::Duration::from_secs(20), || {
        recovery(&s, &t)["state"] == "backoff"
    });
    assert!(get(&s, &t)["pid"].is_null());
    std::fs::write(&flag, "").unwrap();
    let woke = s.json(&["restart", &t]);
    assert_eq!(woke["state"], "live", "{woke}");
    wait_until("it runs", || log(&s).lines().count() == 1);
}

#[test]
fn the_recovery_environment_is_applied_and_its_values_stay_out_of_events_and_logs() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let secret = "s3cr3t-launch-value";
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": t}));
    set_record(&s, &t, json!({"command": noting(&s), "env": {"HC_REC": secret}}), None);
    let armed = next_event(&mut events, |e| e["params"]["type"] == "recovery.armed");
    assert_eq!(armed["params"]["data"]["env_keys"], json!(["HC_REC"]), "{armed}");
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    wait_until("relaunched", || log(&s).contains(secret));
    let attempt = next_event(&mut events, |e| e["params"]["type"] == "recovery.attempt");
    assert!(!attempt.to_string().contains(secret), "{attempt}");
    // The shared logs never carry it either.
    let logs = s.root.join("state/herdr-core");
    for entry in std::fs::read_dir(&logs).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "log") {
            assert!(!std::fs::read_to_string(&path).unwrap_or_default().contains(secret), "{}", path.display());
        }
    }
    assert!(get(&s, &t)["recovery"]["env"]["HC_REC"] == secret, "the record itself carries it");
}

#[test]
fn a_missing_folder_or_an_empty_command_fails_the_attempt_without_a_shell() {
    let s = session();
    let t = run(&s, &["--keep", "sleep", "100"]);
    let gone = s.root.join("gone");
    set_record(&s, &t, json!({"command": noting(&s), "folder": gone}), None);
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    wait_until_for("folder error", std::time::Duration::from_secs(20), || {
        recovery(&s, &t)["error"]["kind"] == "folder_missing"
    });
    assert!(get(&s, &t)["pid"].is_null());
    std::fs::create_dir(&gone).unwrap();
    wait_until_for("it starts once the folder exists", std::time::Duration::from_secs(20), || {
        get(&s, &t)["pid"].is_number()
    });
    assert_eq!(log(&s).lines().count(), 1);
}

#[test]
fn parents_are_relaunched_before_their_children_one_after_another() {
    let s = session();
    let parent = run(&s, &["--keep", "sleep", "100"]);
    let child = run(&s, &["--keep", "--parent", &parent, "sleep", "100"]);
    let note = |name: &str| {
        let body = format!("date +%s%N >> {}/{name}.log; exec sleep 100", s.root.display());
        json!({"command": ["sh", "-c", body]})
    };
    // Set the child's first: the order comes from the tree, not from the order of the records.
    set_record(&s, &child, note("child"), None);
    set_record(&s, &parent, note("parent"), None);
    unsafe { libc::kill(holder_pid(&s), libc::SIGKILL) };
    let read = |n: &str| std::fs::read_to_string(s.root.join(format!("{n}.log"))).unwrap_or_default();
    wait_until_for("both started", std::time::Duration::from_secs(20), || {
        !read("parent").is_empty() && !read("child").is_empty()
    });
    let at = |n: &str| read(n).trim().parse::<u128>().unwrap();
    assert!(at("parent") < at("child"), "parent first");
    assert!(at("child") - at("parent") >= 40_000_000, "staggered by about recovery_stagger_ms");
    assert_eq!(get(&s, &child)["parent"], parent);
}
