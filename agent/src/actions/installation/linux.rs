use std::{path::Path, sync::mpsc::SyncSender};

use moxidize_core::{
    action::install::{InstallParameters, InstallWithErrorParameters},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::common::{CancellationToken, StateEffect};

use super::shared;

pub fn execute_install(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallParameters = parameters.try_into()?;
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    let status = run_installer(&file_location, &parameters.parameters, false)?;
    if status != 0 {
        return Err(MoxidizeError::Other(format!(
            "Installer exited with status {}",
            status
        )));
    }
    let _ = effects_tx.send(StateEffect::RecordInstaller(parameters.installer.clone()));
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
    let status = run_installer(&file_location, &parameters.parameters, true)?;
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
    let status = run_installer(&file_location, &parameters.parameters, false)?;
    if status != parameters.error {
        return Err(MoxidizeError::Other(format!(
            "Expected installer exit code {} but got {}",
            parameters.error, status
        )));
    }
    Ok(())
}

pub fn cleanup_tracked_installer(installer: &str) -> MoxidizeResult<()> {
    // Runs synchronously on the main loop during a phase transition, not on a
    // spawn_action background thread — there's nothing external to cancel it.
    let token = CancellationToken::new();
    let (file_location, log_location) = shared::download_for_cleanup(installer, &token)?;
    let result = run_installer(&file_location, &Default::default(), true).map(|_| ());
    shared::remove_cleanup_files(&file_location, &log_location);
    result
}

fn run_installer(
    path: &Path,
    parameters: &std::collections::BTreeMap<String, String>,
    uninstall: bool,
) -> MoxidizeResult<i32> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let status = match ext.as_str() {
        "deb" => {
            if uninstall {
                let pkg = package_name_from_deb(path);
                std::process::Command::new("dpkg")
                    .arg("--remove")
                    .arg(&pkg)
                    .status()
            } else {
                std::process::Command::new("dpkg")
                    .arg("-i")
                    .arg(path)
                    .status()
            }
        }
        "rpm" => {
            if uninstall {
                let pkg = package_name_from_rpm(path);
                std::process::Command::new("rpm")
                    .arg("-e")
                    .arg(&pkg)
                    .status()
            } else {
                std::process::Command::new("rpm")
                    .arg("-i")
                    .arg("--nodeps")
                    .arg(path)
                    .status()
            }
        }
        "sh" | "run" => {
            let _ = std::process::Command::new("chmod")
                .arg("+x")
                .arg(path)
                .status();
            let mut cmd = std::process::Command::new(path);
            if uninstall {
                cmd.arg("--uninstall");
            }
            // Pass parameters as environment variables to avoid injection
            for (k, v) in parameters {
                cmd.env(k, v);
            }
            cmd.status()
        }
        "appimage" => {
            if uninstall {
                std::fs::remove_file(path)
                    .map_err(|e| MoxidizeError::Other(format!("AppImage remove failed: {}", e)))?;
                return Ok(0);
            }
            let _ = std::process::Command::new("chmod")
                .arg("+x")
                .arg(path)
                .status();
            std::process::Command::new(path).status()
        }
        _ => {
            // Generic: make executable and run directly to avoid shell injection
            let _ = std::process::Command::new("chmod")
                .arg("+x")
                .arg(path)
                .status();
            let mut cmd = std::process::Command::new(path);
            for (k, v) in parameters {
                cmd.arg(format!("{}={}", k, v));
            }
            cmd.status()
        }
    }
    .map_err(|e| MoxidizeError::Other(e.to_string()))?;

    Ok(status.code().unwrap_or(-1))
}

fn package_name_from_deb(path: &Path) -> String {
    if let Ok(out) = std::process::Command::new("dpkg")
        .args(["--info", &path.to_string_lossy()])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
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

fn package_name_from_rpm(path: &Path) -> String {
    if let Ok(out) = std::process::Command::new("rpm")
        .args(["-qip", &path.to_string_lossy()])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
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
