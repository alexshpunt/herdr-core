//! Apply holder-owned replacement to the public record without closing the PTY's streams.

use super::*;
use crate::exit_fallback::{Record, Started};
use crate::holder_proto::{FallbackAction, FallbackControl, FallbackReply, FallbackStarted};
use crate::rpc::RpcError;
use serde_json::json;

type Ack = Result<(), String>;

pub(super) struct Pending {
    id: u32,
    pid: u32,
    instance: String,
    record: Option<Option<Record>>,
    tx: oneshot::Sender<Ack>,
}

pub(crate) async fn await_fallback(reply: oneshot::Receiver<Ack>) -> Result<(), RpcError> {
    match tokio::time::timeout(Duration::from_secs(5), reply).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(error))) => {
            Err(RpcError::new("unavailable", error, "read the terminal and retry if it is still live"))
        }
        _ => Err(RpcError::new(
            "unavailable",
            "the holder did not confirm exit fallback",
            "read the terminal before retrying",
        )),
    }
}

impl State {
    pub(crate) fn request_fallback(
        &mut self,
        id: u32,
        pid: u32,
        action: FallbackAction,
    ) -> Result<oneshot::Receiver<Ack>, RpcError> {
        let link = self.link(id).ok_or_else(|| RpcError::new("unavailable", "the holder disconnected", ""))?;
        if !link.exit_fallback || (matches!(action, FallbackAction::Ready) && !link.exit_fallback_ready) {
            return Err(RpcError::new(
                "unsupported",
                "this terminal belongs to an older holder",
                "start a new terminal",
            ));
        }
        if matches!(action, FallbackAction::Ready) && self.reg.terminals[&id].exit_fallback.is_none() {
            return Err(RpcError::invalid_params("no exit fallback is armed"));
        }
        let instance = link.instance.clone();
        let request = platform::random_hex();
        let record = match &action {
            FallbackAction::Set(plan) => Some(plan.as_ref().map(|plan| plan.record.clone())),
            _ => None,
        };
        let (tx, rx) = oneshot::channel();
        link.send(&proto::json_frame(
            proto::FALLBACK_CONTROL,
            id,
            &FallbackControl { request: Some(request.clone()), pid, action },
        ));
        self.fallback_requests.insert(request, Pending { id, pid, instance, record, tx });
        Ok(rx)
    }

    pub(crate) fn control_fallback(&self, id: u32, pid: u32, action: FallbackAction) {
        if let Some(link) = self.link(id).filter(|link| link.exit_fallback) {
            link.send(&proto::json_frame(proto::FALLBACK_CONTROL, id, &FallbackControl { request: None, pid, action }));
        }
    }

    pub(super) fn drop_fallback_requests(&mut self, instance: &str) {
        self.fallback_requests.retain(|_, pending| pending.instance != instance);
    }
}

impl Core {
    pub(super) fn fallback_reply(&self, st: &mut State, id: u32, instance: &str, reply: FallbackReply) {
        let Some(pending) = st.fallback_requests.remove(&reply.request) else { return };
        let outcome = if let Some(error) = reply.error {
            Err(error)
        } else if pending.id != id
            || pending.instance != instance
            || !st.reg.terminals.get(&id).is_some_and(|t| t.keep && t.pid == Some(pending.pid))
        {
            Err("the kept root changed".into())
        } else {
            if let Some(record) = pending.record {
                st.reg.terminals.get_mut(&id).expect("acknowledged root").exit_fallback = record.clone();
                self.emit(st, "exit_fallback", id, json!({"exit_fallback": record}));
                self.save(st);
            }
            if let Some(at) = reply.ready_ms
                && self.recovery_stable(st, id, at)
            {
                self.save(st);
            }
            Ok(())
        };
        let _ = pending.tx.send(outcome);
    }

    /// May arrive live or in Welcome if the core was away at the switch.
    pub(super) fn fallback_started(&self, st: &mut State, id: u32, instance: &str, started: &FallbackStarted) -> bool {
        let stopping = st.killing.contains(&id) || st.stopping;
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.is_live() && t.holder.as_deref() == Some(instance))
        else {
            return false;
        };
        if stopping || t.sleeping {
            // The exit raced an explicit operation. Keep its old recovery and wake policy.
            t.pid = Some(started.pid);
            return true;
        }
        // The holder keeps the switch in its welcome. Don't reapply it on Core restart.
        if t.pid == Some(started.pid) {
            st.control_fallback(id, started.pid, FallbackAction::AcceptInput);
            return false;
        }
        t.pid = Some(started.pid);
        t.reason = None;
        t.exit_code = None;
        t.signal = None;
        t.exit_fallback = None;
        t.exit_fallback_started = Some(Started { previous_pid: started.previous_pid, exit: started.exit });
        t.fallback_epoch += 1;
        t.argv.clone_from(&started.argv);
        t.cwd.clone_from(&started.cwd);
        t.last_cwd = Some(t.cwd.clone());
        t.identity.clone_from(&started.identity);
        t.program_started_ms = Some(now_ms());
        t.activity_ms = now_ms();
        t.recovering = false;
        t.restart_env.clear();
        t.restart_env_replace = false;
        t.foreground = None;
        t.reported = false;
        t.first_task_turn = None;
        t.first_message = None;
        t.template = None;
        t.title.clear();
        // The new root is a login shell, not a participant in the old handoff.
        t.input_fence = None;
        t.full_screen = false;
        t.win32_input = false;
        t.submit = None;
        t.stop = None;
        t.paste_gap_ms = None;
        t.hold = false;
        if let Some(resume) = t.resume.take() {
            crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
        }
        let cleared = t.clear_recovery();
        let change = crate::status::reset(t);
        t.status_ms = None;
        let record = crate::terminals::Public(t.clone());
        // Never feed half of an old program's sequence into the new login shell's stream.
        st.relays.remove(&id);
        st.gates.remove(&id);
        st.stitched.remove(&id);
        st.control_fallback(id, started.pid, FallbackAction::AcceptInput);
        for tx in st.foreground.remove(&id).unwrap_or_default() {
            let _ = tx.send(-1);
        }
        if let Some(s) = st.screens.get_mut(&id) {
            s.set_xtversion(&started.identity);
        }
        self.emit(st, "exit_fallback_started", id, json!({"record": record, "exit": started.exit}));
        if cleared {
            self.recovery_cleared(st, id, "exited");
        }
        self.status_changed(st, id, change);
        self.save(st);
        self.changed.notify_waiters();
        true
    }
}
