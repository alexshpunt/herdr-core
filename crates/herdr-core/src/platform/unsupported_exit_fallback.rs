use super::{Process, Pty};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) struct PtyLease;

impl PtyLease {
    pub(crate) fn start(self, _argv: &[String], _env: &BTreeMap<String, String>, _cwd: &Path) -> io::Result<Process> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl Pty {
    pub(crate) fn pin_slave(&self) -> io::Result<PtyLease> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub(crate) struct RootCwd;

impl RootCwd {
    pub(crate) fn open(_pid: u32) -> Option<Self> {
        None
    }

    pub(crate) fn sample(&self) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
