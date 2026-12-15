//! Forward a call after granting a remote run access to its local parent.

use super::*;

#[cfg(test)]
mod tests;

/// A new grant is shared by concurrent runs until each launch has an outcome.
/// Cancellation or a lost reply may hide a started child, so retain by default.
struct RunGrant<'a> {
    core: &'a Core,
    key: (u32, String),
    keep: bool,
}

impl<'a> RunGrant<'a> {
    fn start(core: &'a Core, m: &Machine, method: &str, params: &Value) -> Option<Self> {
        // An explicit parent is resolved on the destination, not on this core.
        if method != "terminal.run" || params["no_parent"] == true || !params["parent"].is_null() {
            return None;
        }
        let caller = crate::addr::local(params["caller"].as_str()?, &core.info.id, &core.info.name).ok()?;
        let parent = crate::terminals::parse_id(caller)?;
        let key = (parent, m.id.clone());
        let mut st = core.lock();
        let t = st.reg.terminals.get(&parent)?;
        if t.afar.contains(&m.id) && !st.afar_runs.contains_key(&key) {
            return None; // A previous launch already made this grant permanent.
        }
        st.afar_runs.entry(key.clone()).or_default().0 += 1;
        st.reg.terminals.get_mut(&parent)?.afar.insert(m.id.clone());
        core.save(&st);
        Some(Self { core, key, keep: true })
    }

    fn answered(mut self, result: &Result<Value, RpcError>) {
        if let Err(e) = result {
            self.keep = !not_started(e);
        }
    }
}

impl Drop for RunGrant<'_> {
    fn drop(&mut self) {
        let mut st = self.core.lock();
        let Some((pending, keep)) = st.afar_runs.get_mut(&self.key) else { return };
        *keep |= self.keep;
        *pending -= 1;
        if *pending != 0 {
            return;
        }
        let keep = *keep;
        st.afar_runs.remove(&self.key);
        if !keep && let Some(t) = st.reg.terminals.get_mut(&self.key.0) {
            t.afar.remove(&self.key.1);
            self.core.save(&st);
        }
    }
}

/// Only errors that prove no child started permit revoking a new grant.
/// In particular, spawn timeouts and persistence errors can follow a real spawn.
fn not_started(e: &RpcError) -> bool {
    match e.kind.as_str() {
        "invalid_params" | "invalid_template" | "config" | "name_taken" | "not_found" | "machine_unknown"
        | "unknown_method" | "unsupported" => true,
        "spawn_failed" => e.message != "the holder did not answer",
        "unavailable" => {
            e.message == "the core is stopping"
                || e.message.starts_with("no holder:")
                || e.message == "this core has used every terminal id"
        }
        _ => false,
    }
}

pub(super) async fn forward_once(core: &Core, m: &Machine, method: &str, mut params: Value) -> Result<Value, RpcError> {
    if method == "terminal.run" {
        // An older core ends a child with its parent only when asked to.
        params["die_with_parent"] = json!(params["outlive_parent"] != true);
    }
    let deadline = if method == "terminal.send" { Duration::MAX } else { deadline_for(core, method, &params) };
    let line = line(core, m).await?;
    check_compatibility(&line, m, method, &params)?;
    let grant = RunGrant::start(core, m, method, &params);
    let result = line.call(&m.name, method, params, deadline).await;
    if let Some(grant) = grant {
        grant.answered(&result);
    }
    let reply = result.map_err(|e| match e.kind.as_str() {
        "unknown_method" => RpcError::new(
            "needs_update",
            format!("{}'s hc is older and has no {method}", m.name),
            format!("hc machine update {}", m.name),
        ),
        _ => address::localize_error(core, &m.name, e),
    })?;
    // Document contents are opaque: address-shaped keys belong to the client.
    Ok(if method.starts_with("doc.") { reply } else { localize(core, &m.name, &[], reply) })
}

fn check_compatibility(line: &Line, m: &Machine, method: &str, params: &Value) -> Result<(), RpcError> {
    if method == "terminal.run" && params["env_replace"] == true && !line.features.iter().any(|f| f == "env_replace") {
        return Err(RpcError::new(
            "needs_update",
            format!("{}'s hc does not support replacing the environment", m.name),
            format!("hc machine update {}", m.name),
        ));
    }
    if method == "terminal.run"
        && !params["exit_fallback"].is_null()
        && !line.features.iter().any(|f| f == crate::exit_fallback::FEATURE)
    {
        return Err(RpcError::new("unsupported", format!("{}'s core does not offer exit fallback", m.name), ""));
    }
    let own_shell = params["argv"].as_array().is_none_or(Vec::is_empty) || params.get("line").is_some();
    if method == "terminal.run" && own_shell && !line.features.iter().any(|f| f == "shell") {
        return Err(RpcError::new(
            "needs_update",
            format!("{}'s hc is older and can't pick its own shell", m.name),
            format!("hc machine update {}", m.name),
        ));
    }
    Ok(())
}

/// Start and attach on the destination in one call, relaying its viewer from the first byte.
pub async fn run_attach(core: &Core, conn: &Arc<Conn>, m: &Machine, mut params: Value) -> Result<Value, RpcError> {
    let line = line(core, m).await?;
    if !line.features.iter().any(|f| f == "run_attach") {
        return Err(RpcError::new(
            "needs_update",
            format!("{}'s hc does not support starting with a viewer", m.name),
            format!("hc machine update {}", m.name),
        ));
    }
    check_compatibility(&line, m, "terminal.run", &params)?;
    params["die_with_parent"] = json!(params["outlive_parent"] != true);
    if params["attach"].is_object() {
        viewers::negotiate_resize(&line, &mut params["attach"]);
        viewers::negotiate_loss(&line, &mut params["attach"]);
        viewers::negotiate_paint_end(&line, &mut params["attach"]);
        viewers::negotiate_observer_options(&line, &mut params["attach"]);
    }
    let deadline = deadline_for(core, "terminal.run", &params);
    let here = conn.new_channel();
    conn.with(|out| out.open_paused(here));
    let grant = RunGrant::start(core, m, "terminal.run", &params);
    let result =
        line.call_into(&m.name, "terminal.run", params.clone(), Some(((conn.clone(), here), false)), deadline).await;
    if let Some(grant) = grant {
        grant.answered(&result);
    }
    let mut reply = match result {
        Ok(reply) => reply,
        Err(e) => {
            conn.with(|out| out.discard(here));
            return Err(address::localize_error(core, &m.name, e));
        }
    };
    let there = reply["channel"].as_u64().unwrap_or_default() as u32;
    let mut attach = params["attach"].clone();
    let enabled =
        attach["observe"] == true && attach["resize_notifications"] == true && reply["resize_notifications"] == true;
    reply["resize_notifications"] = enabled.into();
    attach["resize_notifications"] = enabled.into();
    let loss_notifications = attach["loss_notifications"] == true && reply["loss_notifications"] == true;
    reply["loss_notifications"] = loss_notifications.into();
    attach["loss_notifications"] = loss_notifications.into();
    let paint_end = attach["paint_end"] == true && reply["paint_end"] == true;
    reply["paint_end"] = paint_end.into();
    attach["paint_end"] = paint_end.into();
    for feature in ["observer_input", "input_notifications"] {
        let enabled = attach[feature] == true && reply[feature] == true;
        reply[feature] = enabled.into();
        attach[feature] = enabled.into();
    }
    let automatic_input = viewers::automatic_input(&line, &reply);
    reply["automatic_input"] = automatic_input.into();
    let terminal = reply["address"].as_str().unwrap_or_default().to_owned();
    attach["terminal"] = terminal.clone().into();
    let viewer = viewers::Relayed {
        automatic_input,
        line: line.clone(),
        there,
        conn: conn.clone(),
        machine: m.id.clone(),
        terminal,
        params: attach,
        active_at: std::time::Instant::now(),
        size_pending: false,
        exec_stream: false,
    };
    conn.with(|out| {
        out.set_relayed(here, true);
        out.set_loss_notifications(here, loss_notifications);
    });
    // CLOSE can arrive immediately after the reply. Register only while the
    // remote stream still exists, under the same lock used by CLOSE.
    let mut st = core.lock();
    let mut streams = lock(&line.streams);
    let disconnected = line.closed.load(Ordering::Relaxed);
    let gone = conn.gone.load(Ordering::SeqCst);
    let registered = streams.contains_key(&there) && !gone;
    if registered {
        st.relayed.insert((conn_key(conn), here), viewer);
    } else if gone && streams.remove(&there).is_some() {
        let _ = line.frames.send(wire::encode(there, wire::CLOSE, b""));
    }
    drop(streams);
    drop(st);
    if !registered && disconnected {
        // The line drained before the relay was registered, so it cannot be
        // reattached. End the viewer rather than leaving its channel hanging.
        conn.with(|out| out.finish_if_open(here));
    }
    reply["channel"] = here.into();
    let reply = localize(core, &m.name, &[], reply);
    if let Some(address) = reply["address"].as_str() {
        conn.outbox().set_terminal(here, address);
    }
    Ok(reply)
}

#[cfg(test)]
mod env_replace_tests {
    use super::*;

    #[test]
    fn remote_run_refuses_older_core_before_sending_the_request() {
        let (frames, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let line = Line::new(frames, &json!({"features": ["run_attach"]}));
        let machine: Machine = serde_json::from_value(json!({
            "name": "away", "target": "away", "id": "away", "host": "away", "version": "test", "session": null
        }))
        .unwrap();
        let params = json!({"argv": ["program"], "env_replace": true});
        assert_eq!(check_compatibility(&line, &machine, "terminal.run", &params).unwrap_err().kind, "needs_update");
        assert!(rx.try_recv().is_err());
        assert!(check_compatibility(&line, &machine, "terminal.run", &json!({"argv": ["program"]})).is_ok());
        let (frames, _rx) = tokio::sync::mpsc::unbounded_channel();
        let upgraded = Line::new(frames, &json!({"features": ["run_attach", "env_replace"]}));
        assert!(check_compatibility(&upgraded, &machine, "terminal.run", &params).is_ok());
    }
}
