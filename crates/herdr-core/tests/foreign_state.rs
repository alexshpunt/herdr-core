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

    /// Whether anything listens on the default session's endpoint here.
    fn default_endpoint_is_free(&self) -> bool {
        #[cfg(unix)]
        let socket = self.root.join("run/herdr-core/default.sock");
        #[cfg(windows)]
        let socket = PathBuf::from(format!(r"\\.\pipe\herdr-core-{}-default.sock", self.user));
        herdr_core::platform::connect(&socket).is_err()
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
    let other = s.state_dir("state-b", "shared");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("core.json"), r#"{"id":"feedfacefeedface","name":"elsewhere"}"#).unwrap();

    #[cfg(unix)]
    let socket = s.root.join("run/herdr-core/shared.sock");
    #[cfg(windows)]
    let socket = PathBuf::from(format!(r"\\.\pipe\herdr-core-{}-shared.sock", s.user));
    let out = s.command("state-b", Some("shared"), &["--json", "ls"]).env("HC_SOCKET", &socket).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let _: Value = serde_json::from_slice(&out.stdout).unwrap();
    // Commands that require an existing core use a separate connection path.
    let stop =
        s.command("state-b", Some("shared"), &["--json", "server", "stop"]).env("HC_SOCKET", &socket).output().unwrap();
    assert!(stop.status.success(), "{}", String::from_utf8_lossy(&stop.stderr));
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
