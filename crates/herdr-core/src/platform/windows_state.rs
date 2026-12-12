//! Whether the environment moves the core's state away from where Windows keeps it.

use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::TOKEN_QUERY;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

/// The account's profile folder, from the account database through the
/// process token. `USERPROFILE`, `LOCALAPPDATA` and the shell's own folder
/// lookup all follow the environment, which a test or a stand points elsewhere.
fn account_profile() -> Option<PathBuf> {
    use std::os::windows::io::AsRawHandle;
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token.cast());
        let mut len = 0;
        GetUserProfileDirectoryW(token.as_raw_handle() as HANDLE, std::ptr::null_mut(), &mut len);
        let mut buf = vec![0u16; len as usize];
        if len == 0 || GetUserProfileDirectoryW(token.as_raw_handle() as HANDLE, buf.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        buf.truncate(buf.iter().position(|&c| c == 0).unwrap_or(buf.len()));
        String::from_utf16(&buf).ok().map(PathBuf::from)
    }
}

/// Where the state would be with no environment overrides at all.
fn account_state_home() -> Option<PathBuf> {
    account_profile().map(|profile| profile.join(r"AppData\Local"))
}

/// `XDG_STATE_HOME`, else `LOCALAPPDATA`, else the profile's `AppData\Local`,
/// is not the account's own Local AppData folder.
pub fn state_moved_from_default() -> bool {
    let chosen = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| super::data_dirs().0, PathBuf::from);
    state_is_moved(&chosen, account_state_home().as_deref())
}

fn state_is_moved(chosen: &Path, default: Option<&Path>) -> bool {
    // A failed profile lookup cannot prove that the default endpoint is safe.
    default.is_none_or(|default| !same_folder(chosen, default))
}

/// The same folder however it is spelled: case, slashes, 8.3 short names.
fn same_folder(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| p.to_string_lossy().replace('/', r"\").trim_end_matches('\\').to_lowercase();
    if plain(a) == plain(b) {
        return true;
    }
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if plain(&a) == plain(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_the_same_however_it_is_spelled() {
        assert!(same_folder(Path::new(r"C:\Users\A\AppData\Local"), Path::new("c:/users/a/appdata/local/")));
        assert!(!same_folder(Path::new(r"C:\Users\A\AppData\Local"), Path::new(r"C:\Users\B\AppData\Local")));
    }

    #[test]
    fn an_unknown_account_profile_does_not_allow_implicit_default_use() {
        assert!(state_is_moved(Path::new(r"C:\scratch"), None));
    }

    #[test]
    fn the_account_profile_is_found() {
        // Its independence of USERPROFILE is covered end to end by tests/foreign_state.rs.
        assert!(account_profile().is_some_and(|p| p.is_absolute()));
    }
}
