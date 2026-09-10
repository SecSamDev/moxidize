use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::OnceLock,
};

use moxidize_core::err::{MoxidizeError, MoxidizeResult};
use reqwest::Certificate;

use crate::{
    common::CancellationToken,
    state::{SERVER_ADDRESS, SERVER_PORT},
    sys_info::get_system_uuid,
};

/// CA certificate compiled into the binary at build time (zero-config fallback).
const COMPILED_CA_CERT: &[u8] = include_bytes!(env!("CA_CERT"));

/// Returns the CA certificate PEM bytes to use for TLS verification.
///
/// Priority:
/// 1. `MOXIDIZE_CA_CERT` environment variable — path to a PEM file
/// 2. `~/.moxidize/ca.crt`
/// 3. The certificate compiled into the binary at build time
pub fn ca_cert_pem() -> &'static [u8] {
    static CERT: OnceLock<Vec<u8>> = OnceLock::new();
    CERT.get_or_init(|| {
        if let Ok(path) = std::env::var("MOXIDIZE_CA_CERT") {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    log::info!("TLS: using CA cert from MOXIDIZE_CA_CERT={}", path);
                    return bytes;
                }
                Err(e) => log::warn!(
                    "TLS: could not read MOXIDIZE_CA_CERT='{}': {} — trying fallbacks",
                    path,
                    e
                ),
            }
        }
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(home) = home {
            let path = PathBuf::from(home).join(".moxidize").join("ca.crt");
            if let Ok(bytes) = std::fs::read(&path) {
                log::info!("TLS: using CA cert from {}", path.display());
                return bytes;
            }
        }
        log::debug!("TLS: using compiled-in CA cert");
        COMPILED_CA_CERT.to_vec()
    })
}

/// Kept for source compatibility — prefer `ca_cert_pem()`.
pub const SERVER_CERTIFICATE: &[u8] = COMPILED_CA_CERT;

static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();

/// Shared, process-wide HTTP client.
///
/// `reqwest::blocking::Client` is `Clone + Send + Sync` and explicitly meant to
/// be built once and reused — constructing one spins up its own background
/// thread to drive the underlying async runtime. This used to be a
/// `thread_local!`, which meant every short-lived `spawn_action` thread (one
/// per Install/Download/Uninstall/... action) built and tore down its own
/// client, and therefore its own hidden reqwest/tokio thread, on every single
/// action. That thread lives entirely inside the dependency — it has no `log`
/// call of its own to trip our level filter, which is exactly why turning on
/// DEBUG logging never showed anything for it.
pub fn http_client() -> &'static reqwest::blocking::Client {
    CLIENT.get_or_init(|| {
        log::debug!("Initializing shared HTTP client (once per process)");
        match instance_client() {
            Ok(c) => c,
            Err(e) => {
                log::error!("Failed to initialize TLS HTTP client: {}. Check MOXIDIZE_CA_CERT or ~/.moxidize/ca.crt.", e);
                std::process::exit(1);
            }
        }
    })
}

fn instance_client() -> MoxidizeResult<reqwest::blocking::Client> {
    let agent = reqwest::blocking::ClientBuilder::new()
        .user_agent("moxidize-agent/1.0.0")
        .https_only(true)
        .use_rustls_tls()
        // Bounds only connection establishment (DNS + TCP + TLS handshake) so a
        // black-holed route fails fast; `timeout` below still governs the full
        // request for legitimately large/slow installer downloads.
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(300))
        .add_root_certificate(
            Certificate::from_pem(ca_cert_pem())
                .map_err(|e| MoxidizeError::Other(format!("Invalid pem for ca.crt: {}", e)))?,
        );
    agent
        .build()
        .map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub fn download_file(file_name: &str, token: &CancellationToken) -> MoxidizeResult<PathBuf> {
    let destination = std::env::current_dir().unwrap_or_default().join(file_name);
    // `download_file_with_auth` only ever creates `destination` via an atomic
    // rename after a fully successful download (every error path removes the
    // `.tmp` file instead) — so its presence is a reliable "already have it"
    // signal. Skipping the re-download matters most for Uninstall, which asks
    // for the very artifact Install just fetched into the same workspace: a
    // redundant network round-trip there was silently eating most of a task's
    // duration budget before msiexec (fast once it has a file) ever ran.
    if let Some(cached) = cached_download_path(&destination) {
        log::debug!(
            "'{}' already present at {}; skipping re-download",
            file_name,
            cached.display()
        );
        return Ok(cached);
    }
    let auth_token = crate::auth::load_agent_token()?;
    log::info!(
        "Downloading '{}' from https://{}:{}/_agent/file/{}",
        file_name,
        SERVER_ADDRESS,
        SERVER_PORT,
        file_name
    );
    let mut last_err = MoxidizeError::Unknown;
    for attempt in 0..4u32 {
        if token.is_cancelled() {
            return Err(MoxidizeError::Other("Download was cancelled".into()));
        }
        if attempt > 0 {
            let delay_secs = 1u64 << (attempt - 1); // 1, 2, 4 seconds
            log::warn!(
                "Download '{}' attempt {} failed; retrying in {}s: {}",
                file_name,
                attempt,
                delay_secs,
                last_err
            );
            std::thread::sleep(std::time::Duration::from_secs(delay_secs));
        }
        match download_file_with_auth(file_name, &auth_token, token) {
            Ok(path) => return Ok(path),
            Err(e) => {
                let permanent = e.is_permanent();
                last_err = e;
                if permanent {
                    break;
                }
            }
        }
    }
    Err(last_err)
}

fn cached_download_path(destination: &std::path::Path) -> Option<PathBuf> {
    destination.exists().then(|| destination.to_path_buf())
}

fn download_file_with_auth(
    file_name: &str,
    token: &str,
    cancel: &CancellationToken,
) -> MoxidizeResult<PathBuf> {
    let destination = std::env::current_dir().unwrap_or_default().join(file_name);
    let tmp_path = destination.with_extension("tmp");
    let file_url = format!(
        "https://{}:{}/_agent/file/{}",
        SERVER_ADDRESS, SERVER_PORT, file_name
    );
    let agent_id = get_system_uuid()?;
    let res = http_client()
        .get(&file_url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Agent-Id", agent_id)
        .send()
        .map_err(|e| {
            MoxidizeError::Io(format!("Network error downloading '{}': {}", file_name, e))
        })?;
    let mut res = match res.error_for_status() {
        Ok(v) => v,
        Err(e) => {
            let status = e.status();
            return Err(
                if matches!(status, Some(s) if s == reqwest::StatusCode::UNAUTHORIZED || s == reqwest::StatusCode::FORBIDDEN)
                {
                    MoxidizeError::Unauthorized(format!(
                        "Not authorized to download '{}'",
                        file_name
                    ))
                } else if matches!(status, Some(s) if s == reqwest::StatusCode::NOT_FOUND) {
                    MoxidizeError::NotFound(format!("File '{}' not found on server", file_name))
                } else {
                    MoxidizeError::Io(format!("Server error downloading '{}': {}", file_name, e))
                },
            );
        }
    };
    let mut file = std::fs::File::create(&tmp_path).map_err(|e| {
        MoxidizeError::Other(format!(
            "Cannot create temp file for {}: {}",
            destination.to_str().unwrap_or_default(),
            e
        ))
    })?;
    let mut buffer = vec![0; 1024];
    loop {
        if cancel.is_cancelled() {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(MoxidizeError::Other("Download was cancelled".into()));
        }
        let readed = match res.read(&mut buffer) {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(MoxidizeError::Other(format!(
                    "Cannot read download file response: {}",
                    e
                )));
            }
        };
        if readed == 0 {
            break;
        }
        if let Err(e) = file.write(&buffer[0..readed]) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(MoxidizeError::Other(format!(
                "Cannot write to downloaded file: {}",
                e
            )));
        }
    }
    if let Err(e) = std::fs::rename(&tmp_path, &destination) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(MoxidizeError::Other(format!(
            "Cannot finalize download for {}: {}",
            file_name, e
        )));
    }
    Ok(destination)
}

pub fn upload_file(file_name: &str, location: PathBuf) -> MoxidizeResult<()> {
    let token = crate::auth::load_agent_token()?;
    upload_file_with_auth(file_name, location, &token)
}

fn upload_file_with_auth(file_name: &str, location: PathBuf, token: &str) -> MoxidizeResult<()> {
    let file_url = format!(
        "https://{}:{}/_agent/file/{}",
        SERVER_ADDRESS, SERVER_PORT, file_name
    );
    let mut file = std::fs::File::open(&location).map_err(|e| {
        MoxidizeError::Other(format!(
            "Cannot open file {}: {}",
            location.to_str().unwrap_or_default(),
            e
        ))
    })?;
    let mut buffer = Vec::with_capacity(100_000);
    file.read_to_end(&mut buffer).map_err(|e| {
        MoxidizeError::Other(format!(
            "Cannot read file {}: {}",
            location.to_str().unwrap_or_default(),
            e
        ))
    })?;
    let agent_id = get_system_uuid()?;
    let res = http_client()
        .post(&file_url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Agent-Id", agent_id)
        .body(buffer)
        .send()
        .map_err(|e| MoxidizeError::Other(format!("Error uploading file {}: {}", file_name, e)))?;
    let _res = match res.error_for_status() {
        Ok(v) => v,
        Err(e) => {
            return Err(MoxidizeError::Other(format!(
                "Error uploading file {}: {}",
                file_name, e
            )))
        }
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_return_cached_path_when_file_already_exists() {
        let path =
            std::env::temp_dir().join(format!("moxidize-test-cache-hit-{}", std::process::id()));
        std::fs::write(&path, b"cached").unwrap();

        let result = cached_download_path(&path);

        assert_eq!(result, Some(path.clone()));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn should_return_none_when_file_does_not_exist() {
        let path =
            std::env::temp_dir().join(format!("moxidize-test-cache-miss-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let result = cached_download_path(&path);

        assert_eq!(result, None);
    }
}
