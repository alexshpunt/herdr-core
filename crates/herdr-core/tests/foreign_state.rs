//! A client whose environment moves hc's state away from the default location
//! must not start a core on the user's default endpoint, and must not talk to a
//! core that is not the one its own state folder belongs to.
//!
//! Every test names its own endpoint (a scratch runtime dir on Unix, a scratch
//! user name in the pipe name on Windows), so none can reach a real core.

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");

struct Scratch {
    root: PathBuf,
    /// The scratch account name that keeps a Windows pipe ours.
    #[cfg_attr(unix, allow(dead_code))]
    user: String,
    /// Every (state, session) a command ran in: whatever core it started is stopped when the test ends.
    used: Mutex<Vec<(String, Option<String>)>>,
}

impl Scratch {
    fn new() -> Scratch {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = format!("{}x{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(format!("hc-foreign-{n}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("run")).unwrap();
        std::fs::create_dir_all(root.join("profile")).unwrap();
        Scratch { root, user: format!("hcforeign{n}"), used: Mutex::new(Vec::new()) }
    }

    /// Where hc keeps state when the client's environment names `state`.
    fn state_dir(&self, state: &str, session: &str) -> PathBuf {
        self.root.join(state).join("herdr-core").join(session)
    }

    /// `hc` as a client whose state moved to `<root>/<state>`; the session, if any, is named.
    fn hc(&self, state: &str, session: Option<&str>, args: &[&str]) -> Output {
        self.used.lock().unwrap().push((state.into(), session.map(Into::into)));
        self.command(state, session, args).output().unwrap()
    }

    fn command(&self, state: &str, session: Option<&str>, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .current_dir(&self.root)
            .stdin(std::process::Stdio::null())
            .env_remove("HC_SESSION")
            .env_remove("HC_SOCKET")
            .env_remove("HC_NO_AUTOSTART")
            .env_remove("HC_TERMINAL_ID")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_TTY")
            .env("HC_SETTLE_MS", "0");
        #[cfg(unix)]
        cmd.env("HOME", &self.root)
            .env("SHELL", "/bin/sh")
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("XDG_STATE_HOME", self.root.join(state))
            .env("XDG_CONFIG_HOME", self.root.join("config"));
        // The pipe's name is the user's and the session's: a scratch user keeps it ours.
        #[cfg(windows)]
        cmd.env("USERNAME", &self.user)
            .env("USERPROFILE", self.root.join("profile"))
            .env("LOCALAPPDATA", self.root.join(state))
            .env("APPDATA", self.root.join("config"))
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_RUNTIME_DIR");
        if let Some(session) = session {
            cmd.env("HC_SESSION", session);
        }
        cmd
    }

    fn endpoint(&self, session: &str) -> PathBuf {
        #[cfg(unix)]
        let socket = self.root.join("run/herdr-core").join(format!("{session}.sock"));
        #[cfg(windows)]
        let socket = PathBuf::from(format!(r"\\.\pipe\herdr-core-{}-{session}.sock", self.user));
        socket
    }

    /// Whether anything listens on the default session's endpoint here.
    fn default_endpoint_is_free(&self) -> bool {
        herdr_core::platform::connect(&self.endpoint("default")).is_err()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let mut used = std::mem::take(&mut *self.used.lock().unwrap_or_else(|p| p.into_inner()));
        used.sort();
        used.dedup();
        for (state, session) in used {
            let _ = self.command(&state, session.as_deref(), &["server", "stop"]).output();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn error(out: &Output) -> Value {
    let err: Value =
        serde_json::from_slice(&out.stderr).unwrap_or_else(|e| panic!("the command did not fail: {e}: {out:?}"));
    err["error"].clone()
}

fn assert_no_server(out: &Output) {
    assert_eq!(out.status.code(), Some(12), "{out:?}");
    assert_eq!(error(out)["kind"], "no_server", "{out:?}");
}

fn assert_status_stopped(out: &Output) {
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert_eq!(error(out)["kind"], "unavailable", "{out:?}");
}

#[test]
fn status_only_reports_a_running_core() {
    let s = Scratch::new();
    let args = &["--json", "server", "status"];
    assert_status_stopped(&s.hc("moved", Some("status"), args));
    assert!(!s.state_dir("moved", "status").exists());
    assert!(herdr_core::platform::connect(&s.endpoint("status")).is_err());
    #[cfg(unix)]
    assert!(!s.endpoint("status").exists());

    let human = s.hc("moved", Some("status"), &["server", "status"]);
    assert_eq!(human.status.code(), Some(5), "{human:?}");
    assert!(!s.state_dir("moved", "status").exists());
    assert!(herdr_core::platform::connect(&s.endpoint("status")).is_err());
    #[cfg(unix)]
    assert!(!s.endpoint("status").exists());

    let started = s.hc("moved", Some("status"), &["--json", "server", "start"]);
    assert!(started.status.success(), "{started:?}");
    let start: Value = serde_json::from_slice(&started.stdout).unwrap();
    let status = s.hc("moved", Some("status"), args);
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["pid"], start["pid"]);
    let pid = status["pid"].as_u64().unwrap();
    let human = s.hc("moved", Some("status"), &["server", "status"]);
    assert!(human.status.success(), "{human:?}");
    assert!(String::from_utf8_lossy(&human.stdout).contains(&pid.to_string()), "{human:?}");
}

#[test]
fn no_autostart_refuses_each_client_without_creating_a_core() {
    for args in [
        &["--json", "ls"][..],
        &["--json", "get", "t1"][..],
        &["--json", "put", "t1", "fixture.txt"][..],
        &["--json", "kill", "t1"][..],
        &["--json", "connect"][..],
        &["--json", "events"][..],
    ] {
        let s = Scratch::new();
        std::fs::write(s.root.join("fixture.txt"), b"fixture").unwrap();
        // Register before running: cleanup must also work if an assertion fails.
        s.used.lock().unwrap().push(("moved".into(), Some("existing".into())));
        let mut child = s
            .command("moved", Some("existing"), args)
            .env("HC_NO_AUTOSTART", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{args:?} did not exit without a core");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = child.wait_with_output().unwrap();
        assert_no_server(&out);
        assert!(!s.state_dir("moved", "existing").exists(), "{args:?}");
        assert!(herdr_core::platform::connect(&s.endpoint("existing")).is_err(), "{args:?}");
        #[cfg(unix)]
        assert!(!s.endpoint("existing").exists(), "{args:?}");
    }
}

#[cfg(unix)]
#[test]
fn no_autostart_does_not_replace_a_stale_socket() {
    let s = Scratch::new();
    s.used.lock().unwrap().push(("moved".into(), Some("stale".into())));
    let dir = s.root.join("run/herdr-core");
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let out = s.command("moved", Some("stale"), &["--json", "ls"]).env("HC_NO_AUTOSTART", "1").output().unwrap();
    assert_no_server(&out);
    assert!(socket.exists());
    assert!(!s.state_dir("moved", "stale").join("core.json").exists());
}

#[test]
fn no_autostart_reuses_a_running_core_and_does_not_replace_a_stopped_one() {
    let s = Scratch::new();
    let started = s.hc("moved", Some("existing"), &["--json", "server", "start"]);
    assert!(started.status.success(), "{started:?}");
    let before: Value = serde_json::from_slice(&started.stdout).unwrap();
    std::fs::write(s.root.join("fixture.txt"), b"fixture").unwrap();
    let commands =
        [&["--json", "get", "t1"][..], &["--json", "put", "t1", "fixture.txt"][..], &["--json", "kill", "t1"][..]];
    for args in commands {
        let out = s.command("moved", Some("existing"), args).env("HC_NO_AUTOSTART", "1").output().unwrap();
        // A missing terminal error comes from the running core, not the client.
        assert_eq!(out.status.code(), Some(3), "{args:?}: {out:?}");
        assert_eq!(error(&out)["kind"], "not_found", "{args:?}: {out:?}");
    }
    let out = s.command("moved", Some("existing"), &["--json", "ls"]).env("HC_NO_AUTOSTART", "1").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let status = s.hc("moved", Some("existing"), &["--json", "server", "status"]);
    let after: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(after["pid"], before["pid"]);
    let identity = s.state_dir("moved", "existing").join("core.json");
    let saved = std::fs::read(&identity).unwrap();
    let stopped = s.hc("moved", Some("existing"), &["--json", "server", "stop"]);
    assert!(stopped.status.success(), "{stopped:?}");
    for args in commands {
        let out = s.command("moved", Some("existing"), args).env("HC_NO_AUTOSTART", "1").output().unwrap();
        assert_no_server(&out);
    }
    let out = s.command("moved", Some("existing"), &["--json", "ls"]).env("HC_NO_AUTOSTART", "1").output().unwrap();
    assert_no_server(&out);
    assert_eq!(std::fs::read(identity).unwrap(), saved);
    assert_status_stopped(&s.hc("moved", Some("existing"), &["--json", "server", "status"]));
}

#[test]
fn existing_only_streams_end_after_the_core_stops_without_starting_a_replacement() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    for command in ["connect", "events"] {
        let s = Scratch::new();
        let started = s.hc("moved", Some("stream"), &["--json", "server", "start"]);
        assert!(started.status.success(), "{started:?}");
        let mut child = s
            .command("moved", Some("stream"), &["--json", command])
            .env("HC_NO_AUTOSTART", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        if command == "connect" {
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{}}\n")
                .unwrap();
        }
        let (tx, rx) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let result = reader.read_line(&mut line);
            let _ = tx.send((result, line));
            let mut rest = Vec::new();
            let _ = reader.read_to_end(&mut rest);
        });
        let ready = rx.recv_timeout(Duration::from_secs(10));
        if ready.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            reader.join().unwrap();
            panic!("{command} did not connect");
        }
        let (result, line) = ready.unwrap();
        assert!(result.unwrap() > 0, "{command} closed before the core stopped");
        let _: Value = serde_json::from_str(&line).unwrap();
        let stop = s.hc("moved", Some("stream"), &["--json", "server", "stop"]);
        assert!(stop.status.success(), "{stop:?}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                reader.join().unwrap();
                panic!("{command} did not exit after the core stopped");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        reader.join().unwrap();
        assert_status_stopped(&s.hc("moved", Some("stream"), &["--json", "server", "status"]));
    }
}

#[test]
fn explicit_start_works_with_no_autostart_and_other_values_leave_autostart_enabled() {
    let s = Scratch::new();
    s.used.lock().unwrap().push(("moved".into(), Some("explicit".into())));
    let out = s
        .command("moved", Some("explicit"), &["--json", "server", "start"])
        .env("HC_NO_AUTOSTART", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let before: Value = serde_json::from_slice(&out.stdout).unwrap();
    let restarted = s
        .command("moved", Some("explicit"), &["--json", "server", "restart"])
        .env("HC_NO_AUTOSTART", "1")
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{restarted:?}");
    let after: Value = serde_json::from_slice(&restarted.stdout).unwrap();
    assert_eq!(before["core"]["id"], after["core"]["id"]);
    assert_ne!(before["pid"], after["pid"]);
    for (session, value) in [("unset", None), ("empty", Some("")), ("zero", Some("0"))] {
        s.used.lock().unwrap().push(("moved".into(), Some(session.into())));
        let mut cmd = s.command("moved", Some(session), &["--json", "ls"]);
        if let Some(value) = value {
            cmd.env("HC_NO_AUTOSTART", value);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{session}: {out:?}");
    }
}

#[test]
fn explicit_core_passes_no_autostart_to_its_children() {
    let s = Scratch::new();
    s.used.lock().unwrap().push(("moved".into(), Some("inherit".into())));
    let start = s
        .command("moved", Some("inherit"), &["--json", "server", "start"])
        .env("HC_NO_AUTOSTART", "1")
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
    #[cfg(unix)]
    let args = ["exec", "sh", "-c", "printf %s \"$HC_NO_AUTOSTART\""];
    #[cfg(windows)]
    let args = ["exec", "cmd.exe", "/d", "/c", "echo %HC_NO_AUTOSTART%"];
    let out = s.hc("moved", Some("inherit"), &args);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1");
}

#[test]
fn moved_state_without_a_session_starts_no_core_on_the_default_endpoint() {
    let s = Scratch::new();
    let out = s.hc("moved", None, &["--json", "ls"]);
    let free = s.default_endpoint_is_free();
    let err = error(&out);
    assert_eq!((out.status.code(), err["kind"].as_str()), (Some(2), Some("usage")), "{err}");
    assert!(err["hint"].as_str().unwrap().contains("HC_SESSION"), "{err}");
    assert!(free, "a core listens on the default endpoint");
    assert!(!s.root.join("moved/herdr-core").exists(), "state was created for a core that must not start");
}

#[test]
fn moved_state_with_a_saved_identity_does_not_start_on_the_default_endpoint() {
    let s = Scratch::new();
    let state = s.state_dir("moved", "default");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("core.json"), r#"{"id":"feedfacefeedface","name":"elsewhere"}"#).unwrap();

    let out = s.hc("moved", None, &["--json", "ls"]);
    let free = s.default_endpoint_is_free();
    let err = error(&out);
    assert_eq!((out.status.code(), err["kind"].as_str()), (Some(2), Some("usage")), "{err}");
    assert!(err["hint"].as_str().unwrap().contains("HC_SESSION"), "{err}");
    assert!(free, "a core listens on the default endpoint");
}

#[test]
fn moved_state_with_an_invalid_identity_cannot_reach_the_default_core() {
    let s = Scratch::new();
    let started = s.hc("state-a", None, &["--json", "server", "start"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let other = s.state_dir("state-b", "default");
    std::fs::create_dir_all(&other).unwrap();
    for invalid in ["{", "{}", r#"{"id":""}"#, r#"{"id":"  "}"#] {
        std::fs::write(other.join("core.json"), invalid).unwrap();
        for args in [&["--json", "ls"][..], &["--json", "server", "stop"][..]] {
            let out = s.hc("state-b", None, args);
            assert!(!out.status.success(), "invalid identity {invalid} reached another core with {args:?}");
        }
    }
    let own = s.hc("state-a", None, &["--json", "ls"]);
    assert!(own.status.success(), "{}", String::from_utf8_lossy(&own.stderr));
}

#[test]
fn moved_state_with_a_session_starts_its_core_as_before() {
    let s = Scratch::new();
    let out = s.hc("moved", Some("named"), &["--json", "ls"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(s.default_endpoint_is_free());
}

#[test]
fn an_explicit_server_start_with_moved_state_is_unchanged() {
    let s = Scratch::new();
    let out = s.hc("moved", None, &["--json", "server", "start"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn explicit_socket_reaches_its_core_despite_a_stale_client_identity() {
    let s = Scratch::new();
    let started = s.hc("state-a", Some("shared"), &["--json", "server", "start"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let other = s.state_dir("state-b", "other");
    std::fs::create_dir_all(&other).unwrap();
    let identity = other.join("core.json");
    let saved = r#"{"id":"feedfacefeedface","name":"elsewhere"}"#;
    std::fs::write(&identity, saved).unwrap();

    let socket = s.endpoint("shared");
    let out = s
        .command("state-b", Some("other"), &["--json", "ls"])
        .env("HC_SOCKET", &socket)
        .env("HC_NO_AUTOSTART", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let _: Value = serde_json::from_slice(&out.stdout).unwrap();
    // Commands that require an existing core use a separate connection path.
    let stop =
        s.command("state-b", Some("other"), &["--json", "server", "stop"]).env("HC_SOCKET", &socket).output().unwrap();
    assert!(stop.status.success(), "{}", String::from_utf8_lossy(&stop.stderr));
    let out = s
        .command("state-b", Some("other"), &["--json", "ls"])
        .env("HC_SOCKET", &socket)
        .env("HC_NO_AUTOSTART", "1")
        .output()
        .unwrap();
    assert_no_server(&out);
    assert_eq!(std::fs::read_to_string(identity).unwrap(), saved);
}

#[test]
fn a_client_whose_state_belongs_to_another_core_is_told_which_core_answers() {
    let s = Scratch::new();
    let started = s.hc("state-a", Some("shared"), &["--json", "server", "start"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    // Another state folder on the same session: its own identity, another core's endpoint.
    let other = s.state_dir("state-b", "shared");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("core.json"), r#"{"id":"feedfacefeedface","name":"elsewhere"}"#).unwrap();

    let out = s.hc("state-b", Some("shared"), &["--json", "ls"]);
    let err = error(&out);
    let message = err["message"].as_str().unwrap();
    assert_eq!((out.status.code(), err["kind"].as_str()), (Some(5), Some("unavailable")), "{err}");
    assert!(message.contains("different core") && message.contains("feedface"), "{err}");
    assert!(err["hint"].as_str().unwrap().contains("HC_SESSION"), "{err}");

    // Commands requiring an existing core must not bypass the identity check either.
    let stop = s.hc("state-b", Some("shared"), &["--json", "server", "stop"]);
    let stop_err = error(&stop);
    assert_eq!(stop_err["kind"], "unavailable", "{stop_err}");
    assert!(stop_err["message"].as_str().unwrap().contains("different core"), "{stop_err}");

    // The state the core runs on still reaches it.
    let ok = s.hc("state-a", Some("shared"), &["--json", "ls"]);
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
}
