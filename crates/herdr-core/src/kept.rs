//! Lost kept terminals stay live without a holder until recovery starts.
use crate::holder_proto as proto;
use crate::recovery::RecoveryErrorKind;
use crate::runtime::{Core, State, now_ms};
use crate::terminals::{KEEP_RETRY_MS, Terminal};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl Terminal {
    pub(crate) fn schedule_restart(&mut self, now: u64) {
        let stable = self.program_started_ms.is_some_and(|at| now.saturating_sub(at) >= 10_000);
        self.restart_delay_ms = if stable {
            KEEP_RETRY_MS
        } else {
            match self.restart_delay_ms {
                0 => KEEP_RETRY_MS,
                KEEP_RETRY_MS => 3000,
                3000 => 6000,
                6000 => 12_000,
                12_000 => 30_000,
                _ => 60_000,
            }
        };
        self.restart_after_ms = now + self.restart_delay_ms;
        self.program_started_ms = None;
    }
}

/// Under what the lost program left on screen, so it isn't taken for something still running.
const RESTORED: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; this is a new shell --\x1b[0m\r\n";
/// The same, when the terminal's recovery command runs instead of the shell.
const RESUMED: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; its recovery command runs below --\x1b[0m\r\n";
const RESUMING: &[u8] = b"\x1b[0m\r\n\x1b[2m-- the program above ended; starting it again --\x1b[0m\r\n";

/// What one pass needs, read once.
struct Pass {
    startup: bool,
    base_env: BTreeMap<String, String>,
    shell: Vec<String>,
    restore_screen: bool,
    stable_after_ms: u64,
}

/// What a relaunch did.
#[derive(PartialEq)]
enum Launched {
    Nothing,
    Shell,
    Recovery,
}

impl Core {
    pub(crate) fn spawn_failed(&self, st: &mut crate::runtime::State, id: u32, error: &str) {
        let t = st.reg.terminals.get_mut(&id).expect("failed spawn");
        if let Some(resume) = t.resume.take() {
            crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
        }
        t.holder = None;
        t.pid = None;
        if st.killing.contains(&id) || !t.keep || t.reason.as_deref().is_none_or(|r| r == "spawn_pending") {
            let reason = t.reason.clone().filter(|r| r != "spawn_pending").unwrap_or_else(|| "holder_lost".into());
            self.record_finish(st, id, proto::Exit { code: None, signal: None }, &reason);
        } else if t.recovery.is_some() {
            self.recovery_attempt_failed(st, id, RecoveryErrorKind::SpawnFailed, format!("cannot start it: {error}"));
        } else {
            t.schedule_restart(now_ms());
        }
        self.save(st);
        self.changed.notify_waiters();
    }

    /// The lost kept terminals that are due, parents before their children.
    fn due_kept(&self, startup: bool) -> Vec<u32> {
        let st = self.lock();
        let now = now_ms();
        let depth = |t: &Terminal| {
            let (mut depth, mut at) = (0, t.parent.as_deref().and_then(crate::terminals::parse_id));
            while let Some(parent) = at.and_then(|id| st.reg.terminals.get(&id)).filter(|_| depth < 64) {
                depth += 1;
                at = parent.parent.as_deref().and_then(crate::terminals::parse_id);
            }
            depth
        };
        let mut due: Vec<(usize, u32)> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.is_live() && !t.sleeping && t.keep && t.holder.is_none() && t.relaunch_due(startup, now))
            .map(|t| (depth(t), t.id()))
            .collect();
        due.sort();
        due.into_iter().map(|(_, id)| id).collect()
    }

    pub(crate) async fn recover_kept(self: Arc<Self>, startup: bool) {
        let pending =
            self.lock().reg.terminals.values().any(|t| t.is_live() && !t.sleeping && t.keep && t.holder.is_none());
        if !pending || crate::platform::host_shutdown_in_progress() {
            return;
        }
        if self.sweeps.load(Ordering::SeqCst) != 0 || self.lock().stopping || self.restart.load(Ordering::SeqCst) {
            return;
        }
        let ids = self.due_kept(startup);
        if !ids.is_empty() {
            self.relaunch_all(ids, startup, true).await;
        }
    }

    /// Relaunches these lost terminals in order. A recovery command starts a program that may call a model at once,
    /// so the launches of one pass are spaced (`recovery_stagger_ms`).
    pub(crate) async fn relaunch_all(self: &Arc<Self>, ids: Vec<u32>, startup: bool, stagger: bool) {
        if let Err(e) = self.ensure_holder().await {
            let _ = writeln!(io::stderr(), "core: kept terminals waiting for a holder: {e}");
            return;
        }
        let settings = match crate::config::load(&self.paths.config) {
            Ok(settings) => settings,
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: kept terminals waiting for a shell: {}", e.message);
                return;
            }
        };
        let shell = match settings.shell() {
            Ok(shell) => shell,
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: kept terminals waiting for a shell: {}", e.message);
                return;
            }
        };
        let pass = Pass {
            startup,
            base_env: crate::platform::program_env().await,
            shell,
            restore_screen: settings.restore_screen.unwrap_or(false),
            stable_after_ms: settings.stable_after_ms(),
        };
        let spacing = settings.recovery_stagger();
        for (n, id) in ids.iter().enumerate() {
            let launched = {
                let mut st = self.lock();
                if st.stopping
                    || self.restart.load(Ordering::SeqCst)
                    || self.sweeps.load(Ordering::SeqCst) != 0
                    || crate::platform::host_shutdown_in_progress()
                {
                    return;
                }
                self.relaunch(&mut st, *id, &pass)
            };
            if stagger && launched == Launched::Recovery && n + 1 < ids.len() && !spacing.is_zero() {
                tokio::time::sleep(spacing).await;
            }
        }
    }

    /// Starts the program of one lost kept terminal again: its recovery command, else a shell.
    fn relaunch(&self, st: &mut State, id: u32, pass: &Pass) -> Launched {
        let now = now_ms();
        let Some(t) = st.reg.terminals.get(&id) else { return Launched::Nothing };
        if !(t.is_live() && !t.sleeping && t.keep && t.holder.is_none() && t.relaunch_due(pass.startup, now)) {
            return Launched::Nothing;
        }
        if let Some((kind, message)) = t.recovery.as_ref().and_then(|r| r.precheck()) {
            self.recovery_attempt_failed(st, id, kind, message);
            return Launched::Nothing;
        }
        let Some(holder) = st.current() else { return Launched::Nothing };
        let instance = holder.instance.clone();
        let t = st.reg.terminals.get_mut(&id).expect("pending");
        // The new core's environment, then what the launcher sent, then the record's own: the record wins.
        let mut overrides = t.restart_env.clone();
        let recovery = t.recovery.clone();
        if let Some(r) = &recovery {
            overrides.extend(r.env.clone());
        }
        let env = crate::api::child_env(pass.base_env.clone(), overrides);
        t.identity = crate::api::terminal_identity(&env);
        let cwd = recovery
            .as_ref()
            .and_then(|r| r.folder.clone())
            .or_else(|| {
                t.last_cwd
                    .as_ref()
                    .filter(|p| std::path::Path::new(p).is_dir())
                    .or_else(|| std::path::Path::new(&t.cwd).is_dir().then_some(&t.cwd))
                    .cloned()
            })
            .unwrap_or_else(|| {
                env.get("HOME").or_else(|| env.get("USERPROFILE")).cloned().unwrap_or_else(|| "/".into())
            });
        // The record's command takes precedence over an OSC 7577 report.
        let recover = recovery.as_ref().map(|r| r.command.clone());
        let recovering = recover.is_some();
        if !recovering {
            // A fallback shell is not the successor of a committed Pi handoff.
            t.input_fence = None;
        }
        let inherited_fence = recovering && t.input_fence.is_some();
        let mut resume = crate::resume::Resume::new(&self.paths.state);
        let attempt = t
            .resume
            .take()
            .filter(|_| !recovering && resume.is_some())
            .and_then(|old| old.prepare(&self.paths.state, id, &pass.shell, &cwd));
        let (launch, argv, cwd) = match attempt {
            Some((file, argv, cwd)) => (Some(file), argv, cwd),
            None => (None, recover.unwrap_or_else(|| pass.shell.clone()), cwd),
        };
        let resuming = launch.is_some();
        let (env, scope) = crate::api::terminal_env(self, id, &cwd, env, resume.as_ref());
        if let Some(resume) = &mut resume {
            resume.rearmed = resuming;
            resume.launch = launch;
        }
        t.resume = resume;
        t.scope = Some(scope);
        t.holder = Some(instance);
        t.recovering = recovering;
        // The upstream helper argv names a private launch file, not the public command.
        t.argv = if recovering { argv.clone() } else { pass.shell.clone() };
        t.cwd = cwd.clone();
        t.template = None;
        t.reported = false;
        t.title.clear();
        t.full_screen = false;
        t.win32_input = false;
        t.printed = 0;
        t.screen = "exact".into();
        t.submit = None;
        t.stop = None;
        t.paste_gap_ms = None;
        if let Some(r) = &mut t.recovery {
            r.launching(now);
        }
        let exit_fallback =
            t.exit_fallback.as_ref().filter(|_| crate::platform::EXIT_FALLBACK_SUPPORTED).map(|record| {
                let delay = if recovering { pass.stable_after_ms } else { 0 };
                record.plan(self, id, pass.base_env.clone(), t, delay)
            });
        let spawn = proto::Spawn { argv, env, cwd, cols: t.cols, rows: t.rows, exit_fallback, inherited_fence };
        let identity = t.identity.clone();
        if !pass.restore_screen {
            let _ = std::fs::remove_file(self.snapshot_path(id));
        }
        // A retry after a failed spawn keeps the screen the first try built.
        let mut screen = st.screens.remove(&id).filter(|_| pass.restore_screen).unwrap_or_else(|| {
            let mut screen = ghostty_vt::Terminal::new(spawn.cols, spawn.rows, self.history_bytes());
            if pass.restore_screen
                && let Some(old) = self.take_saved_screen(id)
            {
                screen.write(&old.replay());
                let divider = if recovering {
                    RESUMED
                } else if resuming {
                    RESUMING
                } else {
                    RESTORED
                };
                screen.write(divider);
                // ConPTY paints a new console from the top left: move what was there into history.
                if cfg!(windows) {
                    screen.write(&b"\n".repeat(spawn.rows as usize));
                    screen.write(b"\x1b[H");
                }
            }
            screen
        });
        screen.set_xtversion(&identity);
        st.screens.insert(id, screen);
        if recovering {
            self.recovery_attempt(st, id);
        }
        // Claim and queue the snapshot before sending: a slow holder never gets a second spawn.
        // If a crash leaves the spawn unrecorded, the next start kills it.
        self.save(st);
        if let Some(link) = st.link(id) {
            link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
        }
        if recovering { Launched::Recovery } else { Launched::Shell }
    }
}

#[cfg(test)]
mod tests {
    use crate::terminals::{NewTerminal, Registry};

    #[test]
    fn retries_back_off_forever_and_reset_only_after_a_stable_program() {
        let mut reg = Registry::default();
        let id = reg.create(NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() }, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        for delay in [1500, 3000, 6000, 12_000, 30_000, 60_000, 60_000] {
            t.schedule_restart(100_000);
            assert_eq!(t.restart_delay_ms, delay);
            assert_eq!(t.restart_after_ms, 100_000 + delay);
        }
        t.program_started_ms = Some(90_001);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 60_000, "a short-lived program does not reset retries");
        t.program_started_ms = Some(90_000);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 1500);
        t.schedule_restart(100_000);
        assert_eq!(t.restart_delay_ms, 3000);
        assert!(t.is_live());
    }
}
