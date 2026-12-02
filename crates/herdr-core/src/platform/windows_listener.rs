//! The async named-pipe endpoint that accepts RPC connections.

use super::windows::pipe_security;
use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;

pub type AsyncRead = tokio::io::ReadHalf<NamedPipeServer>;
pub type AsyncWrite = tokio::io::WriteHalf<NamedPipeServer>;

// Duplex named pipes cannot half-close: read EOF means the client disconnected.
pub async fn reply_closed(_read: &AsyncRead) {}

pub struct AsyncListener {
    name: PathBuf,
    next: NamedPipeServer,
}

impl AsyncListener {
    /// Pipes are made inside the runtime; this only names it.
    pub fn bind(path: &Path) -> io::Result<PathBuf> {
        Ok(path.to_path_buf())
    }

    pub fn serve(name: PathBuf) -> io::Result<AsyncListener> {
        let next = Self::create(&name, true)?;
        Ok(AsyncListener { name, next })
    }

    fn create(name: &Path, first: bool) -> io::Result<NamedPipeServer> {
        let mut options = ServerOptions::new();
        options.first_pipe_instance(first).reject_remote_clients(true);
        unsafe { options.create_with_security_attributes_raw(name, pipe_security()? as *mut c_void) }
    }

    pub async fn accept(&mut self) -> io::Result<(AsyncRead, AsyncWrite, Option<u32>)> {
        self.next.connect().await?;
        let connected = std::mem::replace(&mut self.next, Self::create(&self.name, false)?);
        let mut pid = 0;
        let known = unsafe { GetNamedPipeClientProcessId(connected.as_raw_handle(), &mut pid) } != 0;
        let (read, write) = tokio::io::split(connected);
        Ok((read, write, known.then_some(pid)))
    }
}
