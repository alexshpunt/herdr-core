//! Control the live holder's exit policy, then persist its acknowledged record.

use super::{Ctx, Public, record, resolve};
use crate::exit_fallback::Record;
use crate::holder_proto::FallbackAction;
use crate::rpc::RpcError;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};

#[derive(Deserialize, JsonSchema)]
pub(super) struct Params {
    terminal: String,
    /// Shell policy to arm, null to disarm, absent to sample the live root's cwd.
    #[serde(default, deserialize_with = "present")]
    #[schemars(with = "Option<Record>")]
    exit_fallback: Option<Option<Record>>,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Record>>, D::Error> {
    Option::deserialize(d).map(Some)
}

pub(super) async fn terminal_exit_fallback(core: Ctx<'_>, p: Params) -> Result<Public, RpcError> {
    if !crate::platform::EXIT_FALLBACK_SUPPORTED {
        return Err(RpcError::new("unsupported", "exit fallback needs a Linux holder", ""));
    }
    let id = resolve(core, &p.terminal)?;
    let base = if p.exit_fallback.as_ref().is_some_and(Option::is_some) {
        Some(crate::platform::program_env().await)
    } else {
        None
    };
    let reply = {
        let mut st = core.lock();
        super::not_stopping(&st)?;
        let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
        t.check_program()?;
        if !t.is_live() || !t.keep || t.sleeping || st.killing.contains(&id) {
            return Err(RpcError::invalid_params("exit fallback needs a live kept root"));
        }
        let pid =
            t.pid.ok_or_else(|| RpcError::new("unavailable", "no live root", "retry once the terminal starts"))?;
        let action = match p.exit_fallback {
            Some(Some(record)) => {
                record.validate(t.keep)?;
                let delay = if t.recovering {
                    core.settings().stable_after_ms().saturating_sub(
                        t.program_started_ms.map_or(0, |at| crate::runtime::now_ms().saturating_sub(at)),
                    )
                } else {
                    0
                };
                FallbackAction::Set(Some(record.plan(core, id, base.expect("arm uses base env"), t, delay)))
            }
            Some(None) => FallbackAction::Set(None),
            None => FallbackAction::Refresh,
        };
        st.request_fallback(id, pid, action)?
    };
    crate::runtime::await_fallback(reply).await?;
    core.flush_saved().await?;
    record(core, id).map(Public)
}
