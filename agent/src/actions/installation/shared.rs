use std::{
    path::{Path, PathBuf},
    sync::mpsc::SyncSender,
};

use moxidize_core::err::MoxidizeResult;

use crate::{
    api::download_file,
    common::{create_file_path_in_workspace, CancellationToken, StateEffect},
};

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
