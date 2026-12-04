use std::{path::Path, process::Command, sync::mpsc::SyncSender, time::Duration};

use moxidize_core::{
    action::install::{InstallParameters, InstallWithErrorParameters},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{
    common::{CancellationToken, StateEffect},
    db::TrackedInstaller,
};

use super::shared;
use crate::actions::process::run_bounded;

/// Upper bound for the package-metadata queries run around an install.
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound for the uninstall that cleans up a tracked installer on a phase change.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(300);

pub fn execute_install(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallParameters = parameters.try_into()?;
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    let package = package_of(&file_location, token);
    let status = run_installer(
        &file_location,
        &parameters.parameters,
        false,
        parameters.upgrade,
        parameters.timeout,
        token,
    )?;
    if status != 0 {
        return Err(MoxidizeError::Other(format!(
            "Installer exited with status {}",
            status
        )));
    }
    let tracked = TrackedInstaller {
        package,
        ..TrackedInstaller::new(parameters.installer.clone())
    };
    shared::record_install(effects_tx, tracked, parameters.upgrade, parameters.replaces);
    log::info!("Installed {}", parameters.installer);
    Ok(())
}

pub fn execute_uninstall(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallParameters = parameters.try_into()?;
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    let status = run_installer(
        &file_location,
        &parameters.parameters,
        true,
        false,
        parameters.timeout,
        token,
    )?;
    if status != 0 {
        return Err(MoxidizeError::Other(format!(
            "Uninstaller exited with status {}",
            status
        )));
    }
    log::info!("Uninstalled {}", parameters.installer);
    Ok(())
}

pub fn execute_install_with_error(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallWithErrorParameters = parameters.try_into()?;
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    let status = run_installer(
        &file_location,
        &parameters.parameters,
        false,
        false,
        parameters.timeout,
        token,
    )?;
    if status != parameters.error {
        return Err(MoxidizeError::Other(format!(
            "Expected installer exit code {} but got {}",
            parameters.error, status
        )));
    }
    Ok(())
}

pub fn cleanup_tracked_installer(tracked: &TrackedInstaller) -> MoxidizeResult<()> {
    // Runs synchronously on the main loop during a phase transition, not on a
    // spawn_action background thread — there's nothing external to cancel it.
    let token = CancellationToken::new();
    let (file_location, log_location) = shared::download_for_cleanup(&tracked.installer, &token)?;
    let result = run_installer(
        &file_location,
        &Default::default(),
        true,
        false,
        CLEANUP_TIMEOUT,
        &token,
    )
    .map(|_| ());
    shared::remove_cleanup_files(&file_location, &log_location);
    result
}

/// Runs `cmd` to completion within `timeout`, stopping early when `token` is cancelled,
/// and returns its exit code (-1 when a signal ended it).
fn run_command(
    cmd: std::process::Command,
    timeout: Duration,
    token: &CancellationToken,
) -> MoxidizeResult<i32> {
    let output = run_bounded(cmd, timeout, token, false)?;
    Ok(output.code.unwrap_or(-1))
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mut permissions = meta.permissions();
        permissions.set_mode(permissions.mode() | 0o111);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

fn run_installer(
    path: &Path,
    parameters: &std::collections::BTreeMap<String, String>,
    uninstall: bool,
    upgrade: bool,
    timeout: Duration,
    token: &CancellationToken,
) -> MoxidizeResult<i32> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let cmd = match ext.as_str() {
        "deb" if uninstall => {
            let mut cmd = Command::new("dpkg");
            cmd.arg("--remove").arg(package_name_from_deb(path, token));
            cmd
        }
        "rpm" if uninstall => {
            let mut cmd = Command::new("rpm");
            cmd.arg("-e").arg(package_name_from_rpm(path, token));
            cmd
        }
        "deb" | "rpm" => {
            let (program, args) =
                package_install_command(&ext, path, upgrade).expect("only deb and rpm");
            let mut cmd = Command::new(program);
            cmd.args(args);
            cmd
        }
        "sh" | "run" => {
            make_executable(path);
            let mut cmd = Command::new(path);
            if uninstall {
                cmd.arg("--uninstall");
            }
            // Pass parameters as environment variables to avoid injection
            for (k, v) in parameters {
                cmd.env(k, v);
            }
            cmd
        }
        "appimage" => {
            if uninstall {
                std::fs::remove_file(path)
                    .map_err(|e| MoxidizeError::Other(format!("AppImage remove failed: {}", e)))?;
                return Ok(0);
            }
            make_executable(path);
            Command::new(path)
        }
        _ => {
            // Generic: make executable and run directly to avoid shell injection
            make_executable(path);
            let mut cmd = Command::new(path);
            for (k, v) in parameters {
                cmd.arg(format!("{}={}", k, v));
            }
            cmd
        }
    };
    run_command(cmd, timeout, token)
}

/// Output of a short query command (package metadata), bounded like any other process.
fn query(cmd: Command, token: &CancellationToken) -> Option<String> {
    let out = run_bounded(cmd, QUERY_TIMEOUT, token, true).ok()?;
    out.success
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Program and arguments that install a `.deb` or `.rpm` package; `None` for other
/// extensions. `dpkg -i` upgrades on its own, so `upgrade` only changes rpm.
pub(super) fn package_install_command(
    ext: &str,
    path: &Path,
    upgrade: bool,
) -> Option<(&'static str, Vec<String>)> {
    let path = path.to_string_lossy().into_owned();
    match ext {
        "deb" => Some(("dpkg", vec!["-i".into(), path])),
        "rpm" if upgrade => Some(("rpm", vec!["-Uvh".into(), "--nodeps".into(), path])),
        "rpm" => Some(("rpm", vec!["-i".into(), "--nodeps".into(), path])),
        _ => None,
    }
}

/// Package name of a `.deb`/`.rpm` file, used to match upgrades with earlier installs.
fn package_of(path: &Path, token: &CancellationToken) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    let cmd = match ext.as_str() {
        "deb" => {
            let mut cmd = Command::new("dpkg-deb");
            cmd.arg("-f").arg(path).arg("Package");
            cmd
        }
        "rpm" => {
            let mut cmd = Command::new("rpm");
            cmd.args(["-qp", "--qf", "%{NAME}"]).arg(path);
            cmd
        }
        _ => return None,
    };
    let name = query(cmd, token)?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn package_name_from_deb(path: &Path, token: &CancellationToken) -> String {
    let mut cmd = Command::new("dpkg");
    cmd.args(["--info", &path.to_string_lossy()]);
    if let Some(text) = query(cmd, token) {
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("Package:") {
                let name = rest.trim().to_string();
                if !name.is_empty() {
                    return name;
                }
            }
        }
    }
    log::warn!("Could not extract package name via 'dpkg --info' for '{}', falling back to filename heuristic", path.display());
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.split('_').next())
        .unwrap_or("unknown")
        .to_string()
}

fn package_name_from_rpm(path: &Path, token: &CancellationToken) -> String {
    let mut cmd = Command::new("rpm");
    cmd.args(["-qip", &path.to_string_lossy()]);
    if let Some(text) = query(cmd, token) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("Name") {
                // "Name        : package-name"
                if let Some(rest) = trimmed.splitn(2, ':').nth(1) {
                    let name = rest.trim().to_string();
                    if !name.is_empty() {
                        return name;
                    }
                }
            }
        }
    }
    log::warn!("Could not extract package name via 'rpm -qip' for '{}', falling back to filename heuristic", path.display());
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| {
            // strip trailing .arch (e.g. "pkg-1.0-1.x86_64" -> "pkg-1.0-1")
            let parts: Vec<&str> = s.rsplitn(2, '.').collect();
            parts.last().copied().unwrap_or(s).to_string()
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn script(name: &str, body: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mox-linux-install-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("installer.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        path
    }

    /// `run_installer`, retried while the freshly written script is "text file busy":
    /// another test thread forking at that moment still holds the write descriptor.
    fn run(path: &Path, timeout: Duration, token: &CancellationToken) -> MoxidizeResult<i32> {
        for _ in 0..20 {
            let result = run_installer(path, &Default::default(), false, false, timeout, token);
            match &result {
                Err(e) if e.to_string().contains("Text file busy") => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => return result,
            }
        }
        run_installer(path, &Default::default(), false, false, timeout, token)
    }

    #[test]
    fn should_kill_linux_installer_when_timeout_elapses() {
        let path = script("timeout", "sleep 30");
        let started = Instant::now();
        let result = run(&path, Duration::from_millis(300), &CancellationToken::new());
        assert!(
            matches!(result, Err(MoxidizeError::Timeout(_))),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn should_stop_linux_installer_when_the_task_is_cancelled() {
        let path = script("cancel", "sleep 30");
        let token = CancellationToken::new();
        token.cancel();
        let result = run(&path, Duration::from_secs(60), &token);
        assert!(result.is_err());
    }

    #[test]
    fn should_return_the_exit_code_of_a_script_installer() {
        let path = script("code", "exit 7");
        let code = run(&path, Duration::from_secs(30), &CancellationToken::new()).unwrap();
        assert_eq!(code, 7);
    }

    #[test]
    fn rpm_install_and_upgrade_commands() {
        let p = Path::new("/tmp/a.rpm");
        assert_eq!(
            package_install_command("rpm", p, false),
            Some((
                "rpm",
                vec!["-i".into(), "--nodeps".into(), "/tmp/a.rpm".into()]
            ))
        );
        assert_eq!(
            package_install_command("rpm", p, true),
            Some((
                "rpm",
                vec!["-Uvh".into(), "--nodeps".into(), "/tmp/a.rpm".into()]
            ))
        );
    }

    #[test]
    fn deb_command_is_the_same_for_upgrade() {
        let p = Path::new("/tmp/a.deb");
        let expected = Some(("dpkg", vec!["-i".to_string(), "/tmp/a.deb".to_string()]));
        assert_eq!(package_install_command("deb", p, false), expected);
        assert_eq!(package_install_command("deb", p, true), expected);
    }

    #[test]
    fn other_extensions_have_no_package_command() {
        assert_eq!(package_install_command("sh", Path::new("a.sh"), true), None);
    }
}
