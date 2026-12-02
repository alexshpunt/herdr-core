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
    fn new(purpose: &str) -> Self {
        let name = format!("stats-{purpose}-{}", std::process::id());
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
            .env("HC_HEARTBEAT_MS", "60000")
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
                let (channel, kind, payload) = self.frame();
                if (channel, kind) == (0, wire::DATA) {
                    break payload;
                }
            }
        } else {
            writeln!(self.stream.get_mut(), "{request}").unwrap();
            let mut line = self.plain_line();
            line.pop();
            line
        };
        let reply: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(reply["id"], "β", "{reply}");
        (reply, request.len(), payload.len())
    }

    fn frame(&mut self) -> (u32, u8, Vec<u8>) {
        let mut header = [0; wire::HEADER];
        self.stream.read_exact(&mut header).unwrap();
        let (channel, kind, len) = wire::decode_header(&header).unwrap();
        let mut payload = vec![0; len];
        self.stream.read_exact(&mut payload).unwrap();
        (channel, kind, payload)
    }

    fn plain_line(&mut self) -> Vec<u8> {
        let mut line = Vec::new();
        assert_ne!(self.stream.read_until(b'\n', &mut line).unwrap(), 0);
        line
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

fn assert_empty(snapshot: &Value, enabled: bool) {
    assert_eq!(snapshot["enabled"], enabled);
    assert_eq!(snapshot["methods"], json!([]));
    assert_eq!(snapshot["traffic"], json!({"events": [], "terminal_output": []}));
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
    let mut session = Session::new("rpc");
    let mut plain = session.start(false);
    let mut peer = session.connect();
    peer.peer();
    let pid = plain.result("server.status", json!({}))["pid"].clone();
    assert_empty(&plain.result("server.stats", json!({})), false);

    #[cfg(unix)]
    let argv = ["sh", "-c", "exec sleep 60"];
    #[cfg(windows)]
    let argv = ["cmd.exe", "/d", "/c", "ping -n 60 127.0.0.1"];
    let started = plain.result("terminal.run", json!({"argv": argv}));
    let address = started["address"].as_str().unwrap();
    let terminal_before = plain.result("terminal.get", json!({"terminal": address}));
    assert_eq!(terminal_before["state"], "live");

    assert_empty(&plain.result("server.stats", json!({"enable": true})), true);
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
    assert_empty(&reset, true);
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
    assert_empty(&fresh.result("server.stats", json!({})), false);
    session.end(&mut fresh, "server.stop");

    let mut opt_in = session.start(true);
    opt_in.result("server.status", json!({}));
    let snapshot = opt_in.result("server.stats", json!({}));
    assert_eq!(snapshot["enabled"], true);
    assert_eq!(group(&snapshot, "server.status", Value::Null)["calls"], 1);
    session.end(&mut opt_in, "server.restart");
    let mut restarted = session.start(false);
    assert_empty(&restarted.result("server.stats", json!({})), false);
    session.end(&mut restarted, "server.stop");
}

#[test]
fn outgoing_traffic_counts_socket_fanout_and_viewer_output_in_the_same_window() {
    let mut session = Session::new("traffic");
    let mut rpc = session.start(false);
    let mut plain = session.connect();
    let mut peer = session.connect();
    peer.peer();
    let filter = json!({"docs": ["stats.traffic"]});
    plain.result("events.subscribe", filter.clone());
    let events = peer.result("events.subscribe", filter)["channel"].as_u64().unwrap() as u32;

    assert_empty(&rpc.result("server.stats", json!({"enable": true})), true);
    rpc.result("doc.set", json!({"name": "stats.traffic", "value": "α", "version": 0}));
    let plain_line = plain.plain_line();
    let (channel, kind, peer_line) = peer.frame();
    assert_eq!((channel, kind), (events, wire::DATA));
    assert_eq!(plain_line, peer_line);
    assert_eq!(serde_json::from_slice::<Value>(&plain_line).unwrap()["params"]["type"], "doc");

    #[cfg(unix)]
    let argv = ["sh", "-c", "exec sleep 60"];
    #[cfg(windows)]
    let argv = ["cmd.exe", "/d", "/c", "ping -n 60 127.0.0.1"];
    let terminal = rpc.result("terminal.run", json!({"argv": argv}))["address"].clone();
    let viewer = peer.result("terminal.attach", json!({"terminal": terminal, "observe": true, "cols": 80, "rows": 24}));
    let (channel, kind, paint) = peer.frame();
    assert_eq!((channel, kind), (viewer["channel"].as_u64().unwrap() as u32, wire::DATA));
    assert!(!paint.is_empty());

    let frozen = rpc.result("server.stats", json!({"enable": false}));
    let bytes = plain_line.len() - 1;
    assert_eq!(
        frozen["traffic"]["events"],
        json!([{
            "kind": "doc", "count": 2, "bytes": bytes * 2,
            "subscribers": [
                {"subscriber": format!("pid:{}", std::process::id()), "count": 1, "bytes": bytes},
                {"subscriber": "route:review-box", "count": 1, "bytes": bytes},
            ]
        }])
    );
    let streams = frozen["traffic"]["terminal_output"].as_array().unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0]["terminal"], terminal);
    assert!(streams[0]["count"].as_u64().unwrap() >= 1);
    assert!(streams[0]["bytes"].as_u64().unwrap() >= paint.len() as u64);

    rpc.result("doc.set", json!({"name": "stats.traffic", "value": "disabled", "version": 1}));
    assert_ne!(plain.plain_line(), plain_line, "counting off must not stop delivery");
    assert_eq!(rpc.result("server.stats", json!({})), frozen);
    assert_empty(&rpc.result("server.stats", json!({"reset": true})), false);
    session.end(&mut rpc, "server.stop");
}
