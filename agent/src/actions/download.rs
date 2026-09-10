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
    std::fs::rename(&downloaded, &dest).map_err(|e| {
        MoxidizeError::Io(format!("Cannot move downloaded file to destination: {}", e))
    })?;
    log::info!("Downloaded '{}' → {}", params.artifact_name, dest.display());
    Ok(())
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
