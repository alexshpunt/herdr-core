//! Holder-owned one-shot replacement. It works without a core connection.

use super::{Holder, Input, State, Term, proto};
use crate::exit_fallback::Record;
use crate::platform::{self, Process, PtyLease, RootCwd};
use proto::{Exit, FallbackAction, FallbackControl, FallbackPlan, FallbackReply, FallbackStarted};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Fallback {
    armed: Option<Armed>,
    pause: Option<Pause>,
    stopping: bool,
    ready: Option<(Instant, u64)>,
    pub(super) started: Option<FallbackStarted>,
}

struct Armed {
    plan: FallbackPlan,
    since: Instant,
    /// Dropped if this exit cannot fall back, without changing the saved policy.
    lease: Option<PtyLease>,
    observer: Option<RootCwd>,
    last_cwd: Option<PathBuf>,
}

enum Pause {
    Preparing { since: Instant, timeout: Duration },
    Committed,
    Inherited,
}

impl Armed {
    fn cwd(&self, original: &str) -> PathBuf {
        [self.last_cwd.as_deref(), Some(Path::new(original)), self.plan.env.get("HOME").map(Path::new)]
            .into_iter()
            .flatten()
            .find(|path| path.is_dir())
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf()
    }

    fn refresh(&mut self) -> io::Result<()> {
        let observer = self.observer.as_ref().ok_or_else(|| io::Error::other("the root cwd is unavailable"))?;
        self.last_cwd = Some(observer.sample()?);
        Ok(())
    }
}

impl Fallback {
    pub(super) fn new(plan: Option<FallbackPlan>, lease: Option<PtyLease>, pid: u32, inherited_fence: bool) -> Self {
        let mut fallback = Self { pause: inherited_fence.then_some(Pause::Inherited), ..Self::default() };
        if let Some(plan) = plan {
            fallback.arm(plan, lease.expect("armed terminal has a PTY lease"), pid);
        }
        fallback
    }

    fn arm(&mut self, plan: FallbackPlan, lease: PtyLease, pid: u32) {
        if plan.paused && self.pause.is_none() {
            self.pause = Some(Pause::Committed);
        }
        let mut armed = Armed {
            plan,
            since: Instant::now(),
            lease: Some(lease),
            observer: RootCwd::open(pid),
            last_cwd: self.armed.as_mut().and_then(|a| a.last_cwd.take()),
        };
        let _ = armed.refresh(); // sample opportunistically; a root can exit before the first read
        self.armed = Some(armed);
    }

    pub(super) fn record(&self) -> Option<Record> {
        self.armed.as_ref().map(|a| a.plan.record.clone())
    }

    pub(super) fn ready_ms(&self) -> Option<u64> {
        self.ready.map(|(_, ms)| ms)
    }

    pub(super) fn sample(&mut self) {
        if let Some(armed) = &mut self.armed {
            let _ = armed.refresh(); // retain the earlier sample on a transient error or process exit
        }
    }

    pub(super) fn stop(&mut self) {
        self.stopping = true;
        if let Some(armed) = &mut self.armed {
            armed.lease = None;
        }
    }

    /// Check suppression at exit, not after the output drain (a prepare
    /// timeout or recovery delay may elapse while the old bytes are queued).
    pub(super) fn root_exited(&mut self, at: Instant) -> bool {
        if self.ready.is_some_and(|(ready, _)| ready > at) {
            self.ready = None;
        }
        let paused = match self.pause {
            Some(Pause::Preparing { since, timeout }) => at.duration_since(since) < timeout,
            Some(Pause::Committed) => true,
            // Readiness belongs to this launch, not to the root that committed the fence.
            Some(Pause::Inherited) => self.ready.is_none(),
            None => false,
        };
        let Some(armed) = &mut self.armed else { return false };
        let too_early =
            self.ready.is_none() && at.duration_since(armed.since) < Duration::from_millis(armed.plan.delay_ms);
        if self.stopping || paused || too_early {
            armed.lease = None;
        }
        armed.observer = None;
        armed.lease.is_some()
    }
}

impl Term {
    fn control_fallback(&mut self, action: FallbackAction) -> io::Result<Option<u64>> {
        let fallback = &mut self.fallback;
        if fallback.stopping {
            return Err(io::Error::other("the terminal is stopping"));
        }
        match action {
            FallbackAction::Set(Some(plan)) => {
                if self.reader_done {
                    return Err(io::Error::other("the PTY is closed"));
                }
                let lease = match fallback.armed.as_mut().and_then(|a| a.lease.take()) {
                    Some(lease) => lease,
                    None => self.pty.pin_slave()?,
                };
                fallback.arm(plan, lease, self.pid);
            }
            FallbackAction::Set(None) => fallback.armed = None,
            FallbackAction::Refresh => {
                fallback.armed.as_mut().ok_or_else(|| io::Error::other("no exit fallback is armed"))?.refresh()?;
            }
            FallbackAction::Ready => {
                let armed = fallback.armed.as_mut().ok_or_else(|| io::Error::other("no exit fallback is armed"))?;
                let (_, ms) = *fallback.ready.get_or_insert_with(|| (Instant::now(), crate::runtime::now_ms()));
                let _ = armed.refresh();
                return Ok(Some(ms));
            }
            FallbackAction::Pause(timeout) => {
                fallback.pause = Some(match timeout {
                    Some(ms) => Pause::Preparing { since: Instant::now(), timeout: Duration::from_millis(ms) },
                    None => Pause::Committed,
                });
            }
            FallbackAction::Unpause => fallback.pause = None,
            FallbackAction::AcceptInput => self.input_ready = true,
        }
        Ok(None)
    }

    fn start_fallback(&mut self, old_exit: Exit) -> io::Result<Option<Process>> {
        let Some(armed) = self.fallback.armed.as_mut() else { return Ok(None) };
        let Some(lease) = armed.lease.take() else { return Ok(None) };
        let cwd = armed.cwd(&self.cwd);
        if self.reader_done {
            return Err(io::Error::other("the PTY reader has closed"));
        }
        let input = Input::new(&self.pty)?;
        std::mem::replace(&mut self.input, input).retire();
        self.input_ready = false;
        // The plan's PWD was set at arm time; the root may have chdir'd since.
        if let Some(path) = cwd.to_str() {
            armed.plan.env.insert("PWD".into(), path.into());
        } else {
            armed.plan.env.remove("PWD");
        }
        let child = lease.start(&armed.plan.record.argv, &armed.plan.env, &cwd)?;
        let Armed { plan, .. } = self.fallback.armed.take().expect("fallback just started");
        let cwd = cwd.to_string_lossy().into_owned();
        self.fallback.started = Some(FallbackStarted {
            pid: child.id(),
            previous_pid: self.pid,
            exit: old_exit,
            cwd: cwd.clone(),
            argv: plan.record.argv,
            identity: plan.identity,
            raw_offset: self.raw_offset + self.tail.len() as u64,
        });
        self.pid = child.id();
        self.cwd = cwd;
        self.root_exited = false;
        self.fallback.pause = None;
        self.fallback.ready = None;
        self.processes.clear();
        Ok(Some(child))
    }
}

impl Holder {
    pub(super) fn fallback_control(&self, st: &mut State, id: u32, control: FallbackControl) {
        let FallbackControl { request, pid, action } = control;
        let result = if !platform::EXIT_FALLBACK_SUPPORTED {
            Err(io::ErrorKind::Unsupported.into())
        } else if let Some(term) = st.terms.get_mut(&id).filter(|t| t.pid == pid && !t.root_exited) {
            term.control_fallback(action)
        } else {
            Err(io::Error::other("the root process changed"))
        };
        if let Some(request) = request {
            let (ready_ms, error) = match result {
                Ok(ms) => (ms, None),
                Err(error) => (None, Some(error.to_string())),
            };
            let reply = FallbackReply { request, error, ready_ms };
            self.to_core(st, &proto::json_frame(proto::FALLBACK_CONTROL_IS, id, &reply));
        }
    }

    pub(super) fn start_fallback(&self, st: &mut State, id: u32, exit: Exit) -> io::Result<Option<Process>> {
        let term = st.terms.get_mut(&id).expect("exited terminal is still held");
        if st.core.as_ref().is_some_and(|core| !core.exit_fallback) {
            // A downgraded core cannot adopt a new root or acknowledge input.
            term.fallback.stop();
            return Ok(None);
        }
        let Some(child) = term.start_fallback(exit)? else { return Ok(None) };
        let started = term.fallback.started.as_ref().expect("new root recorded");
        let frame = proto::json_frame(proto::FALLBACK_STARTED, id, started);
        self.to_core(st, &frame);
        // Unlike RIS, the mode reset leaves main-screen content and scrollback
        // intact. Cancel a partial escape first, then clear the title and
        // hyperlink and disable Win32 input. The pump queues prompt bytes after it.
        let reset = [b"\x18\x1b]0;\x1b\\\x1b]8;;\x1b\\\x1b[?9001l".as_slice(), crate::attach::RESET].concat();
        self.pty_output(st, id, &reset);
        Ok(Some(child))
    }
}
