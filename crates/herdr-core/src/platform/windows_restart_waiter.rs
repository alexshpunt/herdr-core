//! One-shot interactive handoff for a restart requested from an SSH login.
//!
//! Task Scheduler owns the waiter, so it survives the SSH job. A named event
//! is only a readiness signal, not an authentication boundary: another process
//! running as this user can spoof it and cause a denial of service.

use crate::rpc::RpcError;
use serde::{Deserialize, Serialize};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree, SetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::*;

const LIFETIME_SECS: u64 = 120;
const READY_MS: u32 = 20_000;
const SCHEDULER_WAIT: Duration = Duration::from_secs(20);

#[derive(Serialize, Deserialize)]
struct Handoff {
    pid: u32,
    start: u64,
    expires: u64,
    event: String,
    installed: String,
    cwd: String,
    env: Vec<(String, Option<String>)>,
}

fn failure(message: impl std::fmt::Display) -> RpcError {
    RpcError::new(
        "unavailable",
        format!("cannot prepare an interactive Windows restart: {message}"),
        "run 'hc server restart' from a desktop terminal on that machine",
    )
}

fn now() -> io::Result<u64> {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).map_err(io::Error::other)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn open_process(pid: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn alive(handle: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

fn require_unelevated(handle: &OwnedHandle) -> io::Result<()> {
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(handle.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if elevation.TokenIsElevated != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the old core is elevated"));
    }
    Ok(())
}

fn process_session(pid: u32) -> io::Result<u32> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

fn process_identity(pid: u32, user: &str) -> io::Result<u64> {
    match super::resume_process(pid) {
        super::ProcessState::Alive(process) if process.user == user => Ok(process.identity.start),
        _ => Err(io::Error::other("the old core is gone or belongs to a different user")),
    }
}

/// The desktop helper must signal an event created by an elevated SSH caller.
/// Its medium integrity label deliberately allows the same user's desktop
/// processes to modify it; it never carries secrets or confers authority.
fn create_event(name: &str, user: &str) -> io::Result<OwnedHandle> {
    let sddl = wide(&format!("D:P(A;;GA;;;SY)(A;;GA;;;{user})S:(ML;;NRNW;;;ME)"));
    let mut descriptor = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    unsafe { SetLastError(0) };
    let handle = unsafe { CreateEventW(&attributes, 1, 0, wide(name).as_ptr()) };
    let error = unsafe { GetLastError() };
    unsafe { LocalFree(descriptor.cast()) };
    if handle.is_null() {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if error == ERROR_ALREADY_EXISTS {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "restart event already exists"));
    }
    Ok(handle)
}

pub(crate) struct RestartWaiter {
    cancel: OwnedHandle,
}

impl RestartWaiter {
    /// Cancel only on a definite RPC refusal, never on a lost connection.
    pub(crate) fn cancel(&self) -> io::Result<()> {
        if unsafe { SetEvent(self.cancel.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
/// Returns `Some` only once a waiter in the old core's interactive session has
/// verified its identity and holds an open handle to that exact process.
pub(crate) fn start_restart_waiter(
    status: &serde_json::Value,
    installed: &Path,
) -> Result<Option<RestartWaiter>, RpcError> {
    if !super::SSH_LOGIN.iter().any(|key| std::env::var_os(key).is_some()) {
        return Ok(None);
    }
    let pid = status["pid"].as_u64().and_then(|p| u32::try_from(p).ok()).ok_or_else(|| failure("missing core PID"))?;
    let user = match super::resume_process(std::process::id()) {
        super::ProcessState::Alive(process) => process.user,
        _ => return Err(failure("cannot identify the SSH user")),
    };
    let old = open_process(pid).map_err(failure)?;
    require_unelevated(&old).map_err(failure)?;
    let start = process_identity(pid, &user).map_err(failure)?;
    if !alive(&old) {
        return Err(failure("the old core exited before the waiter was prepared"));
    }

    let mut random = [0u8; 16];
    super::random_bytes(&mut random);
    let nonce: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let event_name = format!("Global\\herdr-restart-{nonce}");
    let event = create_event(&event_name, &user).map_err(failure)?;
    let cancel = create_event(&format!("{event_name}-cancel"), &user).map_err(failure)?;
    let waiter = RestartWaiter { cancel };
    let installed = installed.to_str().ok_or_else(|| failure("the installed path is not valid Unicode"))?.to_owned();
    let mut env = Vec::new();
    for key in ["HC_SESSION", "HC_SOCKET", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR"] {
        let value = std::env::var_os(key)
            .map(|v| v.into_string().map_err(|_| failure(format!("{key} is not valid Unicode"))))
            .transpose()?;
        env.push((key.to_owned(), value));
    }
    let cwd = std::env::current_dir()
        .map_err(failure)?
        .into_os_string()
        .into_string()
        .map_err(|_| failure("the working directory is not valid Unicode"))?;
    let handoff = Handoff {
        pid,
        start,
        expires: now().map_err(failure)? + LIFETIME_SECS,
        event: event_name,
        installed,
        cwd,
        env,
    };
    if let Err(error) = schedule(&user, &nonce, &handoff) {
        let _ = waiter.cancel();
        return Err(failure(error));
    }
    let handles: [HANDLE; 2] = [old.as_raw_handle(), event.as_raw_handle()];
    let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, READY_MS) };
    if result != WAIT_OBJECT_0 + 1 || !alive(&old) {
        let _ = waiter.cancel();
        return Err(failure("the interactive waiter did not become ready while the old core was running"));
    }
    Ok(Some(waiter))
}

fn ps_quote(value: &str) -> String {
    let mut quoted = String::from("'");
    for c in value.chars() {
        if matches!(c, '\'' | '‘' | '’' | '‚' | '‛') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

fn schedule(user: &str, nonce: &str, handoff: &Handoff) -> io::Result<()> {
    let payload = serde_json::to_vec(handoff).map_err(io::Error::other)?;
    let payload: String = payload.iter().map(|b| format!("{b:02x}")).collect();
    if payload.len() > 20_000 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "restart handoff is too large"));
    }
    let name = format!("herdr-restart-{nonce}");
    let start = handoff.expires - LIFETIME_SECS - 60;
    // The trigger is already in the past and StartWhenAvailable is false. Its
    // end boundary lets Scheduler remove the task even if the SSH client dies.
    // The updater may already have renamed its own executable. The installed
    // path is stable and points at the replacement before we request restart.
    let helper = handoff.installed.as_str();
    let script = format!(
        r#"$ErrorActionPreference='Stop'
$name={name}; $exe=[Security.SecurityElement]::Escape({exe}); $user=[Security.SecurityElement]::Escape({user})
$start=[DateTimeOffset]::FromUnixTimeSeconds({start}).UtcDateTime.ToString('yyyy-MM-ddTHH:mm:ssZ')
$end=[DateTimeOffset]::FromUnixTimeSeconds({end}).UtcDateTime.ToString('yyyy-MM-ddTHH:mm:ssZ')
$xml=@"
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task"><Triggers><TimeTrigger><StartBoundary>$start</StartBoundary><EndBoundary>$end</EndBoundary><Enabled>true</Enabled></TimeTrigger></Triggers><Principals><Principal id="Author"><UserId>$user</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals><Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>false</StartWhenAvailable><AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><ExecutionTimeLimit>PT2M</ExecutionTimeLimit><DeleteExpiredTaskAfter>PT0S</DeleteExpiredTaskAfter></Settings><Actions Context="Author"><Exec><Command>$exe</Command><Arguments>__restart-waiter {payload}</Arguments></Exec></Actions></Task>
"@
try {{ Register-ScheduledTask -TaskName $name -Xml $xml | Out-Null; Start-ScheduledTask -TaskName $name }} catch {{ Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue; throw }}
"#,
        name = ps_quote(&name),
        exe = ps_quote(helper),
        user = ps_quote(user),
        end = handoff.expires
    );
    if script.encode_utf16().count() > 25_000 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "restart handoff is too large"));
    }
    let root = std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot is missing"))?;
    let powershell = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(powershell)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other("Task Scheduler rejected the interactive waiter"))
            };
        }
        if started.elapsed() >= SCHEDULER_WAIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Task Scheduler did not respond"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Runs before normal CLI parsing; malformed or expired internal invocations fail closed.
pub(crate) fn restart_waiter_startup() -> Option<i32> {
    let mut args = std::env::args_os();
    args.next();
    if args.next().as_deref() != Some(std::ffi::OsStr::new("__restart-waiter")) {
        return None;
    }
    let result = args
        .next()
        .and_then(|s| s.into_string().ok())
        .and_then(|s| decode(&s))
        .filter(|_| args.next().is_none())
        .and_then(|payload| serde_json::from_slice::<Handoff>(&payload).ok())
        .and_then(|handoff| run_waiter(handoff).ok());
    Some(if result.is_some() { 0 } else { 1 })
}

fn decode(input: &str) -> Option<Vec<u8>> {
    if input.len() > 20_000 || !input.len().is_multiple_of(2) || !input.is_ascii() {
        return None;
    }
    input
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            let digit = |b: u8| (b as char).to_digit(16).map(|n| n as u8);
            Some(digit(c[0])? * 16 + digit(c[1])?)
        })
        .collect()
}

fn run_waiter(handoff: Handoff) -> io::Result<()> {
    let current = now()?;
    if handoff.expires <= current || handoff.expires - current > LIFETIME_SECS {
        return Err(io::Error::other("expired restart handoff"));
    }
    let user = super::resume_user().ok_or_else(|| io::Error::other("waiter is elevated"))?;
    let old = open_process(handoff.pid)?;
    require_unelevated(&old)?;
    // Resolve any relative state paths exactly as the SSH caller did, and fail
    // before signalling readiness if the desktop account cannot enter it.
    std::env::set_current_dir(&handoff.cwd)?;
    if process_identity(handoff.pid, &user)? != handoff.start
        || process_session(handoff.pid)? != process_session(std::process::id())?
        || !alive(&old)
    {
        return Err(io::Error::other("old core identity or interactive session changed"));
    }
    let cancel = unsafe { OpenEventW(SYNCHRONIZE, 0, wide(&format!("{}-cancel", handoff.event)).as_ptr()) };
    if cancel.is_null() {
        return Err(io::Error::last_os_error());
    }
    let cancel = unsafe { OwnedHandle::from_raw_handle(cancel) };
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide(&handoff.event).as_ptr()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    let event = unsafe { OwnedHandle::from_raw_handle(event) };
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let remaining = handoff.expires.saturating_sub(now()?).saturating_mul(1000).min(u32::MAX as u64) as u32;
    let handles: [HANDLE; 2] = [cancel.as_raw_handle(), old.as_raw_handle()];
    if unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, remaining) } != WAIT_OBJECT_0 + 1
        || now()? >= handoff.expires
    {
        return Err(io::Error::other("restart handoff timed out"));
    }
    let mut cmd = Command::new(&handoff.installed);
    cmd.args(["server", "start"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for key in super::SSH_LOGIN {
        cmd.env_remove(key);
    }
    for (key, value) in handoff.env {
        if !["HC_SESSION", "HC_SOCKET", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR"].contains(&key.as_str())
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid handoff environment"));
        }
        match value {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    if !cmd.status()?.success() {
        return Err(io::Error::other("interactive core startup failed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_payload_round_trips_and_rejects_bad_hex() {
        let data = Handoff {
            pid: 42,
            start: 17,
            expires: 123,
            event: "Global\\herdr-restart-123".into(),
            installed: "C:\\Users\\A B\\hc.exe".into(),
            cwd: "C:\\Users\\A B".into(),
            env: vec![("HC_SESSION".into(), Some("é".into())), ("HC_SOCKET".into(), None)],
        };
        let json = serde_json::to_vec(&data).unwrap();
        let encoded: String = json.iter().map(|b| format!("{b:02x}")).collect();
        let decoded: Handoff = serde_json::from_slice(&decode(&encoded).unwrap()).unwrap();
        assert_eq!(decoded.installed, data.installed);
        assert_eq!(decoded.env, data.env);
        assert_eq!(decoded.start, data.start);
        assert!(decode("0").is_none());
        assert!(decode("zz").is_none());
        assert!(decode("é").is_none());
    }

    #[test]
    fn expired_handoff_never_signals_or_starts_a_core() {
        let data = Handoff {
            pid: std::process::id(),
            start: 0,
            expires: now().unwrap().saturating_sub(1),
            event: "Global\\unused-test-event".into(),
            installed: "missing-test-binary".into(),
            cwd: ".".into(),
            env: vec![],
        };
        assert!(run_waiter(data).is_err());
    }

    #[test]
    fn cancellation_guard_signals_a_waiter() {
        let raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!raw.is_null());
        let guard = RestartWaiter { cancel: unsafe { OwnedHandle::from_raw_handle(raw) } };
        assert_eq!(unsafe { WaitForSingleObject(raw, 0) }, WAIT_TIMEOUT);
        guard.cancel().unwrap();
        assert_eq!(unsafe { WaitForSingleObject(raw, 0) }, WAIT_OBJECT_0);
    }

    #[test]
    fn powershell_literals_escape_ascii_and_smart_quotes() {
        assert_eq!(ps_quote("a'b’c"), "'a''b’’c'");
    }
}
