//! Finalize terminal programs and retain their screens.
use super::*;

impl Core {
    /// A program ended: record it, keep its final screen on disk, let the holder forget it.
    pub fn finish(&self, st: &mut State, id: u32, exit: Exit) {
        let reason = finish_reason(st.killing.contains(&id), st.stopping, platform::host_shutdown_in_progress());
        if let Some(link) = st.link(id) {
            link.send(&proto::frame(proto::RELEASE, id, &[]));
        }
        if st.reg.terminals.get(&id).is_some_and(|t| t.sleeping) {
            self.finish_sleep(st, id);
        } else {
            self.record_finish(st, id, exit, reason);
        }
        self.save(st);
        self.changed.notify_waiters();
    }

    pub(crate) fn record_finish(&self, st: &mut State, id: u32, exit: Exit, reason: &str) {
        if st.reg.terminals.get(&id).is_some_and(|t| t.sleeping) {
            self.finish_sleep(st, id);
            return;
        }
        if !st.reg.terminals.get(&id).is_some_and(|t| t.is_live() || (t.state == "asleep" && reason == "killed")) {
            return;
        }
        let reason = if st.killing.remove(&id) {
            "killed"
        } else if reason == "exited" && st.reg.terminals[&id].keep && exit.code.is_none() && exit.signal.is_some() {
            "signaled"
        } else {
            reason
        };
        if let Some(t) = st.reg.terminals.get_mut(&id) {
            if let Some(resume) = &mut t.resume {
                crate::resume::remove_launch(&self.paths.state, resume.launch.take().as_deref());
            }
            t.first_task_turn = None;
            let change = crate::status::reset(t);
            self.status_changed(st, id, change);
        }
        let ended = self.recovery_exit(st, id, exit, reason);
        let reason = ended.reason.as_str();
        st.reg.finish(id, exit.code, exit.signal, reason, now_ms());
        let finished_ms = st.reg.terminals.get(&id).and_then(|t| t.finished_ms);
        let end = serde_json::json!({"reason": reason, "exit_code": exit.code, "signal": exit.signal, "finished_ms": finished_ms});
        let pending = st.reg.terminals[&id].is_live();
        self.emit(st, if pending { "lost" } else { "finished" }, id, end.clone());
        if pending {
            let t = st.reg.terminals.get_mut(&id).expect("lost");
            t.news += 1;
            t.told_parent = false;
        } else {
            self.news(st, id);
            let _ = self.jobs.send(crate::notes::Job::Orphaned(id));
            crate::remote::orphaned_afar(self, st, id); // before `--rm` forgets where it reached
        }
        if let (Some(relay), Some(screen)) = (st.relays.get_mut(&id), st.screens.get_mut(&id)) {
            relay.flush(screen);
        }
        if ended.failed {
            self.recovery_failed(st, id);
        }
        self.queue_resize_paints(st, id, None);
        for v in st.viewers.remove(&id).unwrap_or_default() {
            v.conn.with(|out| out.finish(v.channel, end.to_string().as_bytes()));
        }
        st.relays.remove(&id);
        if let Some(snapshot) = st.screens.remove(&id).and_then(|s| s.snapshot())
            && let Err(e) = write_atomic(&self.snapshot_path(id), &snapshot)
        {
            let _ = writeln!(io::stderr(), "core: cannot save screen of {}: {e}", crate::terminals::address(id));
        }
        // `--rm`: gone now, unless its parent is waiting for the exit code.
        let rm = st.reg.terminals.get(&id).is_some_and(|t| {
            !t.is_live() && t.rm && !t.parent.as_ref().is_some_and(|p| st.waiting.contains_key(&(p.clone(), id)))
        });
        if rm {
            self.remove(st, id);
        }
        self.prune(st);
    }

    /// Forgets finished terminals past their retention. Runs when one finishes,
    /// at startup and on every list, so a quiet core keeps nothing too long.
    pub fn prune(&self, st: &mut State) {
        for gone in st.reg.expired(now_ms()) {
            self.remove(st, gone);
        }
    }
}
