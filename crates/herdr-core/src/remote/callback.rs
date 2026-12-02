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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::CoreInfo;
    use crate::paths::Paths;
    use serde_json::json;

    #[tokio::test]
    async fn routed_callback_is_counted_under_its_machine_even_when_denied() {
        let root = crate::test_tmp().join(format!("hc-rpc-callback-{}", crate::platform::random_hex()));
        let paths = Paths {
            socket: root.join("core.sock"),
            holder_socket: root.join("holder.sock"),
            config: root.join("config.toml"),
            state: root.clone(),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "local".into(), name: "local".into() }).unwrap();
        let machine: Machine = serde_json::from_value(json!({
            "name": "build-box", "target": "other", "host": "other", "id": "away", "version": "test"
        }))
        .unwrap();
        let (frames, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let line = Line::new(frames, &json!({}));
        let message = json!({
            "jsonrpc": "2.0", "id": 2, "method": "terminal.get", "params": {"terminal": "t1", "caller": "not-the-route"}
        });
        let bytes = message.to_string().len();

        core.rpc_stats.snapshot(rpc_stats::StatsParams { enable: Some(true), reset: false });
        from_machine(core.clone(), machine, line, message, bytes).await;
        let reply = rx.try_recv().unwrap();
        let payload = &reply[crate::wire::HEADER..];
        let error: Value = serde_json::from_slice(payload).unwrap();
        assert_eq!(error["error"]["data"]["kind"], "denied");
        let snapshot = serde_json::to_value(core.rpc_stats.snapshot(rpc_stats::StatsParams::default())).unwrap();
        let row = &snapshot["methods"][0];
        assert_eq!(row["method"], "terminal.get");
        assert_eq!(row["calls"], 1);
        assert_eq!(row["request_bytes"], bytes);
        assert_eq!(row["reply_bytes"], payload.len());
        assert_eq!(row["callers"][0]["caller"], "route:build-box");

        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }
}
