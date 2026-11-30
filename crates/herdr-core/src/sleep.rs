//! Deliberate sleep and wake of recoverable kept terminals.
use crate::holder_proto as proto;
use crate::rpc::RpcError;
use crate::runtime::{Core, State, now_ms};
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
        t.scope = None;
        self.emit(st, "slept", id, json!({"at": at}));
        self.save(st);
        self.changed.notify_waiters();
    }

    fn wake_failed(&self, id: u32, reason: &str) {
        let mut st = self.lock();
        if let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| matches!(t.state.as_str(), "asleep" | "waking")) {
            t.state = "asleep".into();
            t.holder = None;
            t.pid = None;
            t.wake_error = Some(reason.into());
            self.emit(&mut st, "wake_failed", id, json!({"reason": reason}));
            self.save(&st);
            self.changed.notify_waiters();
        }
    }

    pub(crate) async fn wake_terminal(self: &Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        {
            let st = self.lock();
            let t = st.reg.terminals.get(&id).expect("resolved terminal");
            if t.is_live() && !t.sleeping {
                return Ok(t.clone());
            }
            if t.state != "asleep" && t.state != "waking" {
                return Err(RpcError::new("not_eligible", "terminal is not asleep", "wake an asleep terminal"));
            }
        }
        if let Err(e) = self.ensure_holder().await {
            let reason = e.to_string();
            self.wake_failed(id, &reason);
            self.flush_saved().await?;
            return Err(RpcError::new("unavailable", reason, "retry wake"));
        }
        let base = crate::platform::program_env().await;
        let launch = {
            let mut st = self.lock();
            let t = st.reg.terminals.get(&id).expect("resolved terminal");
            if t.state == "waking" {
                None
            } else if t.is_live() {
                return Ok(t.clone());
            } else if t.state != "asleep" {
                return Err(RpcError::new("not_eligible", "terminal is not asleep", "wake an asleep terminal"));
            } else {
                let holder = st
                    .current()
                    .ok_or_else(|| RpcError::new("unavailable", "no holder", "retry wake"))?
                    .instance
                    .clone();
                let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
                let cwd = t
                    .last_cwd
                    .as_ref()
                    .filter(|p| std::path::Path::new(p).is_dir())
                    .cloned()
                    .unwrap_or_else(|| t.cwd.clone());
                let env = crate::api::child_env(base, t.restart_env.clone());
                let (env, scope) = crate::api::terminal_env(self, id, &cwd, env);
                let argv =
                    t.recover.clone().filter(|a| !a.is_empty()).ok_or_else(|| {
                        RpcError::new("not_eligible", "no recovery command", "set a recovery command")
                    })?;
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
                let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
                t.state = "waking".into();
                t.holder = Some(holder);
                t.scope = Some(scope);
                t.wake_error = None;
                // A wake resumes a terminal; it is not loss recovery followed by a shell.
                t.recovering = false;
                self.emit(&mut st, "waking", id, json!({}));
                self.save(&st);
                Some(spawn)
            }
        };
        if let Some(spawn) = launch {
            let core = self.clone();
            tokio::spawn(async move {
                if let Err(e) = core.flush_saved().await {
                    core.wake_failed(id, &e.message);
                    return;
                }
                let sent = {
                    let st = core.lock();
                    if let Some(link) = st.link(id) {
                        link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
                        true
                    } else {
                        false
                    }
                };
                if !sent {
                    core.wake_failed(id, "holder disconnected");
                }
            });
        }
        let done = self
            .wait_for(Duration::from_secs(10), |st| st.reg.terminals.get(&id).is_none_or(|t| t.state != "waking"))
            .await;
        let result = {
            let st = self.lock();
            let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
            if t.is_live() {
                Ok(t.clone())
            } else if done {
                Err(RpcError::new(
                    "spawn_failed",
                    t.wake_error.clone().unwrap_or_else(|| "wake failed".into()),
                    "check the recovery command",
                ))
            } else {
                Err(RpcError::new(
                    "unavailable",
                    "holder did not report wake completion",
                    "check the terminal before retrying",
                ))
            }
        };
        self.flush_saved().await?;
        result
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
