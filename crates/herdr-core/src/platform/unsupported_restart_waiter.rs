//! No interactive Windows restart handoff is needed on this platform.

use crate::rpc::RpcError;
use std::path::Path;

pub(crate) struct RestartWaiter;

impl RestartWaiter {
    pub(crate) fn cancel(&self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn start_restart_waiter(_: &serde_json::Value, _: &Path) -> Result<Option<RestartWaiter>, RpcError> {
    Ok(None)
}

pub(crate) fn restart_waiter_startup() -> Option<i32> {
    None
}
