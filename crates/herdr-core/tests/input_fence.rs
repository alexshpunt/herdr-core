#![cfg(target_os = "linux")]
mod common;

use common::*;
use serde_json::{Value, json};

#[test]
fn cancel_restores_kept_program_recovery_after_a_core_restart() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let scope_file = s.root.join("scope");
    let mut rpc = s.connect();
    let started = rpc.call(
        1,
        "terminal.run",
        json!({
            "argv": ["sh", "-c", "printf %s \"$HC_SCOPE\" > \"$1\"; exec cat", "fence-fixture", scope_file],
            "keep": true,
            "bg": true,
        }),
    );
    let terminal = started["result"]["address"].as_str().expect("terminal started");
    wait_until("program running with its Core scope", || scope_file.metadata().is_ok_and(|m| m.len() > 0));
    let scope = std::fs::read_to_string(scope_file).unwrap();
    let before = get(&s, terminal);
    let prior = s.json(&["keep", terminal, "--", "sleep", "3600"])["recover"].clone();
    let successor = json!(["sleep", "300"]);
    assert_ne!(prior, successor);
    let nonce = "a".repeat(32);
    let fence = |operation, nonce: &str, recover: Value| {
        let reply = s.connect().call(
            1,
            "terminal.input_fence",
            json!({
                "terminal": terminal, "scope": scope, "pid": before["pid"], "operation": operation,
                "nonce": nonce, "recover": recover,
            }),
        );
        assert_eq!(reply["result"], json!({}), "{reply}");
    };
    fence("prepare", &nonce, Value::Null);
    fence("commit", &nonce, successor.clone());
    assert_eq!(get(&s, terminal)["recover"], successor);
    s.json(&["server", "restart"]);
    fence("cancel", &"b".repeat(32), Value::Null);
    assert_eq!(get(&s, terminal)["recover"], successor);
    fence("cancel", &nonce, Value::Null);
    let after = get(&s, terminal);
    assert_eq!(after["pid"], before["pid"]);
    assert_eq!(after["recover"], prior);
    s.json(&["send", terminal, "input after cancel"]);
    wait_until("original program receives input again", || text(&s, terminal).contains("input after cancel"));
}
