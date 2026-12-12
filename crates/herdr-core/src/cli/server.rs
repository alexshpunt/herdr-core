//! `hc server …`: starting, stopping and restarting the core.

use super::*;
/// Request a planned restart, preparing a desktop-session successor first when
/// a Windows SSH caller cannot safely start one itself.
pub(super) fn restart_existing(
    paths: &Paths,
    stream: &crate::platform::Stream,
    params: serde_json::Value,
    installed: &std::path::Path,
) -> Result<Option<serde_json::Value>, RpcError> {
    let handoff = if crate::platform::needs_restart_waiter() {
        let before = client::call(stream, "server.status", json!({}))?;
        let waiter = crate::platform::start_restart_waiter(&before, installed)?.ok_or_else(|| {
            RpcError::new("unavailable", "the interactive restart waiter was not prepared", "retry the restart")
        })?;
        Some((waiter, before))
    } else {
        None
    };
    if let Err(error) = client::call(stream, "server.restart", params) {
        // Transport failures are reported as unavailable; the RPC may have
        // been accepted in that case, so leave the successor armed.
        if error.kind != "unavailable"
            && let Some((waiter, _)) = &handoff
        {
            let _ = waiter.cancel();
        }
        return Err(error);
    }
    wait_closed(stream);
    if let Some((_, before)) = handoff {
        return wait_for_restarted(paths, &before).map(Some);
    }
    Ok(None)
}

pub(super) fn wait_for_restarted(paths: &Paths, before: &serde_json::Value) -> Result<serde_json::Value, RpcError> {
    let old_pid = before["pid"].as_u64().ok_or_else(|| RpcError::internal("core status has no PID"))?;
    let old_id = before["core"]["id"].as_str().ok_or_else(|| RpcError::internal("core status has no identity"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if let Ok(Some(stream)) = client::connect_existing_checked(paths)
            && let Ok(status) = client::call(&stream, "server.status", json!({}))
        {
            if status["core"]["id"].as_str() != Some(old_id) {
                return Err(RpcError::new(
                    "unavailable",
                    "a different core answered after restart",
                    "check the selected session",
                ));
            }
            if status["pid"].as_u64().is_some_and(|pid| pid != old_pid) {
                return Ok(status);
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(RpcError::new(
                "unavailable",
                "the restarted core did not answer in time",
                "check the interactive Windows session; do not retry an update until its outcome is known",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[derive(Subcommand)]
pub(super) enum ServerCmd {
    /// Start a stopped core using this shell's environment.
    Start,
    Stop,
    Status,
    /// Restart the core with its existing environment. Running programs stay alive.
    ///
    /// If the core is stopped, it starts with the platform's default environment.
    /// Use --fresh to take this shell's environment.
    Restart {
        /// Take this shell's environment for new terminals; run from a terminal outside Herdr.
        #[arg(long)]
        fresh: bool,
    },
}

pub(super) fn restart(paths: &Paths, fresh: bool) -> Result<(), RpcError> {
    if fresh && std::env::var_os("HC_TERMINAL_ID").is_some() {
        eprintln!(
            "hc: this shell carries Herdr's environment; run --fresh from a terminal outside Herdr or unset unwanted variables first"
        );
    }
    let environment: std::collections::BTreeMap<_, _> =
        crate::platform::utf8_vars().filter(|(k, _)| !k.starts_with('=')).collect();
    let Some(stream) = client::connect_existing_checked(paths)? else {
        if fresh {
            crate::restart::prepare_start(paths, environment).map_err(|e| {
                RpcError::new("unavailable", e.to_string(), "retry hc server restart --fresh once the core is running")
            })?;
        }
        return Ok(());
    };
    let params = if fresh {
        let hello = client::call(&stream, "hello", json!({}))?;
        if !hello["features"].as_array().is_some_and(|f| f.contains(&json!("restart_environment"))) {
            return Err(RpcError::new(
                "refused",
                "--fresh needs a newer running core",
                "run hc update, then retry hc server restart --fresh",
            ));
        }
        json!({"environment": environment})
    } else {
        json!({})
    };
    let exe = std::env::current_exe().map_err(|error| RpcError::internal(error.to_string()))?;
    restart_existing(paths, &stream, params, &exe)?;
    Ok(())
}

/// Stops the core and returns once it has exited (its connection closes).
pub(super) fn stop(paths: &Paths) -> Result<Out, RpcError> {
    let Some(stream) = client::connect_existing_checked(paths)? else {
        crate::restart::discard_if_stopped(paths);
        return Ok(Out { json: json!({"stopped": false}), human: "no core running".into() });
    };
    let r = client::call(&stream, "server.stop", json!({}))?;
    wait_closed(&stream);
    Ok(Out { json: r, human: "core stopped".into() })
}

/// The core closes every connection when its process exits.
pub(super) fn wait_closed(stream: &crate::platform::Stream) {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok();
    let _ = (&*stream).read_to_end(&mut Vec::new());
}
