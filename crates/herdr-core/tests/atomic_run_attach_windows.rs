//! Atomic start-and-attach on Windows ConPTY, through the real framed transport.
#![cfg(windows)]

use herdr_core::wire;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");

struct Session {
    root: PathBuf,
    name: String,
}

impl Session {
    fn command(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&self.root)
            .env("HC_SESSION", &self.name)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("HC_SETTLE_MS", "0")
            .env_remove("HC_TERMINAL_ID")
            .env_remove("HC_SOCKET")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_TTY");
        cmd
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.command().args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn frame(reader: &mut impl Read) -> (u32, u8, Vec<u8>) {
    let mut header = [0; wire::HEADER];
    reader.read_exact(&mut header).expect("frame header");
    let (channel, kind, len) = wire::decode_header(&header).unwrap();
    let mut payload = vec![0; len];
    reader.read_exact(&mut payload).expect("frame payload");
    (channel, kind, payload)
}

#[test]
fn immediate_runs_deliver_the_initial_paint_output_and_close() {
    let name = format!("atomic-{}", std::process::id());
    let root = std::env::temp_dir().join(format!("hc-{name}"));
    std::fs::create_dir_all(&root).unwrap();
    let s = Session { root, name };
    assert!(s.command().args(["server", "start"]).status().unwrap().success());
    let mut child = s.command().arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = std::panic::catch_unwind(move || {
            writeln!(input, "{}", json!({"jsonrpc":"2.0", "id":0, "method":"hello", "params":{"framed":true}}))
                .unwrap();
            let mut hello = String::new();
            output.read_line(&mut hello).unwrap();
            let hello: Value = serde_json::from_str(&hello).unwrap();
            assert!(hello["result"]["features"].as_array().unwrap().contains(&json!("run_attach")), "{hello}");
            for id in 1..=100 {
                let marker = format!("atomic-start-{id:03}");
                let command = format!("echo {marker} & exit /b 7");
                let req = json!({"jsonrpc":"2.0", "id":id, "method":"terminal.run", "params":{
                    "argv":["cmd.exe", "/d", "/c", command], "attach":{"cols":80, "rows":24, "paint_end":true}
                }});
                input.write_all(&wire::encode(0, wire::DATA, req.to_string().as_bytes())).unwrap();
                let (ch, kind, payload) = frame(&mut output);
                assert_eq!((ch, kind), (0, wire::DATA), "stream frame arrived before reply");
                let reply: Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(reply["id"], id, "{reply}");
                assert_eq!(reply["result"]["paint_end"], true, "{reply}");
                let channel = reply["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{reply}")) as u32;
                assert_ne!(channel, 0);
                let (ch, kind, mut bytes) = frame(&mut output);
                assert_eq!((ch, kind), (channel, wire::DATA), "initial paint");
                assert!(!bytes.is_empty());
                assert!(bytes[0] == 0x1b || bytes[0] == 0x18, "initial paint must precede output");
                input.write_all(&wire::encode(channel, wire::CREDIT, &(bytes.len() as u32).to_le_bytes())).unwrap();
                let mut live = Vec::new();
                let mut saw_paint_end = false;
                loop {
                    let (ch, kind, payload) = frame(&mut output);
                    assert_eq!(ch, channel);
                    match kind {
                        wire::DATA => {
                            input
                                .write_all(&wire::encode(channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes()))
                                .unwrap();
                            if saw_paint_end {
                                live.extend_from_slice(&payload);
                            } else {
                                bytes.extend_from_slice(&payload);
                            }
                        }
                        wire::PAINT_END => {
                            assert!(!saw_paint_end);
                            assert!(payload.is_empty());
                            assert!(!String::from_utf8_lossy(&bytes).contains(&marker), "output arrived inside paint");
                            saw_paint_end = true;
                        }
                        wire::CLOSE => {
                            assert!(saw_paint_end);
                            let close: Value = serde_json::from_slice(&payload).unwrap();
                            assert_eq!(close["exit_code"], 7, "{close}");
                            assert!(String::from_utf8_lossy(&live).contains(&marker), "missing {marker}: {live:?}");
                            break;
                        }
                        _ => panic!("unexpected frame kind {kind}"),
                    }
                }
            }
        });
        tx.send(result).ok();
    });
    let result = rx.recv_timeout(Duration::from_secs(120));
    let _ = child.kill();
    let _ = child.wait();
    worker.join().unwrap();
    match result {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(_) => panic!("timed out waiting for framed atomic runs"),
    }
}
