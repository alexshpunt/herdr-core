//! Reconcile the registry and rebuild terminal screens from a holder's welcome.

use super::*;

impl Core {
    /// Matches saved records with what one holder runs. Returns the adopted ids,
    /// and the terminals whose screens were rebuilt from the tail and need
    /// their program to redraw.
    pub(super) fn adopt(
        &self,
        st: &mut State,
        welcome: &proto::Welcome,
        mut tails: HashMap<u32, Vec<u8>>,
    ) -> (Vec<u32>, Vec<(u32, u16, u16)>) {
        let instance = welcome.instance.as_str();
        let handover = welcome.previous == "handover";
        // Records from before holders were tracked per terminal name one holder for all.
        let legacy = st.reg.holder.clone();
        let ours =
            |t: &crate::terminals::Terminal| t.is_live() && t.holder.as_deref().or(legacy.as_deref()) == Some(instance);
        let mut nudge = Vec::new();
        let mut exited = Vec::new();
        let mut adopted = Vec::new();
        for h in &welcome.terminals {
            let id = h.id;
            if !st.reg.terminals.get(&id).is_some_and(ours) {
                // Spawned for a core that never recorded it: nobody can address it.
                let link = st.holders.iter().find(|l| l.instance == instance).expect("attached");
                link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal: signal::KILL }));
                link.send(&proto::frame(proto::RELEASE, id, &[]));
                continue;
            }
            adopted.push(id);
            st.reg.terminals.get_mut(&id).expect("ours").holder = Some(instance.to_string());
            if let Some(started) = &h.exit_fallback_started
                && self.fallback_started(st, id, instance, started)
            {
                st.reg.drafts.remove(&id);
                st.reg.replies.remove(&id);
            }
            if welcome.exit_fallback {
                let t = st.reg.terminals.get_mut(&id).expect("ours");
                if t.keep && !t.sleeping {
                    t.exit_fallback.clone_from(&h.exit_fallback);
                } else if h.exit_fallback.is_some() {
                    st.control_fallback(id, h.pid, proto::FallbackAction::Set(None));
                }
            }
            if let Some(saved) = st.reg.drafts.remove(&id)
                && handover
            {
                st.gates.insert(id, crate::input::Gate::restore(saved));
            }
            let replies = st.reg.replies.remove(&id).unwrap_or_default();
            if handover {
                let mut held = st.gates.entry(id).or_default().set_busy(false);
                held.extend(replies);
                if let Some(link) = st.link(id) {
                    link.input(id, &held);
                }
            }
            let tail = tails.remove(&id).unwrap_or_default();
            if let Some(resume) = &mut st.reg.terminals.get_mut(&id).expect("adopted").resume {
                resume.adopt(h.pid, h.raw_offset);
                self.resume_output(st, id, &tail, now_ms());
            }
            let saved = if st.reg.terminals[&id].sleeping {
                std::fs::read(self.snapshot_path(id))
                    .ok()
                    .and_then(|bytes| Screen::restore(&bytes, self.history_bytes()))
            } else if handover {
                self.take_saved_screen(id)
            } else {
                let _ = std::fs::remove_file(self.snapshot_path(id));
                None
            };
            let exact = saved.is_some();
            let mut screen = saved.unwrap_or_else(|| Screen::new(h.cols, h.rows, self.history_bytes()));
            screen.set_xtversion(&st.reg.terminals[&id].identity);
            let replay_from =
                if exact { h.saved_offset.saturating_sub(h.raw_offset).min(tail.len() as u64) as usize } else { 0 };
            // Through a relay, like live output, so requests the screen doesn't keep are seen.
            let mut relay = Relay::default();
            let switch = h.exit_fallback_started.as_ref().map_or(replay_from, |started| {
                (started.raw_offset.saturating_sub(h.raw_offset).min(tail.len() as u64) as usize).max(replay_from)
            });
            if switch > replay_from {
                relay.feed(&mut screen, &tail[replay_from..switch]);
                relay.flush(&mut screen);
                screen.take_status_reports();
                Relay::take_responses(&mut screen);
                relay = Relay::default();
            }
            relay.feed(&mut screen, &tail[switch..]);
            relay.flush(&mut screen);
            // After a handover the tail is new output nobody answered yet; after a
            // crash it was answered long ago and replies would be typed as garbage.
            let replies = Relay::take_responses(&mut screen);
            if exact && let Some(link) = st.link(id) {
                link.input(id, &replies);
            }
            let reports = screen.take_status_reports();
            let rec = st.reg.terminals.get_mut(&id).expect("live id");
            rec.title = screen.title();
            if let Some(on) = relay.win32_input {
                rec.win32_input = on;
            }
            st.screens.insert(id, screen);
            st.relays.remove(&id); // half a sequence from the old link must not prefix the new
            rec.pid = Some(h.pid);
            rec.cols = h.cols;
            rec.rows = h.rows;
            rec.screen = if exact { "exact" } else { "inexact" }.into();
            let spawning = rec.reason.is_some() || st.pending.contains_key(&id);
            if exact {
                // Every handover report is fresh, including endpoints followed by idle.
                for r in &reports {
                    let rec = st.reg.terminals.get_mut(&id).expect("live id");
                    let change = crate::status::apply(rec, r);
                    self.status_changed(st, id, change);
                }
            } else {
                // A crash tail repeats reports we already counted: take its final word,
                // but count at most the one turn that may have ended while we were down.
                let (turn, was, since) = (rec.turn, rec.status.as_ref().map(|s| s.state.clone()), rec.status_ms);
                let facts = |t: &crate::terminals::Terminal| (t.status.clone(), t.records.clone(), t.reported);
                let heard = facts(rec);
                for r in &reports {
                    crate::status::apply(rec, r);
                }
                let now = rec.status.as_ref().map(|s| s.state.clone());
                rec.turn = turn + (was.as_deref() == Some("working") && now.as_deref() != Some("working")) as u64;
                if now == was {
                    rec.status_ms = since;
                }
                // Only a changed final word/turn proves new activity in a crash replay.
                // A repeated done, or done -> idle, entirely during downtime can remain unobservable.
                let root_report = rec.turn != turn || now != was;
                // Subscribers hear the final facts once, and only if the replay changed them.
                let status = facts(rec) != heard;
                self.status_changed(st, id, crate::status::Change { status, root_report, ..Default::default() });
            }
            if spawning {
                self.spawn_result(st, instance, id, Ok(h.pid));
            }
            if let Some(at) = h.ready_ms {
                // The holder may have applied readiness just before the old core went away.
                self.recovery_stable(st, id, at);
            }
            match h.exit {
                Some(exit) => exited.push((id, exit)),
                None if !exact => nudge.push((id, h.cols, h.rows)),
                None => {}
            }
        }
        for (id, exit) in exited {
            self.finish(st, id, exit);
        }
        (adopted, nudge)
    }
}
