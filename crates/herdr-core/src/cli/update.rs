//! `hc update`: swap this hc for another build, keep the terminals running.

use super::*;

/// Bootstrap an update of an installation whose existing executable predates
/// the SSH handoff. The staged executable performs the swap itself so that it
/// can prepare the waiter only after validation and a successful swap.
pub(super) fn update_installed(exe: &std::ffi::OsStr, from: &std::ffi::OsStr) -> Result<i32, RpcError> {
    let dest = std::path::Path::new(exe).canonicalize().map_err(|error| RpcError::internal(error.to_string()))?;
    let was = version_of(&dest)
        .ok_or_else(|| RpcError::new("refused", format!("{} is not a working hc", dest.display()), ""))?;
    client::set_update_exe(&dest)?;
    update_to(&Paths::from_env()?, std::path::Path::new(from), false, &dest, was)?;
    Ok(0)
}

/// What a binary says it is (`hc 0.2.0`), if it is a working hc.
pub(super) fn version_of(path: &std::path::Path) -> Option<String> {
    let out = std::process::Command::new(path).arg("--version").stdin(std::process::Stdio::null()).output().ok()?;
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && v.starts_with("hc ")).then_some(v)
}

/// A numeric release or one exact fork build.
pub(super) fn release_version(s: &str) -> Result<String, String> {
    crate::releases::version_parts(s)
        .map(|_| s.into())
        .ok_or_else(|| format!("expected a release like 0.1.4, got {s:?}"))
}

/// Fork builds of the same upstream release follow their numeric build number.
pub(super) fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| crate::releases::version_parts(v.strip_prefix("hc ")?);
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a < b)
}

/// The installed binary can be current while a core started before it was
/// replaced is still running. Do not start a core just to check its version.
pub(super) fn up_to_date(paths: &Paths, release: &str, human: String, hold: bool) -> Result<Out, RpcError> {
    let this = format!("hc {}", env!("CARGO_PKG_VERSION"));
    let mut out = Out { json: json!({"release": release, "now": this, "updated": false}), human };
    if let Some(stream) = client::connect_existing_checked(paths)? {
        let status = client::call(&stream, "server.status", json!({}))?;
        let running = format!("hc {}", status["version"].as_str().unwrap_or_default());
        if older(&running, &this) || (hold && older(&this, &running)) {
            let exe = std::env::current_exe().map_err(|error| RpcError::internal(error.to_string()))?;
            let status = match restart_existing(paths, &stream, json!({}), &exe)? {
                Some(status) => status,
                None => call(paths, "server.status", json!({}))?,
            };
            out.json["restarted"] = true.into();
            out.json["pid"] = status["pid"].clone();
            out.human.push_str(&format!("; core restarted (pid {}), terminals kept", status["pid"]));
        }
    }
    Ok(out)
}

/// Swaps the binary this hc runs from for `from`, then restarts the core
/// the planned way: every terminal keeps running. One swap path, for people
/// and for apps that bundle hc.
pub(super) fn update(paths: &Paths, from: &std::path::Path, force: bool) -> Result<Out, RpcError> {
    let dest = std::env::current_exe().and_then(|e| e.canonicalize()).map_err(|e| RpcError::internal(e.to_string()))?;
    update_to(paths, from, force, &dest, format!("hc {}", env!("CARGO_PKG_VERSION")))
}

fn update_to(
    paths: &Paths,
    from: &std::path::Path,
    force: bool,
    dest: &std::path::Path,
    was: String,
) -> Result<Out, RpcError> {
    let source = crate::platform::update_source(from);
    let from = source.as_path();
    let refused = |why: String, hint: &str| RpcError::new("refused", why, hint);
    let shown = dest.display().to_string();
    if let Some(manager) = client::installed_by_path(dest) {
        let how = match manager {
            "homebrew" => "brew upgrade herdr-core",
            "nix" => "update it in your Nix configuration",
            "mise" => "mise upgrade herdr-core",
            _ => {
                return Err(refused(
                    format!("{} isn't writable by you", dest.parent().unwrap().display()),
                    "update herdr-core the way it was installed (package manager, or sudo)",
                ));
            }
        };
        return Err(refused(format!("{shown} belongs to {manager}"), how));
    }
    let now = version_of(from).ok_or_else(|| refused(format!("{} is not a working hc", from.display()), ""))?;
    if older(&now, &was) && !force {
        return Err(refused(format!("{now} is older than this {was}"), "--force to go back anyway"));
    }
    // Staged beside it, checked, then swapped in: never a half-written hc.
    crate::platform::swap_in(from, dest, |staged| version_of(staged).as_deref() == Some(now.as_str())).map_err(
        |e| match (e.kind(), crate::platform::bundle_update_hint()) {
            (std::io::ErrorKind::InvalidData, _) => refused(format!("the copy of {} does not run", from.display()), ""),
            (std::io::ErrorKind::InvalidInput, Some(hint)) => refused(e.to_string(), hint),
            _ => RpcError::internal(format!("cannot replace {shown}: {e}")),
        },
    )?;
    let (restarted, handoff_status) = match client::connect_existing_checked(paths)? {
        Some(stream) => (true, restart_existing(paths, &stream, json!({}), dest)?),
        None => (false, None),
    };
    let status = match handoff_status {
        Some(status) => {
            if status["version"].as_str() != now.strip_prefix("hc ") {
                return Err(RpcError::new(
                    "unavailable",
                    "the restarted core has an unexpected version",
                    "check the installed core before retrying",
                ));
            }
            status
        }
        None => call(paths, "server.status", json!({}))?,
    };
    let human = format!(
        "{shown}: {was} -> {now}; core running again (pid {}), terminals kept{}",
        status["pid"],
        crate::platform::privacy_upgrade_notice(dest)
    );
    Ok(Out {
        json: json!({"path": shown, "was": was, "now": now, "restarted": restarted, "pid": status["pid"]}),
        human,
    })
}
