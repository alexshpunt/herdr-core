//! The core's side of the recovery record: how an ended program counts, failed attempts, stability, the events,
//! and the one line the core writes on a terminal that waits for its next attempt.
use super::*;
use crate::recovery::{RecoveryErrorKind, RecoveryState, early_message};
use serde_json::{Value, json};

/// How the core reads the end of a program that had a recovery record.
pub(crate) struct Ended {
    /// What to record as the reason it ended.
    pub reason: String,
    /// The attempt failed: the terminal waits for the next one, with no shell.
    pub failed: bool,
}

impl Core {
    pub(crate) fn recovery_event(&self, st: &mut State, id: u32, kind: &str, extra: Value) {
        let Some(t) = st.reg.terminals.get(&id) else { return };
        let mut data = match &t.recovery {
            Some(r) => json!({
                "revision": r.revision, "ms": now_ms(), "state": r.state, "attempts": r.attempts,
                "last_attempt_ms": r.last_attempt_ms, "next_attempt_ms": r.next_attempt_ms,
                "stable_since_ms": r.stable_since_ms, "error": r.error,
            }),
            None => json!({"revision": t.recovery_rev, "ms": now_ms()}),
        };
        if let (Some(data), Some(extra)) = (data.as_object_mut(), extra.as_object()) {
            data.extend(extra.clone());
        }
        self.emit(st, &format!("recovery.{kind}"), id, data);
    }

    /// The record was set or changed (never carries the environment's values).
    pub(crate) fn recovery_armed(&self, st: &mut State, id: u32) {
        let Some(r) = st.reg.terminals.get(&id).and_then(|t| t.recovery.as_ref()) else { return };
        let extra = json!({"command": r.command, "folder": r.folder, "env_keys": r.env_keys()});
        self.recovery_event(st, id, "armed", extra);
    }

    /// The record is gone already: `reason` is `keep_off`, `forgotten`, `killed` or `exited`.
    pub(crate) fn recovery_cleared(&self, st: &mut State, id: u32, reason: &str) {
        self.recovery_event(st, id, "cleared", json!({"reason": reason}));
    }

    /// A relaunch of the record is about to be sent to the holder.
    pub(crate) fn recovery_attempt(&self, st: &mut State, id: u32) {
        let Some(r) = st.reg.terminals.get(&id).and_then(|t| t.recovery.as_ref()) else { return };
        let extra = json!({
            "attempt": r.attempts + 1, "command": r.command, "folder": r.folder, "env_keys": r.env_keys(),
        });
        self.recovery_event(st, id, "attempt", extra);
    }

    /// An attempt failed (state and error are in the record): tell, and say it on the screen.
    pub(crate) fn recovery_failed(&self, st: &mut State, id: u32) {
        let Some(r) = st.reg.terminals.get(&id).and_then(|t| t.recovery.as_ref()) else { return };
        let Some(error) = &r.error else { return };
        let line = format!("recovery failed: {}; retry in {} s", error.message, r.retry_in_ms(now_ms()).div_ceil(1000));
        let attempt = r.attempts;
        self.recovery_event(st, id, "failed", json!({"attempt": attempt}));
        self.screen_note(st, id, &line);
    }

    /// An attempt failed before or without a program of its own (spawn, folder, command).
    pub(crate) fn recovery_attempt_failed(&self, st: &mut State, id: u32, kind: RecoveryErrorKind, message: String) {
        let failed_after = self.settings().failed_after();
        let Some(t) = st.reg.terminals.get_mut(&id) else { return };
        let Some(r) = t.recovery.as_mut() else { return };
        r.fail(now_ms(), kind, message, (None, None), failed_after);
        t.program_started_ms = None;
        self.recovery_failed(st, id);
        self.save(st);
        self.changed.notify_waiters();
    }

    /// The program started: a relaunch is running now, a first run is armed.
    pub(crate) fn recovery_spawned(&self, st: &mut State, id: u32, created: bool) {
        let Some(r) = st.reg.terminals.get_mut(&id).and_then(|t| t.recovery.as_mut()) else { return };
        let kind = match r.state {
            RecoveryState::Launching => {
                r.running();
                "running"
            }
            RecoveryState::Armed if created => "armed",
            _ => return,
        };
        let extra = match kind {
            "armed" => json!({"command": r.command, "folder": r.folder, "env_keys": r.env_keys()}),
            _ => json!({}),
        };
        self.recovery_event(st, id, kind, extra);
    }

    /// A program with a record ended: a loss is not a failure once the program was stable, a death before that
    /// is, and a deliberate exit after it ends the terminal and forgets the record.
    pub(crate) fn recovery_exit(&self, st: &mut State, id: u32, exit: Exit, reason: &str) -> Ended {
        let same = || Ended { reason: reason.into(), failed: false };
        let now = now_ms();
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.keep && t.recovery.is_some()) else { return same() };
        if reason == "killed" {
            t.clear_recovery();
            self.recovery_cleared(st, id, "killed");
            return same();
        }
        if t.pid.is_none() && t.holder.is_none() {
            return same(); // nothing ran: it waits for its next attempt already
        }
        let settings = self.settings();
        let started = t.program_started_ms.take();
        let rec = t.recovery.as_mut().expect("checked");
        let up = started.map(|at| now.saturating_sub(at));
        if rec.state == RecoveryState::Running && up.is_some_and(|ms| ms >= settings.stable_after_ms()) {
            rec.stable(now);
        }
        let early = rec.state == RecoveryState::Launching
            || (rec.state == RecoveryState::Running && rec.stable_since_ms.is_none());
        let pair = (exit.code, exit.signal);
        let deliberate = reason == "exited" && exit.code.is_some();
        // An end with neither code nor signal says nothing about why: it counts as a loss.
        let lost = if reason == "exited" && !deliberate { "holder_lost" } else { reason };
        if early {
            let (kind, message, reason) = if deliberate {
                (RecoveryErrorKind::ExitedEarly, early_message(pair, up), "exited_early")
            } else if reason == "signaled" {
                (RecoveryErrorKind::ExitedEarly, early_message(pair, up), "signaled")
            } else {
                (RecoveryErrorKind::HolderLost, format!("the program was lost before it was stable ({lost})"), lost)
            };
            rec.fail(now, kind, message, pair, settings.failed_after());
            return Ended { reason: reason.into(), failed: true };
        }
        if deliberate {
            t.clear_recovery();
            self.recovery_cleared(st, id, "exited");
            return same();
        }
        rec.lost(now);
        Ended { reason: lost.into(), failed: false }
    }

    /// Mark a running recovery stable once, whether by explicit readiness or elapsed time.
    pub(super) fn recovery_stable(&self, st: &mut State, id: u32, at: u64) -> bool {
        let Some(r) = st
            .reg
            .terminals
            .get_mut(&id)
            .filter(|t| t.keep && t.pid.is_some())
            .and_then(|t| t.recovery.as_mut())
            .filter(|r| r.state == RecoveryState::Running && r.stable_since_ms.is_none())
        else {
            return false;
        };
        r.stable(at);
        self.recovery_event(st, id, "stable", json!({}));
        true
    }

    /// Once a second: a relaunched program that has stayed up long enough is stable.
    pub(crate) fn recovery_tick(&self) {
        let waiting = |t: &crate::terminals::Terminal| {
            t.keep
                && t.pid.is_some()
                && t.recovery.as_ref().is_some_and(|r| r.state == RecoveryState::Running && r.stable_since_ms.is_none())
        };
        let ids: Vec<u32> = self.lock().reg.terminals.values().filter(|t| waiting(t)).map(|t| t.id()).collect();
        if ids.is_empty() {
            return;
        }
        let stable_after = self.settings().stable_after_ms();
        let now = now_ms();
        let mut st = self.lock();
        let mut changed = false;
        for id in ids {
            let elapsed = st
                .reg
                .terminals
                .get(&id)
                .is_some_and(|t| t.program_started_ms.is_some_and(|at| now.saturating_sub(at) >= stable_after));
            if elapsed {
                changed |= self.recovery_stable(&mut st, id, now);
            }
        }
        if changed {
            self.save(&st);
        }
    }

    /// One line, written by the core itself, under what the program left on the screen.
    fn screen_note(&self, st: &mut State, id: u32, text: &str) {
        if !st.screens.contains_key(&id) {
            let (cols, rows) = st.reg.terminals.get(&id).map_or((80, 24), |t| (t.cols.max(1), t.rows.max(1)));
            let saved = std::fs::read(self.snapshot_path(id))
                .ok()
                .and_then(|bytes| Screen::restore(&bytes, self.history_bytes()));
            st.screens.insert(id, saved.unwrap_or_else(|| Screen::new(cols, rows, self.history_bytes())));
        }
        let screen = st.screens.get_mut(&id).expect("inserted");
        screen.write(format!("\x1b[0m\r\n\x1b[2m{text}\x1b[0m\r\n").as_bytes());
        if let Some(snapshot) = screen.snapshot() {
            let _ = write_atomic(&self.snapshot_path(id), &snapshot);
        }
    }
}
