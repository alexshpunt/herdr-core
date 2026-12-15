//! A Pi-style input-capable observer on a real PTY, locally and over a relay.
#![cfg(unix)]

mod common;

use common::framed::{Frame, Framed};
use common::{Session, fake_ssh, wait_until};
use herdr_core::wire;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn next(conn: &mut Framed, until: Instant) -> Frame {
    if let Some(frame) = conn.stash.pop_front() {
        return frame;
    }
    loop {
        assert!(Instant::now() < until, "timed out waiting for a stream frame");
        if let Some(frame) = conn.read(Duration::from_millis(100)) {
            return frame;
        }
    }
}

/// Consume through the program's acknowledgement. The acknowledgement is
/// produced only after the input reached the PTY, so it is also a barrier for
/// an INPUT_ELSEWHERE queued before that input was forwarded.
fn through_text(conn: &mut Framed, channel: u32, text: &str) -> Vec<Frame> {
    let until = Instant::now() + Duration::from_secs(10);
    let mut frames = Vec::new();
    let mut bytes = Vec::new();
    while !String::from_utf8_lossy(&bytes).contains(text) {
        let frame = next(conn, until);
        assert_eq!(frame.0, channel);
        if frame.1 == wire::DATA {
            conn.send(channel, wire::CREDIT, &(frame.2.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&frame.2);
        }
        assert_ne!(frame.1, wire::CLOSE, "terminal ended before {text}");
        frames.push(frame);
    }
    frames
}

fn events(frames: &[Frame]) -> usize {
    for (_, kind, payload) in frames {
        if *kind == wire::INPUT_ELSEWHERE {
            assert!(payload.is_empty());
        }
    }
    frames.iter().filter(|(_, kind, _)| *kind == wire::INPUT_ELSEWHERE).count()
}

/// A resize notification must precede the corresponding replacement paint.
fn through_resize_paint(conn: &mut Framed, channel: u32, cols: u16, rows: u16) {
    let size = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
    let until = Instant::now() + Duration::from_secs(10);
    let mut resized = false;
    let mut painted = false;
    loop {
        let (ch, kind, payload) = next(conn, until);
        assert_eq!(ch, channel);
        assert_ne!(kind, wire::CLOSE, "terminal ended during resize");
        if kind == wire::RESIZE && payload == size {
            resized = true;
            painted = false;
        } else if kind == wire::DATA {
            conn.send(channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
            if resized && !payload.is_empty() {
                painted = true;
            }
        } else if kind == wire::PAINT_END && resized && painted {
            return;
        }
    }
}

fn grid(session: &Session, address: &str) -> (u64, u64) {
    let r = session.json(&["get", address]);
    (r["cols"].as_u64().unwrap(), r["rows"].as_u64().unwrap())
}

fn exercise_observer(local: &Session, on: Option<&str>) {
    let mut observer = Framed::open(local);
    let hello = local.connect().call(1, "hello", json!({}));
    let features = hello["result"]["features"].as_array().unwrap();
    assert!(features.contains(&json!("observer_input")), "{hello}");
    assert!(features.contains(&json!("input_notifications")), "{hello}");
    let mut params = json!({
        "argv": ["sh", "-c", "stty -echo; echo OBSERVER_READY; while IFS= read -r line; do printf 'RECEIVED:%s\\n' \"$line\"; done"],
        "size": {"cols": 73, "rows": 19},
        "attach": {
            "cols": 40, "rows": 10, "observe": true, "observer_input": true,
            "input_notifications": true, "resize_notifications": true, "paint_end": true
        }
    });
    if let Some(machine) = on {
        params["on"] = machine.into();
    }
    let reply = observer.call("terminal.run", params);
    for field in ["observer_input", "input_notifications", "resize_notifications", "paint_end"] {
        assert_eq!(reply["result"][field], true, "{reply}");
    }
    let channel = reply["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{reply}")) as u32;
    let address = reply["result"]["address"].as_str().unwrap().to_owned();
    let initial = through_text(&mut observer, channel, "OBSERVER_READY");
    assert!(initial.iter().any(|(_, k, p)| *k == wire::RESIZE && *p == [73, 0, 19, 0]));
    assert!(initial.iter().any(|(_, k, _)| *k == wire::PAINT_END));
    assert_eq!(events(&initial), 0);
    assert_eq!(grid(local, &address), (73, 19));

    observer.send(channel, wire::DATA, b"observer-human\n");
    assert_eq!(events(&through_text(&mut observer, channel, "RECEIVED:observer-human")), 0);
    observer.send(channel, wire::AUTOMATIC_INPUT, b"observer-auto\n");
    assert_eq!(events(&through_text(&mut observer, channel, "RECEIVED:observer-auto")), 0);

    let mut person = Framed::open(local);
    let attached = person.call(
        "terminal.attach",
        json!({
            "terminal": address, "cols": 100, "rows": 30, "input_notifications": true
        }),
    );
    assert_eq!(attached["result"]["input_notifications"], true, "{attached}");
    let person_channel = attached["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{attached}")) as u32;
    through_resize_paint(&mut observer, channel, 100, 30);
    wait_until("person controls grid", || grid(local, &address) == (100, 30));
    person.send(person_channel, wire::RESIZE, &[104, 0, 31, 0]);
    through_resize_paint(&mut observer, channel, 104, 31);
    wait_until("person resized grid", || grid(local, &address) == (104, 31));

    person.send(person_channel, wire::AUTOMATIC_INPUT, b"person-auto\n");
    assert_eq!(events(&through_text(&mut observer, channel, "RECEIVED:person-auto")), 0);
    person.send(person_channel, wire::DATA, b"person-human\n");
    assert_eq!(events(&through_text(&mut observer, channel, "RECEIVED:person-human")), 1);
    assert_eq!(events(&through_text(&mut person, person_channel, "RECEIVED:person-human")), 0);

    // Input from the observer must not take control of the person's grid.
    observer.send(channel, wire::DATA, b"observer-again\n");
    assert_eq!(events(&through_text(&mut observer, channel, "RECEIVED:observer-again")), 0);
    assert_eq!(events(&through_text(&mut person, person_channel, "RECEIVED:observer-again")), 1);
    assert_eq!(grid(local, &address), (104, 31));

    person.send(person_channel, wire::CLOSE, b"");
    through_resize_paint(&mut observer, channel, 73, 19);
    wait_until("original run grid restored", || grid(local, &address) == (73, 19));
}

#[test]
fn input_capable_observer_follows_another_viewer_locally() {
    exercise_observer(&Session::new(), None);
}

#[test]
fn input_capable_observer_follows_another_viewer_through_a_relay() {
    let remote = Session::new();
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, &[("rohan", &remote)]));
    local.json(&["machine", "add", "rohan"]);
    exercise_observer(&local, Some("rohan"));
}

#[test]
fn a_later_observer_restores_the_run_grid_even_after_a_core_restart() {
    for restart in [false, true] {
        let session = Session::new();
        session.json(&["server", "status"]);
        let started = session.connect().call(
            1,
            "terminal.run",
            json!({
                "argv": ["sh", "-c", "sleep 100"],
                "size": {"cols": 73, "rows": 19}
            }),
        );
        let address = started["result"]["address"].as_str().unwrap_or_else(|| panic!("{started}")).to_owned();
        if restart {
            session.hc(&["server", "restart"]);
        }
        let mut observer = Framed::open(&session);
        let attached = observer.call(
            "terminal.attach",
            json!({
                "terminal": address, "observe": true, "observer_input": true,
                "cols": 40, "rows": 10, "resize_notifications": true, "paint_end": true
            }),
        );
        assert_eq!(attached["result"]["observer_input"], true, "{attached}");
        let channel = attached["result"]["channel"].as_u64().unwrap() as u32;
        let mut person = Framed::open(&session);
        let attached = person.call("terminal.attach", json!({"terminal": address, "cols": 104, "rows": 31}));
        let person_channel = attached["result"]["channel"].as_u64().unwrap() as u32;
        through_resize_paint(&mut observer, channel, 104, 31);
        person.send(person_channel, wire::CLOSE, b"");
        through_resize_paint(&mut observer, channel, 73, 19);
        wait_until("run grid restored", || grid(&session, &address) == (73, 19));
    }
}

#[test]
fn old_remote_does_not_confirm_observer_features() {
    let Some(old) = std::env::var_os("HC_OLD_BIN") else {
        eprintln!("skipped: no HC_OLD_BIN (run scripts/upgrade-test.sh <previous release>)");
        return;
    };
    let mut remote = Session::new();
    let dir = remote.root.join("old-bin");
    std::fs::create_dir_all(&dir).unwrap();
    remote.bin = dir.join("herdr-core");
    std::fs::copy(old, &remote.bin).unwrap();
    let address = common::run(&remote, &["sleep", "100"]);
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, &[("rohan", &remote)]));
    local.json(&["machine", "add", "rohan"]);
    let mut conn = Framed::open(&local);
    let reply: Value = conn.call(
        "terminal.attach",
        json!({
            "terminal": format!("rohan/{address}"), "cols": 80, "rows": 24,
            "observe": true, "observer_input": true, "input_notifications": true
        }),
    );
    assert!(reply["result"]["channel"].is_u64(), "{reply}");
    assert_eq!(reply["result"]["observer_input"], false, "{reply}");
    assert_eq!(reply["result"]["input_notifications"], false, "{reply}");
}
