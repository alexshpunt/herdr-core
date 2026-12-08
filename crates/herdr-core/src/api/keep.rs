//! `terminal.keep`: keep a live terminal after loss and set, compare-and-set or forget its recovery record.

use super::{Ctx, KeepParams, Public, record, resolve};
use crate::holder_proto as proto;
use crate::rpc::RpcError;
use serde_json::json;

/// `terminal.keep` takes the whole record as `recover: {command, folder?, env?}` (the old argv still works there).
pub(crate) fn compat_params(method: &str, mut params: serde_json::Value) -> serde_json::Value {
    if method == "terminal.keep"
        && let Some(map) = params.as_object_mut()
        && map.get("recover").is_some_and(serde_json::Value::is_object)
        && !map.contains_key("recovery")
        && let Some(record) = map.remove("recover")
    {
        map.insert("recovery".into(), record);
    }
    params
}

pub(super) async fn terminal_keep(core: Ctx<'_>, p: KeepParams) -> Result<Public, RpcError> {
    let id = resolve(core, &p.terminal)?;
    {
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).expect("resolved");
        if !t.is_live() {
            return Err(RpcError::invalid_params("only live terminals can be kept"));
        }
        if p.recover.is_some() && p.recovery.is_some() {
            return Err(RpcError::invalid_params("give recovery or recover, not both"));
        }
        let sets = p.recovery.as_ref().is_some_and(|r| !r.command.is_empty())
            || p.recover.as_ref().is_some_and(|argv| !argv.is_empty());
        if !p.keep && sets {
            return Err(RpcError::invalid_params("a recovery command needs keep"));
        }
        // No record reads as revision 0, so a client that saw none writes with `expect_revision: 0`.
        let current = t.recovery.as_ref().map_or(0, |r| r.revision);
        if let Some(expected) = p.expect_revision.filter(|expected| *expected != current) {
            return Err(RpcError::new(
                "conflict",
                format!("the recovery record is at revision {current}, not {expected}"),
                "read the terminal, then try again with its revision",
            ));
        }
        t.keep = p.keep;
        let (mut armed, mut cleared) = (false, None);
        let disarm = (!p.keep).then_some(t.pid).flatten();
        if !p.keep {
            t.exit_fallback = None;
            cleared = t.clear_recovery().then_some("keep_off");
        } else if let Some(recovery) = p.recovery {
            if recovery.command.is_empty() {
                cleared = t.clear_recovery().then_some("forgotten");
            } else {
                armed = t.arm_recovery(recovery.command, recovery.folder, recovery.env);
            }
        } else if let Some(command) = p.recover {
            if command.is_empty() {
                cleared = t.clear_recovery().then_some("forgotten");
            } else {
                armed = t.arm_recovery_command(command);
            }
        }
        let cleared_fallback = armed && t.exit_fallback_started.take().is_some();
        let lost = (!p.keep && t.holder.is_none()).then(|| t.reason.clone().unwrap_or_else(|| "holder_lost".into()));
        let recover = t.recover_argv().cloned();
        if let Some(pid) = disarm {
            st.control_fallback(id, pid, proto::FallbackAction::Set(None));
        }
        let mut data = json!({"keep": p.keep, "recover": recover});
        if cleared_fallback {
            data["exit_fallback_started"] = serde_json::Value::Null;
        }
        core.emit(&mut st, "keep", id, data);
        if armed {
            core.recovery_armed(&mut st, id);
        }
        if let Some(reason) = cleared {
            core.recovery_cleared(&mut st, id, reason);
        }
        if let Some(reason) = lost {
            core.record_finish(&mut st, id, proto::Exit { code: None, signal: None }, &reason);
            core.changed.notify_waiters();
        }
        core.save(&st);
    }
    let result = record(core, id).map(Public);
    core.flush_saved().await?;
    result
}
