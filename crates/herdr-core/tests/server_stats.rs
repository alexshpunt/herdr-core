//! RPC accounting through real local sockets and framed peer connections.

use herdr_core::{platform, wire};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Session {
    root: PathBuf,
    socket: PathBuf,
    name: String,
    child: Option<Child>,
}

impl Session {
    fn new() -> Self {
        let name = format!("stats-{}", std::process::id());
        let tmp = std::env::var_os("HC_TEST_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| if cfg!(windows) { std::env::temp_dir() } else { PathBuf::from("/var/tmp") });
        let root = tmp.join(&name);
        std::fs::create_dir(&root).unwrap();
        let socket = if cfg!(windows) {
            let (dir, prefix) = platform::endpoints(&root);
            dir.join(format!("{prefix}{name}.sock"))
        } else {
            root.join("core.sock")
        };
        Self { root, socket, name, child: None }
    }

    fn start(&mut self, stats: bool) -> Connection {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_herdr-core"));
        cmd.arg("serve")
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("HC_SESSION", &self.name)
            .env("HC_SOCKET", &self.socket)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env_remove("HC_RPC_STATS")
            .env_remove("HC_TERMINAL_ID")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_TTY")
            .stdin(Stdio::null());
        if stats {
            cmd.env("HC_RPC_STATS", "1");
        }
        let child = self.child.insert(cmd.spawn().unwrap());
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(child.try_wait().unwrap().is_none(), "core exited before listening");
            if let Ok(stream) = platform::connect(&self.socket) {
                return Connection::new(stream);
            }
            assert!(Instant::now() < until, "core did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn connect(&self) -> Connection {
        Connection::new(platform::connect(&self.socket).unwrap())
    }

    fn end(&mut self, conn: &mut Connection, method: &str) {
        conn.result(method, json!({}));
        let child = self.child.as_mut().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                self.child = None;
                return;
            }
            assert!(Instant::now() < until, "core did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            if let Ok(mut stream) = platform::connect(&self.socket) {
                let _ = writeln!(stream, r#"{{"jsonrpc":"2.0","id":0,"method":"server.stop","params":{{}}}}"#);
                let until = Instant::now() + Duration::from_secs(3);
                while child.try_wait().ok().flatten().is_none() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Connection {
    stream: BufReader<platform::Stream>,
    framed: bool,
}

impl Connection {
    fn new(stream: platform::Stream) -> Self {
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Self { stream: BufReader::new(stream), framed: false }
    }

    fn call(&mut self, method: &str, params: Value) -> (Value, usize, usize) {
        let request = json!({"jsonrpc": "2.0", "id": "β", "method": method, "params": params}).to_string();
        let payload = if self.framed {
            let frame = wire::encode(0, wire::DATA, request.as_bytes());
            self.stream.get_mut().write_all(&frame).unwrap();
            loop {
                let mut header = [0; wire::HEADER];
                self.stream.read_exact(&mut header).unwrap();
                let (channel, kind, len) = wire::decode_header(&header).unwrap();
                let mut payload = vec![0; len];
                self.stream.read_exact(&mut payload).unwrap();
                if (channel, kind) == (0, wire::DATA) {
                    break payload;
                }
            }
        } else {
            writeln!(self.stream.get_mut(), "{request}").unwrap();
            let mut line = Vec::new();
            assert_ne!(self.stream.read_until(b'\n', &mut line).unwrap(), 0);
            line.pop();
            line
        };
        let reply: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(reply["id"], "β", "{reply}");
        (reply, request.len(), payload.len())
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let (reply, _, _) = self.call(method, params);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }

    fn peer(&mut self) {
        let hello = self.result("hello", json!({"framed": true, "core": {"id": "fixture", "name": "review-box"}}));
        assert_eq!(hello["framed"], true);
        self.framed = true;
    }
}

fn group<'a>(snapshot: &'a Value, method: &str, prefix: Value) -> &'a Value {
    snapshot["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["method"] == method && row["doc_prefix"] == prefix)
        .unwrap_or_else(|| panic!("missing {method}/{prefix:?}: {snapshot}"))
}

#[test]
fn rpc_stats_measure_plain_and_peer_calls_without_restarting_the_core() {
    let mut session = Session::new();
    let mut plain = session.start(false);
    let mut peer = session.connect();
    peer.peer();
    let pid = plain.result("server.status", json!({}))["pid"].clone();
    assert_eq!(plain.result("server.stats", json!({})), json!({"enabled": false, "methods": []}));

    #[cfg(unix)]
    let argv = ["sh", "-c", "exec sleep 60"];
    #[cfg(windows)]
    let argv = ["cmd.exe", "/d", "/c", "ping -n 60 127.0.0.1"];
    let started = plain.result("terminal.run", json!({"argv": argv}));
    let address = started["address"].as_str().unwrap();
    let terminal_before = plain.result("terminal.get", json!({"terminal": address}));
    assert_eq!(terminal_before["state"], "live");

    assert_eq!(plain.result("server.stats", json!({"enable": true})), json!({"enabled": true, "methods": []}));
    let (a, a_req, a_reply) = plain.call("doc.get", json!({"name": "ho.inbox"}));
    let (b, b_req, b_reply) = plain.call("doc.get", json!({"name": "ho.history"}));
    let (c, c_req, c_reply) = peer.call("doc.get", json!({"name": "ho.peer"}));
    assert_eq!(a["result"]["version"], 0);
    assert_eq!(b["result"]["version"], 0);
    assert_eq!(c["result"]["version"], 0);
    let (hr_reply, hr_req, hr_bytes) = peer.call("doc.get", json!({"name": "hr"}));
    assert_eq!(hr_reply["result"]["version"], 0);
    let note = r#"{"jsonrpc":"2.0","method":"doc.get","params":{"name":"hr.archive"}}"#;
    write!(plain.stream.get_mut(), "{note}\r\n").unwrap();

    let snapshot = plain.result("server.stats", json!({}));
    assert_eq!(snapshot["enabled"], true);
    assert_eq!(snapshot["methods"].as_array().unwrap().len(), 2, "{snapshot}");
    let ho = group(&snapshot, "doc.get", json!("ho"));
    assert_eq!(ho["calls"], 3);
    assert_eq!(ho["request_bytes"], a_req + b_req + c_req);
    assert_eq!(ho["reply_bytes"], a_reply + b_reply + c_reply);
    let callers = ho["callers"].as_array().unwrap();
    assert_eq!(callers.len(), 2);
    assert_eq!(callers[0]["caller"], format!("pid:{}", std::process::id()));
    assert_eq!(callers[0]["calls"], 2);
    assert_eq!(callers[0]["reply_bytes"], a_reply + b_reply);
    assert_eq!(callers[1]["caller"], "route:review-box");
    assert_eq!(callers[1]["calls"], 1);
    assert_eq!(callers[1]["request_bytes"], c_req);
    assert!(ho["max_handling_ns"].as_u64().unwrap() > 0);
    assert!(ho["total_handling_ns"].as_u64().unwrap() >= ho["max_handling_ns"].as_u64().unwrap());
    let hr = group(&snapshot, "doc.get", json!("hr"));
    assert_eq!(hr["calls"], 2);
    assert_eq!(hr["request_bytes"], hr_req + note.len());
    assert_eq!(hr["reply_bytes"], hr_bytes);
    assert_eq!(plain.result("server.stats", json!({})), snapshot);

    let cancel = br#"{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":"missing"}}"#;
    peer.stream.get_mut().write_all(&wire::encode(0, wire::DATA, cancel)).unwrap();
    let snapshot = peer.result("server.stats", json!({}));
    let cancelled = group(&snapshot, "$/cancelRequest", Value::Null);
    assert_eq!(cancelled["calls"], 1);
    assert_eq!(cancelled["request_bytes"], cancel.len());
    assert_eq!(cancelled["reply_bytes"], 0);
    assert_eq!(cancelled["callers"][0]["caller"], "route:review-box");

    assert_eq!(plain.result("server.status", json!({}))["pid"], pid);
    let terminal_after = plain.result("terminal.get", json!({"terminal": address}));
    assert_eq!(terminal_after["pid"], terminal_before["pid"]);
    assert_eq!(terminal_after["state"], "live");
    let reset = plain.result("server.stats", json!({"reset": true}));
    assert_eq!(reset, json!({"enabled": true, "methods": []}));
    let (_, req, reply) = plain.call("terminal.get", json!({"terminal": "missing"}));
    let disabled = plain.result("server.stats", json!({"enable": false}));
    assert_eq!(disabled["enabled"], false);
    let error = group(&disabled, "terminal.get", Value::Null);
    assert_eq!(error["calls"], 1);
    assert_eq!(error["request_bytes"], req);
    assert_eq!(error["reply_bytes"], reply);
    plain.result("server.status", json!({}));
    assert_eq!(plain.result("server.stats", json!({})), disabled);
    assert_eq!(plain.result("server.stats", json!({"enable": true})), reset);
    plain.result("server.status", json!({}));
    session.end(&mut plain, "server.restart");

    let mut fresh = session.start(false);
    assert_eq!(fresh.result("server.stats", json!({})), json!({"enabled": false, "methods": []}));
    session.end(&mut fresh, "server.stop");

    let mut opt_in = session.start(true);
    opt_in.result("server.status", json!({}));
    let snapshot = opt_in.result("server.stats", json!({}));
    assert_eq!(snapshot["enabled"], true);
    assert_eq!(group(&snapshot, "server.status", Value::Null)["calls"], 1);
    session.end(&mut opt_in, "server.restart");
    let mut restarted = session.start(false);
    assert_eq!(restarted.result("server.stats", json!({})), json!({"enabled": false, "methods": []}));
    session.end(&mut restarted, "server.stop");
}
