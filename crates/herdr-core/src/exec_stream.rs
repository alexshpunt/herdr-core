//! `machine.exec_stream`: a program that keeps running, as a stream on a framed
//! connection. Its stdout reaches the caller as DATA frames as it is written;
//! the caller's DATA frames reach its stdin (an empty one closes it). Credit
//! paces both ways, so a slow caller slows the program and neither side ever
//! holds more than a window: stdout waits in the pipe, stdin in the caller.
//! It ends with CLOSE and `{code, signal, stderr}` after all stdout was
//! delivered, or when the caller sends CLOSE or its connection ends. Like an
//! exec, everything it started ends with it.

use crate::api::{ExecStreamParams, ExecStreamResult};
use crate::exec::{DRAIN, Slot, Spawned};
use crate::rpc::RpcError;
use crate::runtime::Core;
use crate::wire::{self, Conn};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

/// Output waiting for the caller stops the reading of the program's stdout above this.
const HIGH: usize = 256 << 10;
/// How much of its stderr the end reports.
const STDERR_TAIL: usize = 16 << 10;

/// A running stream, found by its connection and channel.
struct Stream {
    stdin: mpsc::UnboundedSender<Vec<u8>>,
    /// Bytes sent to its stdin and not yet written: never more than a window.
    owed: Arc<AtomicUsize>,
    task: tokio::task::AbortHandle,
}

static STREAMS: Mutex<Option<HashMap<(usize, u32), Stream>>> = Mutex::new(None);

fn with_streams<T>(f: impl FnOnce(&mut HashMap<(usize, u32), Stream>) -> T) -> T {
    f(STREAMS.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new))
}

pub async fn start(
    core: &Arc<Core>,
    conn: &Arc<Conn>,
    p: ExecStreamParams,
    from_afar: bool,
) -> Result<ExecStreamResult, RpcError> {
    if p.argv.is_empty() {
        return Err(RpcError::invalid_params("argv: give the program to run"));
    }
    run_argv(core, conn, &p.argv, p.cwd.as_deref(), &p.env, from_afar).await
}

/// A machine whose core has no exec streams: this core runs the machine's own way in (ssh, or
/// its `via` command) with the program as its remote line, and streams that. The machine needs a
/// POSIX `sh`; what the program wrote to stderr rides the same channel as the transport's own.
pub async fn through_transport(
    core: &Arc<Core>,
    conn: &Arc<Conn>,
    machine: &crate::machines::Machine,
    p: ExecStreamParams,
) -> Result<ExecStreamResult, RpcError> {
    if p.argv.is_empty() {
        return Err(RpcError::invalid_params("argv: give the program to run"));
    }
    let argv = crate::machines::transport_argv(&core.paths, machine.reach(), &transport_line(&p))?;
    run_argv(core, conn, &argv, None, &[], false).await
}

/// The program as a POSIX shell line: its folder, its environment, then `exec`.
fn transport_line(p: &ExecStreamParams) -> String {
    let quote = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    let mut line = String::new();
    if let Some(cwd) = &p.cwd {
        line = format!("cd {} && ", quote(cwd));
    }
    line.push_str("exec ");
    if !p.env.is_empty() {
        line.push_str("env");
        for (k, v) in crate::api::labels(&p.env) {
            line.push_str(&format!(" {}", quote(&format!("{k}={v}"))));
        }
        line.push(' ');
    }
    line.push_str(&p.argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
    line
}

async fn run_argv(
    core: &Arc<Core>,
    conn: &Arc<Conn>,
    argv: &[String],
    cwd: Option<&str>,
    env: &[crate::api::Label],
    from_afar: bool,
) -> Result<ExecStreamResult, RpcError> {
    crate::api::not_stopping(&core.lock())?;
    let slot = Slot::take_stream()?;
    let spawned = crate::exec::spawn(core, argv, cwd, env, from_afar, true, slot).await?;
    let channel = conn.new_channel();
    // Output waits for the reply, which tells the caller its channel.
    conn.with(|out| out.open_paused(channel));
    let (stdin, input) = mpsc::unbounded_channel();
    let owed = Arc::new(AtomicUsize::new(0));
    let (go, wait) = oneshot::channel();
    let task = tokio::spawn(run(core.clone(), conn.clone(), channel, spawned, input, owed.clone(), wait));
    let key = (crate::remote::conn_key(conn), channel);
    with_streams(|streams| streams.insert(key, Stream { stdin, owed, task: task.abort_handle() }));
    // Registered before it may end; and not left behind by a connection that is gone.
    let _ = go.send(());
    if conn.gone.load(Ordering::SeqCst) {
        end(key);
    }
    Ok(ExecStreamResult { channel })
}

/// A frame of the caller for a channel that is one of ours. False: it is not.
pub fn input(conn: &Arc<Conn>, channel: u32, kind: u8, payload: &[u8]) -> bool {
    let key = (crate::remote::conn_key(conn), channel);
    let sent = with_streams(|streams| {
        let stream = streams.get(&key)?;
        Some(match kind {
            wire::DATA => {
                let owed = stream.owed.fetch_add(payload.len(), Ordering::SeqCst) + payload.len();
                owed <= wire::WINDOW && stream.stdin.send(payload.to_vec()).is_ok()
            }
            _ => true,
        })
    });
    match (sent, kind) {
        (None, _) => return false,
        // It sent more than it was credited: it is not keeping the rules, so it ends.
        (Some(false), _) => {
            end(key);
            let reason = json!({"code": null, "signal": null, "stderr": "", "error": "stdin credit exceeded"});
            conn.with(|out| out.close(channel, reason.to_string().as_bytes()));
        }
        (_, wire::CLOSE) => {
            end(key);
            conn.with(|out| out.close(channel, b""));
        }
        (_, wire::CREDIT) if payload.len() == 4 => {
            let n = u32::from_le_bytes(payload.try_into().unwrap()) as usize;
            conn.with(|out| out.credit(channel, n));
        }
        _ => {}
    }
    true
}

/// A connection ended: its streams end.
pub fn conn_gone(conn: &Arc<Conn>) {
    let key = crate::remote::conn_key(conn);
    let ours: Vec<_> = with_streams(|streams| streams.keys().filter(|(c, _)| *c == key).copied().collect());
    ours.into_iter().for_each(end);
}

/// Ends one now: its task goes, and its tree with it.
fn end(key: (usize, u32)) {
    if let Some(stream) = with_streams(|streams| streams.remove(&key)) {
        stream.task.abort();
    }
}

async fn run(
    core: Arc<Core>,
    conn: Arc<Conn>,
    channel: u32,
    spawned: Spawned,
    mut input: mpsc::UnboundedReceiver<Vec<u8>>,
    owed: Arc<AtomicUsize>,
    go: oneshot::Receiver<()>,
) {
    if go.await.is_err() {
        return;
    }
    let Spawned { mut tree, out, err, stdin } = spawned;
    let (ended, ended_rx) = watch::channel(false);
    let main = async {
        let stopped = tokio::select! {
            () = crate::platform::exited(tree.child()) => false,
            () = crate::exec::stopping(&core) => true,
        };
        tree.end().await;
        let _ = ended.send(true);
        (tree.child().wait().await.ok(), stopped)
    };
    let ((status, stopped), (), tail, ()) = tokio::join!(
        main,
        forward(out, &conn, channel, ended_rx.clone()),
        stderr_tail(err, ended_rx.clone()),
        feed(stdin, &mut input, &owed, &conn, channel, ended_rx)
    );
    let mut reason = json!({
        "code": status.and_then(|s| s.code()),
        "signal": status.as_ref().and_then(crate::platform::exit_signal).map(signal_name),
        "stderr": String::from_utf8_lossy(&tail),
    });
    if stopped {
        reason["stopped"] = Value::Bool(true);
    }
    with_streams(|streams| streams.remove(&(crate::remote::conn_key(&conn), channel)));
    conn.with(|out| out.finish(channel, reason.to_string().as_bytes()));
}

/// Its stdout to the caller as it comes, as long as the caller keeps up.
async fn forward(mut out: tokio::process::ChildStdout, conn: &Conn, channel: u32, mut ended: watch::Receiver<bool>) {
    let mut buf = vec![0u8; 64 << 10];
    loop {
        room(conn, channel).await;
        let n = if *ended.borrow() {
            // Everything was ended: what is left is in the pipe, unless something escaped and holds it.
            match tokio::time::timeout(DRAIN, out.read(&mut buf)).await {
                Ok(Ok(n)) => n,
                _ => 0,
            }
        } else {
            tokio::select! {
                n = out.read(&mut buf) => n.unwrap_or(0),
                _ = ended.changed() => continue,
            }
        };
        if n == 0 {
            return;
        }
        conn.with(|o| {
            o.data(channel, &buf[..n]);
        });
    }
}

/// Returns once less than `HIGH` waits in the channel's outbox.
async fn room(conn: &Conn, channel: u32) {
    loop {
        let drained = conn.drained.notified();
        tokio::pin!(drained);
        drained.as_mut().enable();
        if conn.outbox().queued(channel) < HIGH {
            return;
        }
        drained.await;
    }
}

/// The last `STDERR_TAIL` bytes of its stderr; the program never blocks on it.
async fn stderr_tail(mut err: tokio::process::ChildStderr, mut ended: watch::Receiver<bool>) -> Vec<u8> {
    let mut tail: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 16 << 10];
    let give_up = async move {
        let _ = ended.wait_for(|e| *e).await;
        tokio::time::sleep(DRAIN).await;
    };
    tokio::pin!(give_up);
    loop {
        let n = tokio::select! {
            n = err.read(&mut buf) => n.unwrap_or(0),
            _ = &mut give_up => 0,
        };
        if n == 0 {
            return tail;
        }
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > STDERR_TAIL {
            tail.drain(..tail.len() - STDERR_TAIL);
        }
    }
}

/// The caller's bytes to its stdin, each credited back once written. An empty chunk closes it; one
/// it no longer reads is dropped, still credited.
async fn feed(
    stdin: Option<tokio::process::ChildStdin>,
    input: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    owed: &AtomicUsize,
    conn: &Conn,
    channel: u32,
    mut ended: watch::Receiver<bool>,
) {
    let mut stdin = stdin;
    loop {
        let chunk = tokio::select! {
            chunk = input.recv() => chunk,
            _ = ended.wait_for(|e| *e) => return,
        };
        let Some(chunk) = chunk else { return };
        if chunk.is_empty() {
            stdin = None;
            continue;
        }
        if let Some(pipe) = stdin.as_mut() {
            let written = tokio::select! {
                written = async { pipe.write_all(&chunk).await?; pipe.flush().await } => written,
                _ = ended.wait_for(|e| *e) => return,
            };
            if written.is_err() {
                stdin = None;
            }
        }
        owed.fetch_sub(chunk.len(), Ordering::SeqCst);
        conn.with(|out| out.control(wire::encode(channel, wire::CREDIT, &(chunk.len() as u32).to_le_bytes())));
    }
}

fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        3 => "SIGQUIT".into(),
        6 => "SIGABRT".into(),
        9 => "SIGKILL".into(),
        11 => "SIGSEGV".into(),
        13 => "SIGPIPE".into(),
        14 => "SIGALRM".into(),
        15 => "SIGTERM".into(),
        n => format!("signal {n}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_for_a_machine_without_exec_streams_quotes_everything() {
        let p: ExecStreamParams = serde_json::from_value(json!({
            "argv": ["node", "it's here.js", "$HOME; rm -rf /"], "cwd": "/srv/my app", "env": {"A": "b c"}
        }))
        .unwrap();
        assert_eq!(
            transport_line(&p),
            r#"cd '/srv/my app' && exec env 'A=b c' 'node' 'it'\''s here.js' '$HOME; rm -rf /'"#
        );
        let bare: ExecStreamParams = serde_json::from_value(json!({"argv": ["cat"]})).unwrap();
        assert_eq!(transport_line(&bare), "exec 'cat'");
    }
}
