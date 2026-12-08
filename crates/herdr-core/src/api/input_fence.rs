//! Ordered input reservation for a kept program that replaces its image in place.
use super::{Ctx, Empty, resolve};
use crate::holder_proto::{FALLBACK_CONTROL, FallbackAction, FallbackControl, json_frame};
use crate::rpc::RpcError;
use crate::runtime::State;
use crate::terminals::InputFence;
use schemars::JsonSchema;
use serde::Deserialize;
use std::time::Duration;
use tokio::time::Instant;

const PREPARE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Deserialize, JsonSchema)]
pub(super) struct Params {
    terminal: String,
    pid: u32,
    scope: String,
    operation: Operation,
    nonce: String,
    /// Set on commit, not prepare: a rejected handoff leaves the prior recovery policy alone.
    recover: Option<Vec<String>>,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Prepare,
    Commit,
    Cancel,
    Ready,
}

fn pending(st: &State, id: u32) -> Option<&str> {
    let (nonce, until) = st.gates.get(&id)?.fence.as_ref()?;
    (Instant::now() < *until).then_some(nonce.as_str())
}

fn input_busy() -> RpcError {
    RpcError::new("unavailable", "Pi is changing the terminal input owner", "nothing was typed; retry after the switch")
}

impl State {
    pub(crate) fn check_input_fence(&self, id: u32) -> Result<(), RpcError> {
        if self.reg.terminals.get(&id).is_some_and(|t| t.input_fence.is_some()) || pending(self, id).is_some() {
            return Err(input_busy());
        }
        Ok(())
    }
}

pub(super) async fn terminal_input_fence(core: Ctx<'_>, p: Params) -> Result<Empty, RpcError> {
    if !cfg!(target_os = "linux") || core.conn.is_some_and(|conn| conn.peer_name.get().is_some()) {
        return Err(RpcError::invalid_params("only a local Linux terminal can reserve its input"));
    }
    if p.nonce.len() != 32 || !p.nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::invalid_params("invalid input fence nonce"));
    }
    let id = resolve(core, &p.terminal)?;
    let mut fallback_ack = None;
    let saved = {
        let mut st = core.lock();
        let t = st.reg.terminals.get(&id).expect("resolved terminal");
        if t.pid != Some(p.pid) || t.scope.as_deref() != Some(&p.scope) || t.check_program().is_err() || !t.keep {
            return Err(RpcError::invalid_params("the process does not own this kept terminal"));
        }
        match p.operation {
            Operation::Prepare => {
                st.check_input_fence(id)?;
                let link = st.link(id).ok_or_else(input_busy)?;
                if st.viewers.get(&id).is_some_and(|vs| vs.iter().any(|v| !v.observe && !v.input_rejections)) {
                    return Err(RpcError::new(
                        "unavailable",
                        "a terminal viewer cannot report rejected input",
                        "close the older viewer before switching",
                    ));
                }
                if st.gates.get(&id).is_some_and(|gate| !gate.can_fence()) || st.stitching.contains(&id) {
                    return Err(input_busy());
                }
                if link.exit_fallback {
                    let pause = FallbackControl {
                        request: None,
                        pid: p.pid,
                        action: FallbackAction::Pause(Some(PREPARE_TIMEOUT.as_millis() as u64)),
                    };
                    link.send(&json_frame(FALLBACK_CONTROL, id, &pause));
                }
                // This write uses the same ordered holder link as every viewer key and queued send.
                link.input(id, format!("\x1b]7578;{}\x07", p.nonce).as_bytes());
                let until = Instant::now() + PREPARE_TIMEOUT;
                st.gates.entry(id).or_default().fence = Some((p.nonce, until));
                let wake = core.core.clone();
                tokio::spawn(async move {
                    tokio::time::sleep_until(until).await;
                    wake.changed.notify_waiters();
                });
                false
            }
            Operation::Commit => {
                if pending(&st, id) != Some(&p.nonce) || t.input_fence.is_some() {
                    return Err(RpcError::new(
                        "unavailable",
                        "terminal input changed during the switch",
                        "the previous Pi remains active",
                    ));
                }
                let recover = p
                    .recover
                    .filter(|argv| !argv.is_empty())
                    .ok_or_else(|| RpcError::invalid_params("missing recovery command"))?;
                if st.link(id).is_some_and(|link| link.exit_fallback) {
                    fallback_ack = Some(st.request_fallback(id, p.pid, FallbackAction::Pause(None))?);
                }
                let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
                let previous_recover = t.recover_argv().cloned();
                t.input_fence = Some(InputFence { nonce: p.nonce, previous_recover });
                if t.arm_recovery_command(recover) {
                    core.recovery_armed(&mut st, id);
                }
                st.gates.get_mut(&id).expect("prepared terminal").fence = None;
                core.save(&st);
                true
            }
            Operation::Cancel | Operation::Ready => {
                let committed = t.input_fence.as_ref().is_some_and(|fence| fence.nonce == p.nonce);
                if pending(&st, id) == Some(&p.nonce) && matches!(p.operation, Operation::Cancel) {
                    st.gates.get_mut(&id).expect("prepared terminal").fence = None;
                    st.control_fallback(id, p.pid, FallbackAction::Unpause);
                    core.changed.notify_waiters();
                }
                if committed {
                    if st.link(id).is_some_and(|link| link.exit_fallback) {
                        fallback_ack = Some(st.request_fallback(id, p.pid, FallbackAction::Unpause)?);
                    }
                    let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
                    let fence = t.input_fence.take().expect("committed fence");
                    if matches!(p.operation, Operation::Cancel) {
                        if let Some(command) = fence.previous_recover {
                            if t.arm_recovery_command(command) {
                                core.recovery_armed(&mut st, id);
                            }
                        } else if t.clear_recovery() {
                            core.recovery_cleared(&mut st, id, "forgotten");
                        }
                    } else {
                        // A recovered Pi is a normal kept program, not a one-shot launcher.
                        t.recovering = false;
                    }
                    core.save(&st);
                    core.changed.notify_waiters();
                    true
                } else {
                    false
                }
            }
        }
    };
    if saved {
        core.flush_saved().await?;
    }
    if let Some(reply) = fallback_ack {
        crate::runtime::await_fallback(reply).await?;
    }
    Ok(Empty {})
}
