//! Atomic start-and-attach on real PTYs, including a relayed connection.
#![cfg(unix)]

mod common;

use common::framed::Framed;
use common::{Session, fake_ssh};
use herdr_core::wire;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// The reply must precede every frame on the new channel. In particular, even
/// a program which exits immediately must not beat its viewer to the PTY.
fn quick_run(conn: &mut Framed, on: Option<&str>, n: usize, observer: bool, parent: Option<&str>) -> String {
    let marker = format!("atomic-start-{n:03}");
    let command = format!("printf '{marker}\\n'; exit 7");
    let mut params = json!({
        "argv": ["sh", "-c", command],
        "attach": {"cols": 80, "rows": 24, "paint_end": true, "observe": observer, "resize_notifications": observer},
    });
    if let Some(on) = on {
        params["on"] = json!(on);
    }
    if let Some(parent) = parent {
        params["parent"] = json!(parent);
        params["no_notify"] = json!(true);
    }
    let reply = conn.call("terminal.run", params);
    let address = reply["result"]["address"].as_str().unwrap_or_else(|| panic!("{reply}")).to_owned();
    assert_eq!(reply["result"]["paint_end"], true, "{reply}");
    let channel = reply["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{reply}")) as u32;
    assert_ne!(channel, 0, "{reply}");
    assert!(conn.stash.is_empty(), "frames arrived before the run reply: {:?}", conn.stash);

    if observer {
        let resize = conn.read(Duration::from_secs(10)).expect("initial resize");
        assert_eq!((resize.0, resize.1), (channel, wire::RESIZE));
        assert_eq!(resize.2.len(), 4);
    }
    let first = conn.read(Duration::from_secs(10)).expect("initial paint");
    assert_eq!((first.0, first.1), (channel, wire::DATA), "initial frame: {first:?}");
    assert!(!first.2.is_empty(), "initial paint must not be empty");
    assert!(first.2[0] == 0x1b || first.2[0] == 0x18, "initial paint must precede output");
    conn.send(channel, wire::CREDIT, &(first.2.len() as u32).to_le_bytes());

    let mut paint = first.2;
    let mut output = Vec::new();
    let mut saw_paint_end = false;
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(10), "no CLOSE for {marker}");
        let (ch, kind, payload) = conn.read(Duration::from_secs(10)).expect("stream frame");
        assert_eq!(ch, channel, "unexpected channel");
        match kind {
            wire::DATA => {
                conn.send(channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
                if saw_paint_end {
                    output.extend_from_slice(&payload);
                } else {
                    paint.extend_from_slice(&payload);
                }
            }
            wire::PAINT_END => {
                assert!(!saw_paint_end, "duplicate initial PAINT_END");
                assert!(payload.is_empty());
                assert!(!String::from_utf8_lossy(&paint).contains(&marker), "program output arrived inside the paint");
                saw_paint_end = true;
            }
            wire::CLOSE => {
                assert!(saw_paint_end, "CLOSE before PAINT_END");
                let close: Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(close["exit_code"], 7, "{close}");
                assert!(String::from_utf8_lossy(&output).contains(&marker), "missing {marker}: {output:?}");
                break;
            }
            _ => panic!("unexpected frame kind {kind}"),
        }
    }
    address
}

#[test]
fn one_hundred_immediate_local_runs_keep_paint_output_and_close_in_order() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let hello = s.connect().call(1, "hello", json!({}));
    assert!(hello["result"]["features"].as_array().unwrap().contains(&json!("run_attach")), "{hello}");
    let mut conn = Framed::open(&s);
    for n in 0..100 {
        quick_run(&mut conn, None, n, false, None);
    }
}

#[test]
fn observer_initial_resize_precedes_paint_end_and_program_output() {
    let session = Session::new();
    let mut conn = Framed::open(&session);
    quick_run(&mut conn, None, 0, true, None);
}

#[test]
fn quiet_attached_child_exits_without_notifying_parent() {
    let mut s = Session::new();
    s.env.push(("HC_QUIET_MS".into(), "300".into()));
    let script = common::script(&s, "stty -echo; r state=idle; while read -r l; do echo \"parent-got:$l\"; done");
    let p = s.json(&["run", "--bg", "sh", "-c", &script])["address"].as_str().unwrap().to_owned();
    common::wait_until("parent ready", || common::get(&s, &p)["status"]["state"] == "idle");
    let mut conn = Framed::open(&s);
    let quiet = quick_run(&mut conn, None, 0, false, Some(&p));
    assert_eq!(common::get(&s, &quiet)["parent"], p);
    // A normally notifying child is a positive barrier: Core processed the
    // quiet exit and its notes queue delivered the later exit to this parent.
    let control =
        s.json(&["run", "--bg", "--parent", &p, "sh", "-c", "exit 0"])["address"].as_str().unwrap().to_owned();
    common::wait_until("control exit note", || common::text(&s, &p).contains(&format!("<hc>{control} exited")));
    let screen = common::text(&s, &p);
    assert!(!screen.contains(&format!("<hc>{quiet} ")), "quiet child notified parent: {screen}");
}

#[test]
fn immediate_remote_runs_keep_paint_output_and_close_in_order() {
    let remote = Session::new();
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, &[("rohan", &remote)]));
    local.json(&["machine", "add", "rohan"]);
    let mut conn = Framed::open(&local);
    for n in 0..10 {
        quick_run(&mut conn, Some("rohan"), n, false, None);
    }
}

fn stalled_viewer_is_told_before_repaint(on: Option<&str>, local: &Session, process: &Session) {
    let ready = process.root.join("burst-ready");
    let proceed = process.root.join("burst-proceed");
    let script = format!(
        "head -c 12582912 /dev/zero | tr '\\000' x; printf '\\nBURST_PROCESSED\\n'; touch '{}'; while [ ! -e '{}' ]; do sleep 0.02; done; printf LIVE_AFTER_LOSS; exit 7",
        ready.display(),
        proceed.display()
    );
    let mut conn = Framed::open(local);
    let mut params = json!({
        "argv": ["sh", "-c", script],
        "attach": {"cols": 80, "rows": 24, "loss_notifications": true, "paint_end": true},
    });
    if let Some(machine) = on {
        params["on"] = json!(machine);
    }
    let reply = conn.call("terminal.run", params);
    assert_eq!(reply["result"]["loss_notifications"], true, "{reply}");
    assert_eq!(reply["result"]["paint_end"], true, "{reply}");
    let channel = reply["result"]["channel"].as_u64().unwrap() as u32;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "burst did not complete");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The marker file says the writer is done, not that Core has consumed its
    // PTY. Wait for the final marker in Core's screen before granting credit.
    let address = reply["result"]["address"].as_str().unwrap();
    while !common::text(local, address).contains("BURST_PROCESSED") {
        assert!(Instant::now() < deadline, "core did not process the burst");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut saw_loss = false;
    let mut saw_paint = false;
    let mut saw_repaint_end = false;
    while !saw_repaint_end {
        assert!(Instant::now() < deadline, "no loss notification and completed paint");
        let (ch, kind, payload) = conn.read(Duration::from_secs(10)).expect("stream frame");
        assert_eq!(ch, channel);
        match kind {
            wire::DATA => {
                conn.send(channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
                if saw_loss && !saw_paint {
                    assert_eq!(payload.first(), Some(&0x18), "repaint follows loss");
                    saw_paint = true;
                }
            }
            wire::PAINT_END => {
                assert!(payload.is_empty());
                if saw_loss {
                    assert!(saw_paint, "PAINT_END before repaint");
                    saw_repaint_end = true;
                }
            }
            8 => {
                assert!(payload.is_empty());
                saw_loss = true;
            }
            _ => panic!("unexpected frame kind {kind}"),
        }
    }
    std::fs::write(&proceed, b"go").unwrap();
    let mut live = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "no live output and close");
        let (ch, kind, payload) = conn.read(Duration::from_secs(10)).expect("stream frame");
        assert_eq!(ch, channel);
        match kind {
            wire::DATA => {
                conn.send(channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
                live.extend_from_slice(&payload);
            }
            wire::CLOSE => {
                let close: Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(close["exit_code"], 7);
                assert!(String::from_utf8_lossy(&live).contains("LIVE_AFTER_LOSS"));
                break;
            }
            _ => panic!("unexpected frame kind {kind}"),
        }
    }
}

#[test]
fn stalled_local_viewer_receives_loss_before_repaint_and_live_output() {
    let session = Session::new();
    stalled_viewer_is_told_before_repaint(None, &session, &session);
}

#[test]
fn stalled_relayed_viewer_receives_loss_before_repaint_and_live_output() {
    let remote = Session::new();
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, &[("rohan", &remote)]));
    local.json(&["machine", "add", "rohan"]);
    stalled_viewer_is_told_before_repaint(Some("rohan"), &local, &remote);
}

#[test]
fn plain_connection_rejects_attach_before_starting_the_program() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let marker = s.root.join("unexpected-start");
    let line = format!("touch {}", marker.display());
    let reply = s.connect().call(
        1,
        "terminal.run",
        json!({
            "argv": ["sh", "-c", line], "attach": {"cols": 80, "rows": 24}
        }),
    );
    assert!(reply.get("error").is_some(), "{reply}");
    assert!(!marker.exists(), "invalid request started the program");
}

#[test]
fn failed_spawn_does_not_send_a_frame_for_an_unknown_channel() {
    let session = Session::new();
    let mut conn = Framed::open(&session);
    let reply = conn.call(
        "terminal.run",
        json!({
            "argv": ["/no-such-executable-for-atomic-run"],
            "attach": {"cols": 80, "rows": 24}
        }),
    );
    assert_eq!(reply["error"]["data"]["kind"], "spawn_failed", "{reply}");
    assert!(conn.stash.is_empty(), "unannounced frame before error: {:?}", conn.stash);
    assert!(conn.read(Duration::from_millis(200)).is_none(), "unannounced frame after error");
}

#[test]
fn wait_and_attach_is_rejected_before_start() {
    let session = Session::new();
    let marker = session.root.join("unexpected-wait-start");
    let mut conn = Framed::open(&session);
    let reply = conn.call(
        "terminal.run",
        json!({
            "argv": ["sh", "-c", format!("touch '{}'", marker.display())],
            "wait": true,
            "attach": {"cols": 80, "rows": 24}
        }),
    );
    assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
    assert!(!marker.exists());
}

#[test]
fn template_first_message_and_attach_is_rejected_before_start() {
    let session = Session::new();
    let marker = session.root.join("unexpected-template-start");
    let templates = session.root.join("config/herdr-core/templates");
    std::fs::create_dir_all(&templates).unwrap();
    std::fs::write(templates.join("test.md"), format!("---\ncommand: touch '{}'\n---\n", marker.display())).unwrap();
    let mut conn = Framed::open(&session);
    let reply = conn.call("terminal.run", json!({"argv": ["test", "task"], "attach": {"cols": 80, "rows": 24}}));
    assert_eq!(reply["error"]["data"]["kind"], "invalid_params", "{reply}");
    assert!(!marker.exists());
}

#[test]
fn old_remote_is_rejected_without_starting_the_program() {
    let Some(old) = std::env::var_os("HC_OLD_BIN") else {
        eprintln!("skipped: no HC_OLD_BIN (run scripts/upgrade-test.sh <previous release>)");
        return;
    };
    let mut remote = Session::new();
    let dir = remote.root.join("old-bin");
    std::fs::create_dir_all(&dir).unwrap();
    remote.bin = dir.join("herdr-core");
    std::fs::copy(old, &remote.bin).unwrap();
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, &[("rohan", &remote)]));
    local.json(&["machine", "add", "rohan"]);
    let marker = remote.root.join("unexpected-start");
    let line = format!("touch {}", marker.display());
    let mut conn = Framed::open(&local);
    let reply = conn.call(
        "terminal.run",
        json!({
            "on": "rohan", "argv": ["sh", "-c", line], "attach": {"cols": 80, "rows": 24}
        }),
    );
    assert_eq!(reply["error"]["data"]["kind"], "needs_update", "{reply}");
    assert!(!marker.exists(), "old remote started the program");
}
