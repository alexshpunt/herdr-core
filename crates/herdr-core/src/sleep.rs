//! Deliberate sleep and wake of recoverable kept terminals.
use crate::holder_proto as proto;
use crate::rpc::RpcError;
use crate::runtime::{Core, State, WakeReceiver, now_ms};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn eligible(st: &State, id: u32) -> Result<(), RpcError> {
    let t = st.reg.terminals.get(&id).expect("resolved terminal");
    let why = if !t.is_live() || t.pid.is_none() || t.sleeping {
        Some("its program is not running")
    } else if !t.keep || t.recover.as_ref().is_none_or(Vec::is_empty) {
        Some("it has no kept recovery command")
    } else if t.hold {
        Some("it is held awake")
    } else if st.gates.get(&id).is_some_and(|gate| gate.busy()) {
        Some("input is being delivered")
    } else if t.status.as_ref().is_some_and(|s| !matches!(s.state.as_str(), "idle" | "done")) {
        Some("its status is not idle or done")
    } else if st.reg.terminals.values().any(|child| {
        child.parent.as_deref() == Some(t.address.as_str()) && matches!(child.state.as_str(), "live" | "waking")
    }) || st
        .mirrors
        .values()
        .flat_map(|m| m.values())
        .any(|child| child["parent"] == t.address && matches!(child["state"].as_str(), Some("live" | "waking")))
    {
        Some("it has a live child")
    } else {
        None
    };
    match why {
        Some(reason) => Err(RpcError::new(
            "not_eligible",
            format!("{} cannot sleep: {reason}", t.address),
            "try again when it is idle",
        )),
        None => Ok(()),
    }
}

impl Core {
    pub(crate) async fn sleep_terminal(self: &Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        self.begin_sleep(id, false)?;
        let core = self.clone();
        tokio::spawn(async move { core.finish_sleep_task(id).await })
            .await
            .map_err(|e| RpcError::internal(e.to_string()))?
    }

    fn begin_sleep(&self, id: u32, automatic: bool) -> Result<(), RpcError> {
        let mut st = self.lock();
        eligible(&st, id)?;
        let t = &st.reg.terminals[&id];
        if automatic
            && (t.effective_sleep_after == 0
                || now_ms().saturating_sub(t.activity_ms) < t.effective_sleep_after.saturating_mul(1000))
        {
            return Err(RpcError::new("not_eligible", "the terminal was active", "wait for it to become idle"));
        }
        let snapshot = st
            .screens
            .get(&id)
            .and_then(|s| s.snapshot())
            .ok_or_else(|| RpcError::new("unavailable", "cannot snapshot the terminal screen", "retry sleep"))?;
        crate::paths::write_atomic(&self.snapshot_path(id), &snapshot)
            .map_err(|e| RpcError::internal(e.to_string()))?;
        st.reg.terminals.get_mut(&id).expect("eligible terminal").sleeping = true;
        st.sleep_ops.insert(id);
        self.save(&st);
        Ok(())
    }

    async fn finish_sleep_task(self: Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        let result = self.finish_pending_sleep(id).await;
        self.lock().sleep_ops.remove(&id);
        result
    }

    async fn finish_pending_sleep(&self, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        self.flush_saved().await?;
        let holder = self.lock().reg.terminals.get(&id).is_some_and(|t| t.holder.is_some());
        if holder {
            self.kill(&[id]).await;
        }
        let (ended, scope) = {
            let st = self.lock();
            let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
            (t.sleeping && t.holder.is_none(), t.scope.clone())
        };
        if !ended {
            return Err(RpcError::new("unavailable", "the program did not end", "retry sleep"));
        }
        if let Some(scope) = scope {
            tokio::task::spawn_blocking(move || crate::sweep::sweep(&[scope]))
                .await
                .map_err(|e| RpcError::internal(e.to_string()))?;
        }
        let result = {
            let mut st = self.lock();
            self.complete_sleep(&mut st, id);
            st.reg.terminals.get(&id).expect("sleeping terminal").clone()
        };
        self.flush_saved().await?;
        Ok(result)
    }

    /// The holder has drained the final output before reporting the exit.
    pub(crate) fn finish_sleep(&self, st: &mut State, id: u32) {
        if let (Some(relay), Some(screen)) = (st.relays.get_mut(&id), st.screens.get_mut(&id)) {
            relay.flush(screen);
        }
        self.queue_resize_paints(st, id, None);
        if let Some(snapshot) = st.screens.get(&id).and_then(|s| s.snapshot())
            && let Err(e) = crate::paths::write_atomic(&self.snapshot_path(id), &snapshot)
        {
            eprintln!("core: cannot save sleeping terminal screen: {e}");
        }
        let at = now_ms();
        let t = st.reg.terminals.get_mut(&id).expect("sleeping terminal");
        if let Some(resume) = t.resume.take() {
            crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
        }
        if let Some(f) = &t.foreground {
            t.last_cwd = Some(f.cwd.clone());
        }
        t.foreground = None;
        t.pid = None;
        t.holder = None;
        t.reason = None;
        for v in st.viewers.remove(&id).unwrap_or_default() {
            v.conn.with(|out| out.finish(v.channel, json!({"reason": "slept", "at": at}).to_string().as_bytes()));
        }
        st.relays.remove(&id);
        self.save(st);
        self.changed.notify_waiters();
    }

    fn complete_sleep(&self, st: &mut State, id: u32) {
        let t = st.reg.terminals.get_mut(&id).expect("sleeping terminal");
        if !t.sleeping {
            return;
        }
        let at = now_ms();
        t.state = "asleep".into();
        t.sleeping = false;
        t.slept_at = Some(at);
        t.wake_attempt_id = None;
        t.scope = None;
        self.emit(st, "slept", id, json!({"at": at}));
        self.save(st);
        self.changed.notify_waiters();
    }

    fn wake_failed(&self, id: u32, operation: &WakeReceiver, error: RpcError) {
        let mut st = self.lock();
        if !st.wake_ops.get(&id).is_some_and(|tx| tx.subscribe().same_channel(operation)) {
            return;
        }
        if let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.state == "waking") {
            t.state = "asleep".into();
            t.holder = None;
            t.pid = None;
            t.wake_error = Some(error.message.clone());
            t.resume = None;
            let data = json!({"reason": error.message, "wake_attempt_id": t.wake_attempt_id});
            self.emit(&mut st, "wake_failed", id, data);
            self.save(&st);
            self.changed.notify_waiters();
        }
        if let Some(tx) = st.wake_ops.remove(&id) {
            tx.send_replace(Some(Err(error)));
        }
    }

    pub(crate) async fn wake_terminal(self: &Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        let (mut result, launch) = {
            let mut st = self.lock();
            let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
            if t.is_live() && !t.sleeping {
                return Ok(t.clone());
            }
            if t.state == "waking" {
                let tx = st.wake_ops.get(&id).expect("waking terminal has a wake operation");
                (tx.subscribe(), false)
            } else if t.state == "asleep" {
                let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
                let wake_attempt_id = crate::platform::random_hex();
                t.state = "waking".into();
                t.wake_error = None;
                t.wake_attempt_id = Some(wake_attempt_id.clone());
                t.recovering = false;
                let (tx, rx) = tokio::sync::watch::channel(None);
                st.wake_ops.insert(id, tx);
                self.emit(&mut st, "waking", id, json!({"wake_attempt_id": wake_attempt_id}));
                self.save(&st);
                self.changed.notify_waiters();
                (rx, true)
            } else {
                return Err(RpcError::new("not_eligible", "terminal is not asleep", "wake an asleep terminal"));
            }
        };
        if launch {
            let core = self.clone();
            let operation = result.clone();
            tokio::spawn(async move {
                if let Err(error) = core.launch_wake(id, &operation).await {
                    core.wake_failed(id, &operation, error);
                }
            });
        }
        let outcome = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(outcome) = result.borrow_and_update().clone() {
                    return outcome;
                }
                if result.changed().await.is_err() {
                    return Err(RpcError::new(
                        "unavailable",
                        "wake operation ended without a result",
                        "check the terminal",
                    ));
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            Err(RpcError::new(
                "unavailable",
                "holder did not report wake completion",
                "check the terminal before retrying",
            ))
        });
        self.flush_saved().await?;
        outcome
    }

    async fn launch_wake(self: &Arc<Self>, id: u32, operation: &WakeReceiver) -> Result<(), RpcError> {
        self.flush_saved().await?;
        self.ensure_holder().await.map_err(|e| RpcError::new("unavailable", e.to_string(), "retry wake"))?;
        let base = crate::platform::program_env().await;
        let spawn = {
            let mut st = self.lock();
            if !st.wake_ops.get(&id).is_some_and(|tx| tx.subscribe().same_channel(operation)) {
                return Ok(());
            }
            let holder =
                st.current().ok_or_else(|| RpcError::new("unavailable", "no holder", "retry wake"))?.instance.clone();
            let t = st
                .reg
                .terminals
                .get(&id)
                .filter(|t| t.state == "waking")
                .ok_or_else(|| RpcError::new("not_found", "terminal removed or no longer waking", ""))?;
            let cwd = t
                .last_cwd
                .as_ref()
                .filter(|p| std::path::Path::new(p).is_dir())
                .cloned()
                .unwrap_or_else(|| t.cwd.clone());
            let env = crate::api::child_env(base, t.restart_env.clone());
            let resume = crate::resume::Resume::new(&self.paths.state);
            let (env, scope) = crate::api::terminal_env(self, id, &cwd, env, resume.as_ref());
            let argv = t
                .recover
                .clone()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| RpcError::new("not_eligible", "no recovery command", "set a recovery command"))?;
            let spawn = proto::Spawn { argv, env, cwd, cols: t.cols, rows: t.rows };
            if let std::collections::hash_map::Entry::Vacant(entry) = st.screens.entry(id) {
                let screen = std::fs::read(self.snapshot_path(id))
                    .ok()
                    .and_then(|b| ghostty_vt::Terminal::restore(&b, self.history_bytes()))
                    .ok_or_else(|| {
                        RpcError::new("unavailable", "the frozen screen is missing", "inspect the terminal state")
                    })?;
                entry.insert(screen);
            }
            let t = st.reg.terminals.get_mut(&id).expect("waking terminal");
            t.holder = Some(holder);
            t.scope = Some(scope);
            t.resume = resume;
            self.save(&st);
            spawn
        };
        self.flush_saved().await?;
        let st = self.lock();
        if !st.wake_ops.get(&id).is_some_and(|tx| tx.subscribe().same_channel(operation)) {
            return Ok(());
        }
        let link = st.link(id).ok_or_else(|| RpcError::new("unavailable", "holder disconnected", "retry wake"))?;
        link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
        Ok(())
    }

    pub(crate) async fn auto_sleep(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let ids = {
                let st = self.lock();
                let now = now_ms();
                st.reg
                    .terminals
                    .values()
                    .filter(|t| {
                        t.effective_sleep_after > 0
                            && now.saturating_sub(t.activity_ms) >= t.effective_sleep_after.saturating_mul(1000)
                            && eligible(&st, t.id()).is_ok()
                    })
                    .map(|t| t.id())
                    .collect::<Vec<_>>()
            };
            for id in ids {
                if self.begin_sleep(id, true).is_ok() {
                    tokio::spawn(self.clone().finish_sleep_task(id));
                }
            }
            let pending = {
                let mut st = self.lock();
                let ids = st
                    .reg
                    .terminals
                    .values()
                    .filter(|t| t.sleeping && !st.sleep_ops.contains(&t.id()))
                    .map(|t| t.id())
                    .collect::<Vec<_>>();
                st.sleep_ops.extend(ids.iter().copied());
                ids
            };
            for id in pending {
                tokio::spawn(self.clone().finish_sleep_task(id));
            }
        }
    }
}
