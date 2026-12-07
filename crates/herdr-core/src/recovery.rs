//! A kept terminal's recovery record: the command, folder and environment the core runs again after a loss, and how
//! its attempts stand. Pure state, no IO; the core persists it with the terminal. The command is opaque to the core.

use crate::terminals::Terminal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A relaunched program that stays up this long is stable: its failed attempts are forgotten.
pub const STABLE_AFTER_MS: u64 = 30_000;
/// Consecutive failed attempts after which the state reads `failed` (retries go on at the cap).
pub const FAILED_AFTER: u32 = 10;
/// Pause between two relaunches of one recovery pass.
pub const STAGGER_MS: u64 = 750;
/// First delay after a failed attempt; it doubles up to 40 times as much (1.5 s to 60 s).
const BASE_DELAY_MS: u64 = 1500;
const MAX_DELAY_FACTOR: u64 = 40;
/// The wait between a loss that is not a failure and its relaunch.
pub const GRACE_MS: u64 = 1500;

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    /// Set, and nothing has failed: the program runs, or waits for its relaunch.
    Armed,
    /// A relaunch was sent to the holder.
    Launching,
    /// The relaunched program runs (stable once `stable_since_ms` is set).
    Running,
    /// The last attempt failed; the next one is at `next_attempt_ms`.
    Backoff,
    /// Many attempts in a row failed (`failed_after`); retries go on at the cap.
    Failed,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryErrorKind {
    SpawnFailed,
    ExitedEarly,
    HolderLost,
    FolderMissing,
    CommandEmpty,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct RecoveryError {
    pub kind: RecoveryErrorKind,
    pub message: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    /// When it happened, milliseconds since the epoch.
    pub ms: u64,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Recovery {
    /// What runs again after a loss (argv, opaque to the core).
    pub command: Vec<String>,
    /// Working directory of the relaunch; null: the terminal's last folder, then its start folder.
    pub folder: Option<String>,
    /// Overrides over the new core's program environment, after `restart_env`. Launch variables only, never
    /// credentials: the record is saved in the state file and shown by `terminal.get`.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Goes up by one each time command, folder or environment change; not on the core's own attempts.
    pub revision: u64,
    pub state: RecoveryState,
    /// Failed relaunches in a row.
    #[serde(default)]
    pub attempts: u32,
    pub last_attempt_ms: Option<u64>,
    pub next_attempt_ms: Option<u64>,
    pub stable_since_ms: Option<u64>,
    /// How the last attempt failed; null once the program was stable.
    pub error: Option<RecoveryError>,
}

/// The delay after the `attempts`-th failure in a row: 1.5, 3, 6, 12, 24, 48 s, then 60 s forever.
/// `HC_RECOVERY_DELAY_MS` replaces the 1.5 s (tests can't wait a minute).
pub fn delay_ms(attempts: u32) -> u64 {
    let base = std::env::var("HC_RECOVERY_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(BASE_DELAY_MS);
    let doubled = base.saturating_mul(1u64 << attempts.saturating_sub(1).min(20));
    doubled.min(base.saturating_mul(MAX_DELAY_FACTOR))
}

impl Recovery {
    pub fn new(command: Vec<String>, folder: Option<String>, env: BTreeMap<String, String>, revision: u64) -> Self {
        Self {
            command,
            folder,
            env,
            revision,
            state: RecoveryState::Armed,
            attempts: 0,
            last_attempt_ms: None,
            next_attempt_ms: None,
            stable_since_ms: None,
            error: None,
        }
    }

    /// No program runs; the next attempt is scheduled.
    pub fn waiting(&self) -> bool {
        matches!(self.state, RecoveryState::Backoff | RecoveryState::Failed)
    }

    /// Whether a lost program may be relaunched now. A plain loss waits out its grace only after a start;
    /// a failed attempt waits out its delay always.
    pub fn due(&self, startup: bool, now: u64) -> bool {
        match self.state {
            RecoveryState::Armed => startup || self.next_attempt_ms.is_none_or(|at| at <= now),
            RecoveryState::Backoff | RecoveryState::Failed => self.next_attempt_ms.is_none_or(|at| at <= now),
            RecoveryState::Launching | RecoveryState::Running => false,
        }
    }

    /// A relaunch is on its way.
    pub fn launching(&mut self, now: u64) {
        self.state = RecoveryState::Launching;
        self.last_attempt_ms = Some(now);
        self.next_attempt_ms = None;
        self.stable_since_ms = None;
    }

    pub fn running(&mut self) {
        if self.state == RecoveryState::Launching {
            self.state = RecoveryState::Running;
        }
    }

    /// The relaunched program stayed up long enough: what failed before no longer counts.
    pub fn stable(&mut self, now: u64) {
        self.state = RecoveryState::Running;
        self.attempts = 0;
        self.error = None;
        self.next_attempt_ms = None;
        self.stable_since_ms = Some(now);
    }

    /// A program that was not failing is lost: it comes back after the grace.
    pub fn lost(&mut self, now: u64) {
        self.state = RecoveryState::Armed;
        self.next_attempt_ms = Some(now + GRACE_MS);
    }

    /// An attempt failed (or the program did not outlive its start): the next one waits its delay.
    pub fn fail(
        &mut self,
        now: u64,
        kind: RecoveryErrorKind,
        message: String,
        exit: (Option<i32>, Option<i32>),
        failed_after: u32,
    ) {
        self.attempts = self.attempts.saturating_add(1);
        self.error = Some(RecoveryError { kind, message, exit_code: exit.0, signal: exit.1, ms: now });
        self.state = if self.attempts >= failed_after { RecoveryState::Failed } else { RecoveryState::Backoff };
        self.next_attempt_ms = Some(now + delay_ms(self.attempts));
        self.stable_since_ms = None;
    }

    /// A deliberate wake or restart started the program: it is a plain run again, whose exit ends the terminal.
    pub fn after_wake(&mut self) {
        self.state = RecoveryState::Armed;
        self.attempts = 0;
        self.error = None;
        self.next_attempt_ms = None;
        self.stable_since_ms = None;
    }

    /// Why the next attempt waits, for the line on the screen and for people.
    pub fn retry_in_ms(&self, now: u64) -> u64 {
        self.next_attempt_ms.map_or(0, |at| at.saturating_sub(now))
    }

    pub fn env_keys(&self) -> Vec<&str> {
        self.env.keys().map(String::as_str).collect()
    }

    /// The first thing that stops a relaunch before it starts.
    pub fn precheck(&self) -> Option<(RecoveryErrorKind, String)> {
        if self.command.first().is_none_or(|exe| exe.is_empty()) {
            return Some((RecoveryErrorKind::CommandEmpty, "the recovery command names no program".into()));
        }
        let missing = self.folder.as_deref().filter(|folder| !std::path::Path::new(folder).is_dir())?;
        Some((RecoveryErrorKind::FolderMissing, format!("the folder {missing} does not exist")))
    }
}

/// How an attempt that did not outlive its start reads to a person.
pub fn early_message(exit: (Option<i32>, Option<i32>), ran_ms: Option<u64>) -> String {
    let after = ran_ms.map_or(String::new(), |ms| format!(" after {ms} ms"));
    match exit {
        (Some(code), _) => format!("the program exited with code {code}{after}"),
        (_, Some(signal)) => format!("the program was killed by signal {signal}{after}"),
        _ => format!("the program ended{after}"),
    }
}

impl Terminal {
    /// Sets command, folder and environment. A change makes a new record (armed, attempts forgotten, revision up);
    /// an identical one changes nothing. Returns whether the record changed.
    pub(crate) fn arm_recovery(
        &mut self,
        command: Vec<String>,
        folder: Option<String>,
        env: BTreeMap<String, String>,
    ) -> bool {
        if self.recovery.as_ref().is_some_and(|r| r.command == command && r.folder == folder && r.env == env) {
            return false;
        }
        self.recovery_rev += 1;
        self.recovery = Some(Recovery::new(command, folder, env, self.recovery_rev));
        true
    }

    /// The one-shot `recover` an older core saved becomes the durable record.
    pub(crate) fn migrate_legacy_recover(&mut self) {
        if let Some(command) = self.legacy_recover.take().filter(|argv| !argv.is_empty())
            && self.recovery.is_none()
        {
            self.arm_recovery_command(command);
        }
    }

    /// A deliberate wake or restart is a plain run again, not an attempt.
    pub(crate) fn recovery_woke(&mut self) {
        if let Some(recovery) = &mut self.recovery {
            recovery.after_wake();
        }
    }

    /// Sets only the command, as the older `recover` argv did: folder and environment stay.
    pub(crate) fn arm_recovery_command(&mut self, command: Vec<String>) -> bool {
        let (folder, env) = self.recovery.as_ref().map(|r| (r.folder.clone(), r.env.clone())).unwrap_or_default();
        self.arm_recovery(command, folder, env)
    }

    /// Forgets the record. Returns whether there was one.
    pub(crate) fn clear_recovery(&mut self) -> bool {
        let had = self.recovery.take().is_some();
        if had {
            self.recovery_rev += 1;
        }
        had
    }

    /// The record's command, as the older `recover` field showed it.
    pub(crate) fn recover_argv(&self) -> Option<&Vec<String>> {
        self.recovery.as_ref().map(|r| &r.command)
    }

    /// Whether the core relaunches this terminal's lost program now, at startup or later.
    pub(crate) fn relaunch_due(&self, startup: bool, now: u64) -> bool {
        match &self.recovery {
            Some(r) if self.keep => r.due(startup, now),
            _ => startup || self.restart_after_ms <= now,
        }
    }

    /// Lost, waiting out a failed attempt's delay: no program, no shell.
    pub(crate) fn recovery_waiting(&self) -> bool {
        self.keep && self.is_live() && self.pid.is_none() && self.recovery.as_ref().is_some_and(Recovery::waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::{NewTerminal, Registry};

    fn record() -> Recovery {
        Recovery::new(vec!["pi".into(), "--session".into(), "a".into()], None, BTreeMap::new(), 1)
    }

    #[test]
    fn delays_double_from_one_and_a_half_seconds_to_a_minute_and_stay() {
        let delays: Vec<u64> = (1..=9).map(delay_ms).collect();
        assert_eq!(delays, [1500, 3000, 6000, 12_000, 24_000, 48_000, 60_000, 60_000, 60_000]);
        assert_eq!(delay_ms(u32::MAX), 60_000, "no limit and no overflow");
    }

    #[test]
    fn a_failed_attempt_backs_off_and_the_tenth_in_a_row_reads_failed() {
        let mut r = record();
        for n in 1..=12u32 {
            r.launching(1000);
            r.fail(1000, RecoveryErrorKind::ExitedEarly, "x".into(), (Some(1), None), FAILED_AFTER);
            assert_eq!(r.attempts, n);
            assert_eq!(r.next_attempt_ms, Some(1000 + delay_ms(n)));
            assert_eq!(r.state, if n >= 10 { RecoveryState::Failed } else { RecoveryState::Backoff });
            assert!(!r.due(true, 1000 + delay_ms(n) - 1), "a delay is waited out even at startup");
            assert!(r.due(false, 1000 + delay_ms(n)));
        }
    }

    #[test]
    fn a_stable_program_forgets_its_failures_and_a_plain_loss_waits_only_its_grace() {
        let mut r = record();
        r.launching(0);
        r.fail(0, RecoveryErrorKind::HolderLost, "x".into(), (None, None), FAILED_AFTER);
        r.launching(10);
        r.running();
        assert_eq!((r.state, r.attempts), (RecoveryState::Running, 1), "running is not yet stable");
        r.stable(40_000);
        assert_eq!((r.attempts, r.error.is_none(), r.stable_since_ms), (0, true, Some(40_000)));
        r.lost(50_000);
        assert_eq!(r.state, RecoveryState::Armed);
        assert!(r.due(true, 50_000), "a start does not wait for the grace");
        assert!(!r.due(false, 50_000) && r.due(false, 50_000 + GRACE_MS));
    }

    #[test]
    fn an_empty_command_or_a_missing_folder_stops_a_relaunch_before_it_starts() {
        let mut r = record();
        assert!(r.precheck().is_none());
        r.folder = Some("/no/such/folder".into());
        assert_eq!(r.precheck().unwrap().0, RecoveryErrorKind::FolderMissing);
        r.command = vec![String::new()];
        assert_eq!(r.precheck().unwrap().0, RecoveryErrorKind::CommandEmpty);
    }

    #[test]
    fn the_revision_counts_changes_of_the_definition_only() {
        let mut reg = Registry::default();
        let id = reg.create(NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() }, 0).unwrap();
        let t = reg.terminals.get_mut(&id).unwrap();
        let env = BTreeMap::from([("A".to_string(), "1".to_string())]);
        assert!(t.arm_recovery(vec!["pi".into()], None, env.clone()));
        assert_eq!(t.recovery.as_ref().unwrap().revision, 1);
        assert!(!t.arm_recovery(vec!["pi".into()], None, env), "identical: no change");
        t.recovery.as_mut().unwrap().fail(5, RecoveryErrorKind::ExitedEarly, "x".into(), (None, None), 10);
        assert_eq!(t.recovery.as_ref().unwrap().revision, 1, "the core's own attempts do not count");
        assert!(t.arm_recovery_command(vec!["pi".into(), "--session".into(), "b".into()]));
        let r = t.recovery.as_ref().unwrap();
        assert_eq!((r.revision, r.env.len(), r.attempts, r.state), (2, 1, 0, RecoveryState::Armed));
        assert!(t.clear_recovery() && !t.clear_recovery());
        assert!(t.arm_recovery(vec!["pi".into()], None, BTreeMap::new()));
        assert_eq!(t.recovery.as_ref().unwrap().revision, 4, "a cleared record's revision is not reused");
    }
}
