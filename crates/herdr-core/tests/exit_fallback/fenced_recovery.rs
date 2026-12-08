use super::{fixture, kill_holder, report_ready};
use crate::common::*;
use herdr_core::wire;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const OLD_FENCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW_FENCE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Recovered {
    session: Session,
    terminal: String,
    pid: Value,
    scope: String,
    tty: String,
}

fn recovered_with_committed_fence() -> Recovered {
    let (s, original) = fixture();
    let terminal = original["address"].as_str().unwrap().to_owned();
    let scope = std::fs::read_to_string(s.root.join("scope")).unwrap();
    let command = json!([
        "/bin/sh",
        "-c",
        "cd \"$1\"; tty > \"$2\"; printf %s \"$HC_SCOPE\" > \"$3\"; echo fenced-root; while [ ! -f \"$4\" ]; do sleep 0.02; done; rm \"$4\"; exit 0",
        "fixture",
        s.root.join("last"),
        s.root.join("recovery-tty"),
        s.root.join("recovery-scope"),
        s.root.join("exit"),
    ]);
    let fence = |operation, recover| {
        let reply = s.connect().call(
            1,
            "terminal.input_fence",
            json!({
                "terminal": terminal, "operation": operation, "pid": original["pid"],
                "scope": scope, "nonce": OLD_FENCE, "recover": recover,
            }),
        );
        assert_eq!(reply["result"], json!({}), "{reply}");
    };
    fence("prepare", Value::Null);
    fence("commit", command);
    assert_ne!(get(&s, &terminal)["pid"], Value::Null);
    kill_holder(&s);
    wait_until("committed handoff recovered in a new holder", || {
        let t = get(&s, &terminal);
        t["pid"].is_number() && t["pid"] != original["pid"] && text(&s, &terminal).contains("fenced-root")
    });
    let current = get(&s, &terminal);
    assert!(current["recovery"]["stable_since_ms"].is_null(), "{current}");
    let scope = std::fs::read_to_string(s.root.join("recovery-scope")).unwrap();
    let tty = std::fs::read_to_string(s.root.join("recovery-tty")).unwrap().trim().to_owned();
    Recovered { session: s, terminal, pid: current["pid"].clone(), scope, tty }
}

impl Recovered {
    fn ready(&self) {
        let reply = report_ready(&self.session, &self.terminal, &self.pid, &self.scope);
        assert!(reply["result"].is_object(), "{reply}");
    }

    fn fence(&self, pid: &Value, operation: &str, nonce: &str, recover: Value) -> Value {
        self.session.connect().call(
            1,
            "terminal.input_fence",
            json!({
                "terminal": self.terminal, "operation": operation, "pid": pid,
                "scope": self.scope, "nonce": nonce, "recover": recover,
            }),
        )
    }

    fn exit_zero(&self) {
        std::fs::write(self.session.root.join("exit"), []).unwrap();
    }

    fn sigkill(&self) {
        assert_eq!(unsafe { libc::kill(self.pid.as_i64().unwrap() as i32, libc::SIGKILL) }, 0);
    }
}

fn assert_input_blocked(s: &Session, terminal: &str, viewer: &mut framed::Viewer) {
    let refused = s.connect().call(1, "terminal.send", json!({"terminal": terminal, "text": "exit"}));
    assert_eq!(refused["error"]["data"]["kind"], "unavailable", "{refused}");

    viewer.typed(b"exit\r");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (channel, kind, _) = viewer
            .conn
            .read(deadline.saturating_duration_since(Instant::now()))
            .expect("committed fence must reject raw viewer input");
        if channel == viewer.channel && kind == wire::INPUT_REJECTED {
            break;
        }
        assert!(Instant::now() < deadline, "no input rejection from the fence");
    }
}

fn inherited_fence_allows_fallback(signal: Option<i32>) {
    let recovered = recovered_with_committed_fence();
    let Recovered { session: s, terminal, pid, tty, .. } = &recovered;
    let mut viewer = framed::Viewer::attach(s, terminal, 100, 25, json!({"input_rejections": true}));
    viewer.shows("fenced-root");
    assert_input_blocked(s, terminal, &mut viewer);
    recovered.ready();
    if signal.is_none() {
        let reply = s.connect().call(
            1,
            "terminal.exit_fallback",
            json!({
                "terminal": terminal, "exit_fallback": {"argv": ["/bin/sh", "-i"], "env_policy": "login"},
            }),
        );
        assert!(reply["result"]["exit_fallback"].is_object(), "{reply}");
    }
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    // Readiness alone must not deliver either old input attempt to the recovered root or its successor.
    assert_input_blocked(s, terminal, &mut viewer);
    let code = if signal.is_some() {
        recovered.sigkill();
        None
    } else {
        recovered.exit_zero();
        Some(0)
    };
    let event = next_event(&mut events, |e| {
        matches!(e["params"]["type"].as_str(), Some("exit_fallback_started" | "recovery.failed" | "finished" | "lost"))
    });
    assert_eq!(event["params"]["type"], "exit_fallback_started", "{event}");
    let after = get(s, terminal);
    assert_ne!(&after["pid"], pid);
    assert_eq!(after["state"], "live");
    assert_eq!(&after["address"], terminal);
    assert_eq!(after["cwd"], json!(s.root.join("last")));
    assert!(after["exit_fallback"].is_null());
    assert!(after["recovery"].is_null());
    assert_eq!(after["exit_fallback_started"], json!({"previous_pid": pid, "exit": {"code": code, "signal": signal}}));
    assert!(viewer.closed.is_none());

    // No fence RPC or shell integration: the replacement accepts fresh input as soon as Core publishes it.
    s.json(&["send", terminal, "printf 'fresh-fallback-pid:%s\\n' \"$$\""]);
    viewer.shows(&format!("fresh-fallback-pid:{}", after["pid"]));
    if signal.is_some() {
        s.json(&["server", "restart"]);
        assert_eq!(get(s, terminal)["pid"], after["pid"]);
        viewer = framed::Viewer::attach(s, terminal, 100, 25, json!({"input_rejections": true}));
    }
    viewer.typed(b"printf 'shell-cwd:%s\\nshell-tty:%s\\n' \"$PWD\" \"$(tty)\"\r");
    viewer.shows(&format!("shell-cwd:{}", s.root.join("last").display()));
    viewer.shows(&format!("shell-tty:{tty}"));
    if signal.is_none() {
        let reply = s.connect().call(
            1,
            "terminal.exit_fallback",
            json!({
                "terminal": terminal, "exit_fallback": {"argv": ["/bin/sh", "-i"], "env_policy": "login"},
            }),
        );
        assert!(reply["result"]["exit_fallback"].is_object(), "{reply}");
        viewer.typed(b"exit\r");
        let second_exit = next_event(&mut events, |e| {
            matches!(e["params"]["type"].as_str(), Some("exit_fallback_started" | "finished" | "lost"))
        });
        assert_eq!(second_exit["params"]["type"], "exit_fallback_started", "{second_exit}");
        assert_eq!(get(s, terminal)["exit_fallback_started"]["previous_pid"], after["pid"]);
    }
    viewer.typed(b"exit\r");
    wait_until("fallback shell exits without another replacement", || get(s, terminal)["state"] == "finished");
}

#[test]
fn exit_zero_after_fenced_recovery_leaves_a_usable_shell() {
    inherited_fence_allows_fallback(None);
}

#[test]
fn sigkill_after_fenced_recovery_leaves_a_usable_shell() {
    inherited_fence_allows_fallback(Some(libc::SIGKILL));
}

#[test]
fn inherited_fence_before_readiness_keeps_the_quick_exit_retry() {
    let recovered = recovered_with_committed_fence();
    let Recovered { session: s, terminal, pid, .. } = &recovered;
    let mut events = s.connect();
    events.call(1, "events.subscribe", json!({"terminal": terminal}));
    recovered.exit_zero();
    let event = next_event(&mut events, |e| {
        matches!(e["params"]["type"].as_str(), Some("recovery.failed" | "exit_fallback_started"))
    });
    assert_eq!(event["params"]["type"], "recovery.failed", "{event}");
    assert_eq!(event["params"]["data"]["error"]["exit_code"], 0);
    wait_until("a new attempt follows the failed launch", || {
        let t = get(s, terminal);
        t["pid"].is_number() && &t["pid"] != pid && t["recovery"]["state"] == "running"
    });
    assert!(get(s, terminal)["exit_fallback_started"].is_null());
}

#[test]
fn new_prepare_after_recovery_readiness_still_suppresses_fallback() {
    let recovered = recovered_with_committed_fence();
    let Recovered { session: s, terminal, pid, .. } = &recovered;
    recovered.ready();
    let opened = recovered.fence(pid, "ready", OLD_FENCE, Value::Null);
    assert_eq!(opened["result"], json!({}), "{opened}");
    let prepared = recovered.fence(pid, "prepare", NEW_FENCE, Value::Null);
    assert_eq!(prepared["result"], json!({}), "{prepared}");
    recovered.ready();
    recovered.exit_zero();
    wait_until("the root finishes without a fallback during Prepare", || get(s, terminal)["state"] == "finished");
    assert!(get(s, terminal)["exit_fallback_started"].is_null());
}

#[test]
fn new_commit_after_recovery_readiness_still_suppresses_fallback() {
    let recovered = recovered_with_committed_fence();
    let Recovered { session: s, terminal, pid, .. } = &recovered;
    recovered.ready();
    let opened = recovered.fence(pid, "ready", OLD_FENCE, Value::Null);
    assert_eq!(opened["result"], json!({}), "{opened}");
    let prepared = recovered.fence(pid, "prepare", NEW_FENCE, Value::Null);
    assert_eq!(prepared["result"], json!({}), "{prepared}");
    let command = json!(["/bin/sh", "-c", "echo fresh-recovery; exec cat"]);
    let committed = recovered.fence(pid, "commit", NEW_FENCE, command);
    assert_eq!(committed["result"], json!({}), "{committed}");
    recovered.ready();
    recovered.sigkill();
    wait_until("the new handoff's recovery command runs", || text(s, terminal).contains("fresh-recovery"));
    assert!(get(s, terminal)["exit_fallback_started"].is_null());
}
