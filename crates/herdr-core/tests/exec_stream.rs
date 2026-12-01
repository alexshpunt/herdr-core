//! `machine.exec_stream`: a program that keeps running, its stdout delivered as it is
//! written, its stdin fed by the caller, paced by credit both ways, here and across a
//! machine line. The caller is `hc connect`, as Herdr App's. The programs it runs are
//! this very binary (`HC_STREAM_HELPER=<mode>`), so the tests need no other program and
//! run the same everywhere; that is why it has no libtest harness (its header would
//! land in the programs' pipes).

#[path = "exec_stream/options.rs"]
mod options;

use herdr_core::wire;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");

fn main() {
    if let Ok(mode) = std::env::var("HC_STREAM_HELPER") {
        helper(&mode);
    }
    let options = options::parse(std::env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("error: {error}");
        std::process::exit(2);
    });
    let tests: &[(&str, fn())] = &[
        ("harness_selects_tests_with_libtest_options", harness_selects_tests_with_libtest_options),
        ("stdout_arrives_while_the_program_still_runs", stdout_arrives_while_the_program_still_runs),
        ("a_line_round_trip_is_fast", a_line_round_trip_is_fast),
        (
            "a_slow_caller_slows_the_program_without_losing_output",
            a_slow_caller_slows_the_program_without_losing_output,
        ),
        ("a_megabyte_line_goes_both_ways_whole", a_megabyte_line_goes_both_ways_whole),
        ("close_ends_the_program_and_what_it_started", close_ends_the_program_and_what_it_started),
        ("a_dropped_connection_ends_the_program", a_dropped_connection_ends_the_program),
        ("the_end_reports_the_exit_code_and_stderr", the_end_reports_the_exit_code_and_stderr),
        ("a_plain_connection_is_refused", a_plain_connection_is_refused),
        ("the_seventeenth_stream_is_refused", the_seventeenth_stream_is_refused),
        ("a_stream_on_a_machine_is_relayed_both_ways", a_stream_on_a_machine_is_relayed_both_ways),
        ("a_lost_line_ends_a_relayed_stream", a_lost_line_ends_a_relayed_stream),
        #[cfg(unix)]
        (
            "a_machine_without_exec_streams_runs_it_through_its_transport",
            a_machine_without_exec_streams_runs_it_through_its_transport,
        ),
    ];
    let selected: Vec<_> = tests.iter().filter(|(name, _)| options.matches(name)).collect();
    if options.list {
        for (name, _) in selected {
            println!("{name}: test");
        }
        return;
    }
    eprintln!("\nrunning {} tests", selected.len());
    let mut failed = Vec::new();
    for (name, test) in &selected {
        eprint!("test {name} ... ");
        match std::panic::catch_unwind(test) {
            Ok(()) => eprintln!("ok"),
            Err(_) => {
                eprintln!("FAILED");
                failed.push(*name);
            }
        }
    }
    eprintln!(
        "\ntest result: {}. {} passed; {} failed; {} filtered out",
        if failed.is_empty() { "ok" } else { "FAILED" },
        selected.len() - failed.len(),
        failed.len(),
        tests.len() - selected.len()
    );
    if !failed.is_empty() {
        eprintln!("\nfailed: {failed:?}");
        std::process::exit(1);
    }
}

// ---- The programs ---------------------------------------------------------------------

/// What the streams run. `HC_STREAM_FILE` is where `sleep` records its pid.
fn helper(mode: &str) -> ! {
    let mut out = std::io::stdout();
    let mut say = |text: &[u8]| {
        let _ = out.write_all(text);
        let _ = out.flush();
    };
    match mode {
        // Every line back at once, until its stdin ends.
        "echo" => {
            let stdin = std::io::stdin();
            let mut line = Vec::new();
            while stdin.lock().read_until(b'\n', &mut line).unwrap_or(0) > 0 {
                say(&line);
                line.clear();
            }
        }
        "slow" => {
            say(b"first\n");
            std::thread::sleep(Duration::from_secs(3));
            say(b"second\n");
        }
        // 3,000,000 bytes in lines, then a file saying it was all written.
        "flood" => {
            let line = [vec![b'x'; 999], b"\n".to_vec()].concat();
            for _ in 0..3000 {
                say(&line);
            }
            let _ = std::fs::write(std::env::var("HC_STREAM_FILE").unwrap(), b"done");
        }
        "fail" => {
            eprint!("oops");
            std::process::exit(7);
        }
        "sleep" => {
            let _ = std::fs::write(std::env::var("HC_STREAM_FILE").unwrap(), std::process::id().to_string());
            say(b"up\n");
            std::thread::sleep(Duration::from_secs(300));
        }
        // Starts a `sleep` of its own, which only the tree's end can reach.
        "tree" => {
            let file = std::env::var("HC_STREAM_FILE").unwrap();
            // Left running on purpose: only the end of the tree can reach it.
            #[allow(clippy::zombie_processes)]
            let _tree = Command::new(std::env::current_exe().unwrap())
                .env("HC_STREAM_HELPER", "sleep")
                .env("HC_STREAM_FILE", format!("{file}.child"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let _ = std::fs::write(&file, std::process::id().to_string());
            say(b"up\n");
            std::thread::sleep(Duration::from_secs(300));
        }
        // The far end of a machine line: a core of another session, over this program's pipes.
        "via" => {
            let (name, root) = std::env::var("HC_STREAM_VIA")
                .unwrap()
                .split_once('|')
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .unwrap();
            let line = std::env::args().next_back().unwrap_or_default();
            if !line.starts_with("sh -c 'p=$(command -v herdr-core)") {
                // Not the line that opens the core there: a program for its shell (no exec streams there).
                let status = Command::new("sh").args(["-c", &line]).status().unwrap();
                std::process::exit(status.code().unwrap_or(1));
            }
            let mut child = session_cmd(&name, Path::new(&root)).arg("connect").spawn().unwrap();
            // So that a test can cut the line.
            let _ = std::fs::write(Path::new(&root).join("via.pid"), child.id().to_string());
            let status = child.wait().unwrap();
            std::process::exit(status.code().unwrap_or(1));
        }
        other => panic!("no program {other}"),
    }
    std::process::exit(0);
}

// ---- Sessions and a client ------------------------------------------------------------

fn session_cmd(name: &str, root: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(root)
        .env("HC_SESSION", name)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("HC_SETTLE_MS", "0")
        .env_remove("HC_STREAM_HELPER")
        .env_remove("HC_STREAM_VIA")
        .env_remove("HC_TERMINAL_ID")
        .env_remove("HC_SOCKET")
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_CLIENT")
        .env_remove("SSH_TTY");
    #[cfg(unix)]
    {
        let _ = std::fs::create_dir_all(root.join("run"));
        cmd.env("HOME", root).env("XDG_RUNTIME_DIR", root.join("run"));
    }
    cmd
}

struct Session {
    name: String,
    root: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl Session {
    fn new() -> Session {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("stream-{}-{n}", std::process::id());
        let root = std::env::temp_dir().join(format!("hc-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Session { name, root, env: Vec::new() }
    }

    fn cmd(&self) -> Command {
        let mut cmd = session_cmd(&self.name, &self.root);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        cmd
    }

    fn out(&self, args: &[&str]) -> Value {
        let out = self.cmd().args(args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// A machine named `rohan`, another session of this core, reached by a command.
    fn with_machine(&mut self) -> Session {
        let rohan = Session::new();
        self.env.push(("HC_STREAM_HELPER", "via".into()));
        self.env.push(("HC_STREAM_VIA", format!("{}|{}", rohan.name, rohan.root.display())));
        // Start explicitly: an implicit start uses the login environment, which lacks the fake transport's settings.
        let started = self.out(&["server", "start"]);
        assert!(started["error"].is_null(), "{started}");
        let via = format!("\"{}\"", std::env::current_exe().unwrap().display());
        let added = self.out(&["machine", "add", "--via", &via, "--name", "rohan"]);
        assert!(added["error"].is_null(), "{added}");
        rohan
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.cmd().args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

type Frame = (u32, u8, Vec<u8>);

/// A framed connection as Herdr App holds one: `hc connect`.
struct Client {
    child: Child,
    input: ChildStdin,
    frames: Receiver<Frame>,
    stash: VecDeque<Frame>,
    next_id: u64,
}

impl Client {
    fn open(s: &Session) -> Client {
        s.out(&["server", "start"]);
        let mut child = s.cmd().arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        writeln!(input, r#"{{"jsonrpc":"2.0","id":0,"method":"hello","params":{{"framed":true}}}}"#).unwrap();
        let mut hello = String::new();
        reader.read_line(&mut hello).unwrap();
        assert!(hello.contains("\"framed\":true"), "{hello}");
        let (tx, frames) = channel();
        std::thread::spawn(move || {
            loop {
                let mut header = [0u8; wire::HEADER];
                if reader.read_exact(&mut header).is_err() {
                    return;
                }
                let (channel, kind, len) = wire::decode_header(&header).unwrap();
                let mut payload = vec![0; len];
                if reader.read_exact(&mut payload).is_err() || tx.send((channel, kind, payload)).is_err() {
                    return;
                }
            }
        });
        Client { child, input, frames, stash: VecDeque::new(), next_id: 1 }
    }

    fn send(&mut self, channel: u32, kind: u8, payload: &[u8]) {
        self.input.write_all(&wire::encode(channel, kind, payload)).unwrap();
        self.input.flush().unwrap();
    }

    fn recv(&mut self, wait: Duration) -> Option<Frame> {
        if let Some(frame) = self.stash.pop_front() {
            return Some(frame);
        }
        match self.frames.recv_timeout(wait) {
            Ok(frame) => Some(frame),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("the connection ended"),
        }
    }

    /// One call on channel 0; frames of streams that come meanwhile wait.
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(0, wire::DATA, request.to_string().as_bytes());
        let mut later = Vec::new();
        let reply = loop {
            let frame = self.frames.recv_timeout(Duration::from_secs(20)).expect("a reply");
            if frame.0 == 0 && frame.1 == wire::DATA {
                let reply: Value = serde_json::from_slice(&frame.2).unwrap();
                if reply["id"] == id {
                    break reply;
                }
            } else {
                later.push(frame);
            }
        };
        for frame in later.into_iter().rev() {
            self.stash.push_front(frame);
        }
        reply
    }

    /// Starts one of the programs (`mode`) here or `on` a machine.
    fn stream(&mut self, s: &Session, mode: &str, on: Option<&str>, file: &str) -> Result<Stream, Value> {
        let exe = std::env::current_exe().unwrap().display().to_string();
        let env = json!({"HC_STREAM_HELPER": mode, "HC_STREAM_FILE": s.file(file).display().to_string()});
        let reply = self.call("machine.exec_stream", json!({"argv": [exe], "on": on, "env": env}));
        match reply["result"]["channel"].as_u64() {
            Some(channel) => Ok(Stream::new(channel as u32)),
            None => Err(reply["error"].clone()),
        }
    }

    fn started(&mut self, s: &Session, mode: &str, on: Option<&str>, file: &str) -> Stream {
        self.stream(s, mode, on, file).unwrap_or_else(|e| panic!("{mode}: {e}"))
    }

    /// Handles one frame of `st` (credit goes back for what came, unless it is not given).
    fn step(&mut self, st: &mut Stream, wait: Duration) -> bool {
        let Some((channel, kind, payload)) = self.recv(wait) else { return false };
        if channel != st.channel {
            return true;
        }
        match kind {
            wire::DATA => {
                st.out.extend_from_slice(&payload);
                if st.credit {
                    self.send(st.channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
                }
            }
            wire::CREDIT => st.window += u32::from_le_bytes(payload[..4].try_into().unwrap()) as usize,
            wire::CLOSE => st.closed = Some(serde_json::from_slice(&payload).unwrap_or(Value::Null)),
            _ => {}
        }
        true
    }

    fn until(&mut self, st: &mut Stream, what: &str, done: impl Fn(&Stream) -> bool) {
        let start = Instant::now();
        while !done(st) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out waiting for {what}; got {} bytes",
                st.out.len()
            );
            self.step(st, Duration::from_millis(20));
        }
    }

    /// Sends to its stdin as credit allows.
    fn write(&mut self, st: &mut Stream, bytes: &[u8]) {
        for chunk in bytes.chunks(16 << 10) {
            self.until(st, "stdin credit", |st| st.window >= chunk.len());
            st.window -= chunk.len();
            self.send(st.channel, wire::DATA, chunk);
        }
    }

    fn close(&mut self, st: &mut Stream) -> Value {
        self.send(st.channel, wire::CLOSE, &[]);
        self.until(st, "its end", |st| st.closed.is_some());
        st.closed.clone().unwrap()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Stream {
    channel: u32,
    out: Vec<u8>,
    closed: Option<Value>,
    /// What may still be sent to its stdin.
    window: usize,
    /// Credit for its output goes back as it comes.
    credit: bool,
}

impl Stream {
    fn new(channel: u32) -> Stream {
        Stream { channel, out: Vec::new(), closed: None, window: wire::WINDOW, credit: true }
    }
}

fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    return Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    #[cfg(windows)]
    {
        let out =
            Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    }
}

fn pid_in(file: &Path) -> u32 {
    let start = Instant::now();
    loop {
        if let Some(pid) = std::fs::read_to_string(file).ok().and_then(|p| p.trim().parse().ok()) {
            return pid;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no pid in {}", file.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn gone(what: &str, pid: u32) {
    let start = Instant::now();
    while alive(pid) {
        assert!(start.elapsed() < Duration::from_secs(15), "{what} ({pid}) still runs");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---- Tests ----------------------------------------------------------------------------

fn harness_selects_tests_with_libtest_options() {
    let run = |args: &[&str]| {
        let output =
            Command::new(std::env::current_exe().unwrap()).env_remove("HC_STREAM_HELPER").args(args).output().unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap()
    };
    let all = run(&["--list", "--test-threads", "2"]);
    assert!(all.lines().any(|line| line == "a_stream_on_a_machine_is_relayed_both_ways: test"));
    let exact = run(&["--list", "--test-threads=2", "--nocapture", "--exact", "a_plain_connection_is_refused"]);
    assert_eq!(exact.lines().collect::<Vec<_>>(), ["a_plain_connection_is_refused: test"]);
    assert!(run(&["--list", "--exact", "a_plain_connection"]).is_empty());
}

fn stdout_arrives_while_the_program_still_runs() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "slow", None, "f");
    let start = Instant::now();
    c.until(&mut st, "the first line", |st| st.out.starts_with(b"first\n"));
    assert!(start.elapsed() < Duration::from_millis(2500), "it came before the program ended: {:?}", start.elapsed());
    assert!(st.closed.is_none());
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.out, b"first\nsecond\n");
    assert_eq!(st.closed.unwrap(), json!({"code": 0, "signal": null, "stderr": ""}));
}

/// Prints the numbers of a round trip: a line to its stdin and back to the caller.
fn round_trips(c: &mut Client, st: &mut Stream, n: usize) -> Vec<Duration> {
    let mut times = Vec::new();
    for i in 0..n {
        let line = format!("ping {i}\n");
        let start = Instant::now();
        c.write(st, line.as_bytes());
        let want = st.out.len() + line.len();
        c.until(st, "the echo", |st| st.out.len() >= want);
        times.push(start.elapsed());
    }
    times
}

fn report(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |p: f64| times[((times.len() as f64 * p) as usize).min(times.len() - 1)];
    eprintln!("[{what}: p50 {:?} p95 {:?} max {:?}] ", at(0.5), at(0.95), times[times.len() - 1]);
    // A shared runner is slow; the real numbers are in the line above.
    assert!(at(0.95) < Duration::from_millis(100), "p95 {:?}", at(0.95));
}

fn a_line_round_trip_is_fast() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "echo", None, "f");
    round_trips(&mut c, &mut st, 20);
    let times = round_trips(&mut c, &mut st, 300);
    report("here", times);
    // Closing its stdin ends it, with its exit code.
    c.send(st.channel, wire::DATA, &[]);
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.closed.unwrap()["code"], 0);
}

fn a_slow_caller_slows_the_program_without_losing_output() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "flood", None, "done");
    st.credit = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1500) {
        c.step(&mut st, Duration::from_millis(20));
    }
    assert!(st.out.len() <= wire::WINDOW, "no more than the credit came: {}", st.out.len());
    assert!(st.out.len() >= wire::WINDOW / 2, "it flows up to the credit: {}", st.out.len());
    assert!(!s.file("done").exists(), "the program waits for the caller");
    // Credit lets it go on, to the end, every byte there.
    c.send(st.channel, wire::CREDIT, &(st.out.len() as u32).to_le_bytes());
    st.credit = true;
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.out.len(), 3_000_000);
    assert!(st.out.chunks(1000).all(|l| l[..999].iter().all(|b| *b == b'x') && l[999] == b'\n'), "whole and in order");
    assert!(s.file("done").exists());
    assert_eq!(st.closed.unwrap()["code"], 0);
}

fn a_megabyte_line_goes_both_ways_whole() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "echo", None, "f");
    let line: Vec<u8> = (0..(1 << 20) - 1).map(|i| b'a' + (i % 26) as u8).chain(*b"\n").collect();
    let start = Instant::now();
    c.write(&mut st, &line);
    c.until(&mut st, "the line back", |st| st.out.len() >= line.len());
    eprintln!("[1 MB line there and back: {:?}]", start.elapsed());
    assert!(st.out == line);
}

fn close_ends_the_program_and_what_it_started() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "tree", None, "pid");
    let (parent, child) = (pid_in(&s.file("pid")), pid_in(&s.file("pid.child")));
    assert!(alive(parent) && alive(child));
    c.close(&mut st);
    gone("the program", parent);
    gone("what it started", child);
}

fn a_dropped_connection_ends_the_program() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let _st = c.started(&s, "tree", None, "pid");
    let (parent, child) = (pid_in(&s.file("pid")), pid_in(&s.file("pid.child")));
    drop(c);
    gone("the program", parent);
    gone("what it started", child);
}

fn the_end_reports_the_exit_code_and_stderr() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "fail", None, "f");
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.closed.unwrap(), json!({"code": 7, "signal": null, "stderr": "oops"}));
    let reply = c.call("machine.exec_stream", json!({"argv": ["no-such-program-here"]}));
    assert_eq!(reply["error"]["data"]["kind"], "spawn_failed", "{reply}");
}

fn a_plain_connection_is_refused() {
    let s = Session::new();
    s.out(&["server", "start"]);
    let mut child = s.cmd().arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":1,"method":"machine.exec_stream","params":{{"argv":["x"]}}}}"#).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"]["data"]["kind"], "needs_framed", "{line}");
}

fn the_seventeenth_stream_is_refused() {
    let s = Session::new();
    let mut c = Client::open(&s);
    let mut streams: Vec<Stream> = (0..16).map(|i| c.started(&s, "sleep", None, &format!("p{i}"))).collect();
    let refused = c.stream(&s, "sleep", None, "p16").err().expect("refused");
    assert_eq!(refused["data"]["kind"], "unavailable", "{refused}");
    // A place comes back when one ends.
    let mut first = streams.remove(0);
    c.close(&mut first);
    let start = Instant::now();
    loop {
        match c.stream(&s, "sleep", None, "p17") {
            Ok(_) => break,
            Err(e) => assert!(start.elapsed() < Duration::from_secs(15), "{e}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn a_stream_on_a_machine_is_relayed_both_ways() {
    let mut s = Session::new();
    let _rohan = s.with_machine();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "echo", Some("rohan"), "f");
    round_trips(&mut c, &mut st, 20);
    let times = round_trips(&mut c, &mut st, 200);
    report("through a machine line", times);
    // Credit reaches the program there, in both directions: a big line goes there and back.
    let line: Vec<u8> = (0..(1 << 20) - 1).map(|i| b'a' + (i % 26) as u8).chain(*b"\n").collect();
    let before = st.out.len();
    c.write(&mut st, &line);
    c.until(&mut st, "the line back", |st| st.out.len() >= before + line.len());
    assert!(st.out[before..] == line[..]);
    c.send(st.channel, wire::DATA, &[]);
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.closed.take().unwrap()["code"], 0);

    // A slow caller slows it there too.
    let mut flood = c.started(&s, "flood", Some("rohan"), "done");
    flood.credit = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1500) {
        c.step(&mut flood, Duration::from_millis(20));
    }
    assert!(flood.out.len() <= wire::WINDOW, "{}", flood.out.len());
    assert!(!s.file("done").exists(), "the program there waits for the caller");
    c.send(flood.channel, wire::CREDIT, &(flood.out.len() as u32).to_le_bytes());
    flood.credit = true;
    c.until(&mut flood, "its end", |st| st.closed.is_some());
    assert_eq!(flood.out.len(), 3_000_000);

    // Closing it ends what it started there; so does going away.
    let mut tree = c.started(&s, "tree", Some("rohan"), "pid");
    let (parent, child) = (pid_in(&s.file("pid")), pid_in(&s.file("pid.child")));
    c.close(&mut tree);
    gone("the program there", parent);
    gone("what it started there", child);
    let _kept = c.started(&s, "tree", Some("rohan"), "pid2");
    let (parent, child) = (pid_in(&s.file("pid2")), pid_in(&s.file("pid2.child")));
    drop(c);
    gone("the program there", parent);
    gone("what it started there", child);
}

fn a_lost_line_ends_a_relayed_stream() {
    let mut s = Session::new();
    let rohan = s.with_machine();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "sleep", Some("rohan"), "pid");
    let pid = pid_in(&s.file("pid"));
    // The line drops (what carries it dies): the stream ends, saying so; what ran there ends too.
    let carrier = pid_in(&rohan.file("via.pid"));
    #[cfg(unix)]
    let _ = Command::new("kill").args(["-9", &carrier.to_string()]).status();
    #[cfg(windows)]
    let _ = Command::new("taskkill").args(["/F", "/PID", &carrier.to_string()]).output();
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.closed.take().unwrap(), json!({"code": null, "signal": null, "stderr": "", "lost": true}));
    gone("the program there", pid);

    // A machine whose core stops ends the stream it runs, and says that it stopped.
    let _ = std::fs::remove_file(s.file("pid"));
    let mut again = c.started(&s, "sleep", Some("rohan"), "pid");
    let pid = pid_in(&s.file("pid"));
    rohan.out(&["server", "stop"]);
    c.until(&mut again, "its end", |st| st.closed.is_some());
    let reason = again.closed.unwrap();
    assert!(reason["stopped"] == true || reason["lost"] == true, "{reason}");
    gone("the program there", pid);
}

/// The machine's core has no exec streams (forced here): this core runs the program through the
/// way in there (its shell line), with the same stream contract.
#[cfg(unix)]
fn a_machine_without_exec_streams_runs_it_through_its_transport() {
    let mut s = Session::new();
    s.env.push(("HC_EXEC_STREAM_VIA_TRANSPORT", "1".into()));
    let _rohan = s.with_machine();
    let mut c = Client::open(&s);
    let mut st = c.started(&s, "echo", Some("rohan"), "f");
    let times = round_trips(&mut c, &mut st, 100);
    report("through the transport", times);
    let line: Vec<u8> = (0..(1 << 20) - 1).map(|i| b'a' + (i % 26) as u8).chain(*b"\n").collect();
    let before = st.out.len();
    c.write(&mut st, &line);
    c.until(&mut st, "the line back", |st| st.out.len() >= before + line.len());
    assert!(st.out[before..] == line[..]);
    c.send(st.channel, wire::DATA, &[]);
    c.until(&mut st, "its end", |st| st.closed.is_some());
    assert_eq!(st.closed.take().unwrap()["code"], 0);

    let mut failing = c.started(&s, "fail", Some("rohan"), "f");
    c.until(&mut failing, "its end", |st| st.closed.is_some());
    let reason = failing.closed.unwrap();
    assert_eq!((reason["code"].clone(), reason["stderr"].clone()), (json!(7), json!("oops")), "{reason}");

    // Closing it ends what it started there.
    let mut tree = c.started(&s, "tree", Some("rohan"), "pid");
    let (parent, child) = (pid_in(&s.file("pid")), pid_in(&s.file("pid.child")));
    c.close(&mut tree);
    gone("the program there", parent);
    gone("what it started there", child);
}
