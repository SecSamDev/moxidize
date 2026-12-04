use std::{io::Read as _, path::PathBuf};

use moxidize_core::{
    action::download::DownloadParameters,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};
use sha2::{Digest, Sha256};

use crate::{api, common::CancellationToken};

pub fn execute_download(
    parameters: &TestParameters,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let params: DownloadParameters = parameters.try_into()?;
    let downloaded = api::download_file(&params.artifact_name, token)?;

    if let Some(expected) = &params.expected_sha256 {
        verify_sha256(&downloaded, expected)?;
        log::info!("SHA-256 verified for '{}'", params.artifact_name);
    }

    if params.destination_dir.is_empty() {
        return Ok(());
    }
    let dest_dir = PathBuf::from(&params.destination_dir);
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| MoxidizeError::Io(format!("Cannot create destination dir: {}", e)))?;
    let file_name = PathBuf::from(&params.artifact_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&params.artifact_name)
        .to_string();
    let dest = dest_dir.join(&file_name);
    move_file(&downloaded, &dest).map_err(|e| {
        MoxidizeError::Io(format!("Cannot move downloaded file to destination: {}", e))
    })?;
    log::info!("Downloaded '{}' → {}", params.artifact_name, dest.display());
    Ok(())
}

/// Moves `from` to `to`. A rename cannot cross file systems (the download directory and a
/// temp or destination directory often live on different ones), so when it fails the file
/// is copied and the original removed.
pub fn move_file(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::remove_file(from)
}

fn verify_sha256(path: &PathBuf, expected_hex: &str) -> MoxidizeResult<()> {
    let expected = expected_hex.to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(MoxidizeError::InvalidInput(format!(
            "expected_sha256 must be a 64-char hex string, got '{}'",
            expected_hex
        )));
    }

    let mut file = std::fs::File::open(path).map_err(|e| {
        MoxidizeError::Io(format!(
            "Cannot open downloaded file for verification: {}",
            e
        ))
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| MoxidizeError::Io(format!("Read error during checksum: {}", e)))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex::encode(hasher.finalize());

    if actual != expected {
        return Err(MoxidizeError::InvalidInput(format!(
            "SHA-256 mismatch for '{}': expected {}, got {}",
            path.display(),
            expected,
            actual
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mox-move-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn should_move_a_file_within_one_file_system() {
        let d = dir("same");
        std::fs::write(d.join("a"), b"data").unwrap();
        move_file(&d.join("a"), &d.join("b")).unwrap();
        assert!(!d.join("a").exists());
        assert_eq!(std::fs::read(d.join("b")).unwrap(), b"data");
    }

    #[cfg(unix)]
    #[test]
    fn should_move_a_file_across_file_systems() {
        use std::os::unix::fs::MetadataExt;
        let shm = PathBuf::from("/dev/shm");
        let tmp = dir("cross");
        let same_device = std::fs::metadata(&shm)
            .map(|m| m.dev() == std::fs::metadata(&tmp).unwrap().dev())
            .unwrap_or(true);
        if same_device {
            eprintln!("no second file system to test with; skipped");
            return;
        }
        let source = shm.join(format!("mox-move-{}", std::process::id()));
        std::fs::write(&source, b"across").unwrap();
        move_file(&source, &tmp.join("moved")).unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(tmp.join("moved")).unwrap(), b"across");
    }
}
