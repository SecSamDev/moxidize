use std::{
    path::{Path, PathBuf},
    sync::mpsc::SyncSender,
};

use moxidize_core::err::MoxidizeResult;

use crate::{
    api::download_file,
    common::{create_file_path_in_workspace, CancellationToken, StateEffect},
    db::TrackedInstaller,
};

/// Tells the main loop an installer was installed. An upgrade (or an install
/// naming `replaces`) also drops the tracked installs it supersedes.
pub(super) fn record_install(
    effects_tx: &SyncSender<StateEffect>,
    tracked: TrackedInstaller,
    upgrade: bool,
    replaces: Vec<String>,
) {
    let effect = if upgrade || !replaces.is_empty() {
        StateEffect::RecordUpgrade(tracked, replaces)
    } else {
        StateEffect::RecordInstaller(tracked)
    };
    let _ = effects_tx.send(effect);
}

/// Download an installer and immediately register the file as managed so it
/// is cleaned up at phase end even if the install step later fails.
/// The managed-file record is sent via `effects_tx` so the background thread
/// does not need mutable access to AgentState.
pub(super) fn download_and_track(
    effects_tx: &SyncSender<StateEffect>,
    installer: &str,
    token: &CancellationToken,
) -> MoxidizeResult<PathBuf> {
    let path = download_file(installer, token)?;
    let _ = effects_tx.send(StateEffect::RecordManagedFile(path.clone()));
    Ok(path)
}

/// Return (installer_path, log_path) for a cleanup-phase uninstall, downloading
/// the installer file from the artifact store.
pub(super) fn download_for_cleanup(
    installer: &str,
    token: &CancellationToken,
) -> MoxidizeResult<(PathBuf, PathBuf)> {
    let log_location = create_file_path_in_workspace("phase_cleanup_uninstall.log");
    let file_location = download_file(installer, token)?;
    Ok((file_location, log_location))
}

/// Best-effort removal of the installer and its log after a cleanup uninstall.
pub(super) fn remove_cleanup_files(file_location: &Path, log_location: &Path) {
    let _ = std::fs::remove_file(file_location);
    let _ = std::fs::remove_file(log_location);
}

// ── Windows command planning ─────────────────────────────────────────────────
// Pure functions so the command lines can be unit-tested on any OS.

/// `msiexec` location used for `.msi` installers.
#[cfg(any(windows, test))]
pub(super) const MSIEXEC: &str = r"C:\Windows\System32\msiexec.exe";

/// Lowercase extension of an installer path.
#[cfg(any(windows, test))]
pub(super) fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase()
}

/// Program and arguments that install `path`: `.msi` through msiexec with its
/// properties, `.exe` by running the file with `install_args`.
#[cfg(any(windows, test))]
pub(super) fn windows_install_command(
    path: &Path,
    log: &Path,
    properties: &std::collections::BTreeMap<String, String>,
    install_args: &[String],
) -> MoxidizeResult<(String, Vec<String>)> {
    match extension_of(path).as_str() {
        "msi" => {
            let mut args = vec![
                "/i".to_string(),
                path.to_string_lossy().into_owned(),
                "/qn".to_string(),
                "/l*v".to_string(),
                log.to_string_lossy().into_owned(),
            ];
            args.extend(properties.iter().map(|(k, v)| format!("{k}={v}")));
            Ok((MSIEXEC.to_string(), args))
        }
        "exe" => Ok((path.to_string_lossy().into_owned(), install_args.to_vec())),
        other => Err(moxidize_core::err::MoxidizeError::Other(format!(
            "Unsupported Windows installer extension '.{other}', expected .msi or .exe"
        ))),
    }
}

/// Program and arguments that uninstall `path`. `None` for an `.exe` without
/// `uninstall_args`: there is no way to know how to remove it.
#[cfg(any(windows, test))]
pub(super) fn windows_uninstall_command(
    path: &Path,
    log: &Path,
    uninstall_args: Option<&[String]>,
) -> MoxidizeResult<Option<(String, Vec<String>)>> {
    match extension_of(path).as_str() {
        "msi" => Ok(Some((
            MSIEXEC.to_string(),
            vec![
                "/x".to_string(),
                path.to_string_lossy().into_owned(),
                "/qn".to_string(),
                "/l*v".to_string(),
                log.to_string_lossy().into_owned(),
            ],
        ))),
        "exe" => {
            Ok(uninstall_args.map(|args| (path.to_string_lossy().into_owned(), args.to_vec())))
        }
        other => Err(moxidize_core::err::MoxidizeError::Other(format!(
            "Unsupported Windows installer extension '.{other}', expected .msi or .exe"
        ))),
    }
}

/// Exit codes that mean success: ok, restart initiated, restart required.
#[cfg(any(windows, test))]
pub(super) fn is_install_success(code: i32) -> bool {
    matches!(code, 0 | 1641 | 3010)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, path::Path};

    #[test]
    fn msi_install_keeps_msiexec_and_properties() {
        let mut props = BTreeMap::new();
        props.insert("A".to_string(), "1".to_string());
        let (program, args) = windows_install_command(
            Path::new(r"C:\w\app.MSI"),
            Path::new(r"C:\w\install.log"),
            &props,
            &["/ignored".to_string()],
        )
        .unwrap();
        assert_eq!(program, MSIEXEC);
        assert_eq!(
            args,
            [
                "/i",
                r"C:\w\app.MSI",
                "/qn",
                "/l*v",
                r"C:\w\install.log",
                "A=1"
            ]
        );
    }

    #[test]
    fn exe_install_runs_the_file_with_install_args_only() {
        let mut props = BTreeMap::new();
        props.insert("A".to_string(), "1".to_string());
        let (program, args) = windows_install_command(
            Path::new("setup.exe"),
            Path::new("install.log"),
            &props,
            &["/S".to_string(), "/v".to_string()],
        )
        .unwrap();
        assert_eq!(program, "setup.exe");
        assert_eq!(args, ["/S", "/v"]);
    }

    #[test]
    fn unknown_windows_extension_is_an_error() {
        assert!(
            windows_install_command(Path::new("a.zip"), Path::new("l"), &BTreeMap::new(), &[])
                .is_err()
        );
    }

    #[test]
    fn exe_uninstall_needs_uninstall_args() {
        let log = Path::new("u.log");
        assert_eq!(
            windows_uninstall_command(Path::new("setup.exe"), log, None).unwrap(),
            None
        );
        let args = ["/uninstall".to_string()];
        assert_eq!(
            windows_uninstall_command(Path::new("setup.exe"), log, Some(&args)).unwrap(),
            Some(("setup.exe".to_string(), vec!["/uninstall".to_string()]))
        );
        let (program, args) = windows_uninstall_command(Path::new("a.msi"), log, None)
            .unwrap()
            .unwrap();
        assert_eq!(program, MSIEXEC);
        assert_eq!(args[0], "/x");
    }

    #[test]
    fn success_codes() {
        assert!(is_install_success(0) && is_install_success(3010) && is_install_success(1641));
        assert!(!is_install_success(1603));
    }
}
