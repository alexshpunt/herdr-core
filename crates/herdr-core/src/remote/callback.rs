//! Incoming calls over an established connection to a machine we dialed.

use super::{Core, Line, Machine, RpcError};
use crate::rpc_stats;
use serde_json::Value;
use std::sync::Arc;

/// What a machine may ask of terminals here that are parents of its own.
pub(super) const CALLS_BACK: &[&str] = &["terminal.send", "terminal.get", "terminal.read", "terminal.wait"];

/// A call or a note from a machine we dialed. It reaches only terminals here
/// that started work there: adding a machine gives it no say over the rest.
pub(super) async fn from_machine(core: Arc<Core>, m: Machine, line: Arc<Line>, message: Value, bytes: usize) {
    let method = message["method"].as_str().unwrap_or_default();
    let mut sample = core.rpc_stats.begin(method, &message, || (rpc_stats::caller(Some(&m.name), None), bytes));
    let mut params = message["params"].clone();
    let key = if method == "notes" { "parent" } else { "terminal" };
    let parent = params[key].as_str().and_then(|t| {
        let st = core.lock();
        let id = st.reg.resolve(crate::addr::local(t, &core.info.id, &core.info.name).ok()?).ok()?;
        st.reg.terminals.get(&id).filter(|t| t.afar.contains(&m.id)).map(|_| id)
    });
    if method == "notes" {
        if let (Some(id), Some(text)) = (parent, params["text"].as_str()) {
            core.lock().afar_notes.entry(id).or_default().push(text.into());
            let _ = core.jobs.send(crate::notes::Job::Notes(id));
        }
        return;
    }
    let result = match parent.filter(|_| CALLS_BACK.contains(&method)) {
        None => Err(RpcError::new(
            "denied",
            format!("{} may only reach the terminals here that started its own", m.name),
            "",
        )),
        Some(id) => {
            params["terminal"] = crate::terminals::address(id).into();
            if let Some(caller) = params["caller"].as_str() {
                params["caller"] = format!("{}/{caller}", m.name).into();
            }
            let call = crate::api::Call { core: &core, conn: None, plain: None };
            crate::api::dispatch(&call, method, params).await
        }
    };
    if let Some(id) = message.get("id") {
        let reply = crate::rpc::response(id.clone(), result).to_string();
        if let Some(sample) = &mut sample {
            sample.reply(reply.len());
        }
        line.send_json(&reply);
    }
}
