//! A replaced environment is honored on both ends of a relay.
#![cfg(unix)]

mod common;

use common::{Session, fake_ssh};
use serde_json::json;

fn assert_replaced(local: &Session, process: &Session, on: Option<&str>) {
    let output = process.root.join("environment-result");
    let script = format!(
        "printf '%s|%s|%s' \"$PASSED_VALUE\" \"${{CORE_ONLY_VALUE-unset}}\" \"${{HC_TERMINAL_ID-unset}}\" > '{}'",
        output.display()
    );
    let mut params = json!({
        "argv": ["/bin/sh", "-c", script],
        "env": {"PASSED_VALUE": "from-client"},
        "env_replace": true,
        "wait": true,
    });
    if let Some(machine) = on {
        params["on"] = json!(machine);
    }
    let reply = local.connect().call(1, "terminal.run", params);
    assert_eq!(reply["result"]["env_replace"], true, "{reply}");
    let value = std::fs::read_to_string(output).unwrap();
    assert!(value.starts_with("from-client|unset|t"), "{value}");
}

#[test]
fn replacing_local_environment_keeps_only_client_and_managed_variables() {
    let mut local = Session::new();
    local.env.push(("CORE_ONLY_VALUE".into(), "must-not-leak".into()));
    local.json(&["server", "status"]);
    assert_replaced(&local, &local, None);
}

#[test]
fn replacing_remote_environment_does_not_inherit_the_remote_core() {
    let mut remote = Session::new();
    remote.env.push(("CORE_ONLY_VALUE".into(), "must-not-leak".into()));
    remote.json(&["server", "status"]);
    let mut local = Session::new();
    local.env.push(fake_ssh(&local, &[("rohan", &remote)]));
    local.json(&["machine", "add", "rohan"]);
    assert_replaced(&local, &remote, Some("rohan"));
}

#[test]
fn old_remote_rejects_env_replace_before_starting_the_program() {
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
    let reply = local.connect().call(
        1,
        "terminal.run",
        json!({
            "on": "rohan", "argv": ["/bin/sh", "-c", format!("touch '{}'", marker.display())],
            "env_replace": true, "env": {}
        }),
    );
    assert_eq!(reply["error"]["data"]["kind"], "needs_update", "{reply}");
    assert!(!marker.exists());
}
