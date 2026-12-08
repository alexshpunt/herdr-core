//! Reuse an existing Linux PTY after the session leader dies.

use super::Process;
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};

/// Keeps the master reader from seeing EIO between the two session leaders.
/// Save the initial termios, not the root's possibly raw or stopped mode.
pub(crate) struct PtyLease {
    slave: File,
    initial_mode: libc::termios,
}

impl PtyLease {
    pub(super) fn initial_mode(slave: &File) -> io::Result<libc::termios> {
        let mut mode = MaybeUninit::uninit();
        if unsafe { libc::tcgetattr(slave.as_raw_fd(), mode.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { mode.assume_init() })
    }

    pub(super) fn new(slave: File, initial_mode: libc::termios) -> Self {
        Self { slave, initial_mode }
    }

    pub(super) fn open(master: &File, initial_mode: libc::termios) -> io::Result<Self> {
        // This is the peer in this PTY's devpts instance, not a path lookup in
        // the holder's mount namespace.
        let fd = unsafe {
            libc::ioctl(master.as_raw_fd(), libc::TIOCGPTPEER, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self::new(unsafe { File::from_raw_fd(fd) }, initial_mode))
    }

    pub(crate) fn start(self, argv: &[String], env: &BTreeMap<String, String>, cwd: &Path) -> io::Result<Process> {
        let fd = self.slave.as_raw_fd();
        // Keep output/history, but drop the previous root's unconsumed input.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &self.initial_mode) } < 0
            || unsafe { libc::tcflush(fd, libc::TCIFLUSH) } < 0
            || unsafe { libc::tcflow(fd, libc::TCOON) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        super::unix::spawn_on_slave(argv, env, cwd, self.slave)
    }
}

/// A procfs directory pins the original root's identity even if its PID is
/// reused. Cwd can't be read after exit; keep the most recent good sample.
pub(crate) struct RootCwd(File);

impl RootCwd {
    pub(crate) fn open(pid: u32) -> Option<Self> {
        File::open(format!("/proc/{pid}")).ok().map(Self)
    }

    pub(crate) fn sample(&self) -> io::Result<PathBuf> {
        std::fs::read_link(format!("/proc/self/fd/{}/cwd", self.0.as_raw_fd()))
    }
}
