use crate::common::create_file_path_in_workspace;
use moxidize_core::err::{MoxidizeError, MoxidizeResult};
use std::path::PathBuf;

const TOKEN_FILE_NAME: &str = "agent.token";

/// Load the agent authentication token from environment or file
/// Returns the token string (including the "Agent::" prefix)
pub fn load_agent_token() -> MoxidizeResult<String> {
    // Try environment variable first
    if let Ok(token) = std::env::var("MOXIDIZE_TOKEN") {
        if !token.is_empty() {
            log::debug!("Agent token loaded from MOXIDIZE_TOKEN environment variable");
            return Ok(token);
        }
    }

    // Try from file
    let token_path = create_file_path_in_workspace(TOKEN_FILE_NAME);
    if token_path.exists() {
        let token = std::fs::read_to_string(&token_path)
            .map_err(|e| MoxidizeError::Other(format!("Cannot read token file: {}", e)))?
            .trim()
            .to_string();

        if !token.is_empty() {
            log::debug!("Agent token loaded from file: {}", token_path.display());
            return Ok(token);
        }
    }

    // No token found
    Err(MoxidizeError::Other(format!(
        "No agent token found. Set MOXIDIZE_TOKEN env var or place token in {}",
        token_path.display()
    )))
}

/// Enrollment token compiled into this binary at build time (see
/// `.cargo/config.toml`'s `[env]` table). Empty if this build has none.
const COMPILED_ENROLL_TOKEN: &str = env!("MOXIDIZE_ENROLL_TOKEN");

/// Returns the shared enrollment (bootstrap) token compiled into this binary,
/// used to self-register with the server when no per-agent token exists yet.
pub fn load_enrollment_token() -> Option<&'static str> {
    if COMPILED_ENROLL_TOKEN.is_empty() {
        None
    } else {
        Some(COMPILED_ENROLL_TOKEN)
    }
}

/// Save the agent authentication token to file
pub fn save_agent_token(token: &str) -> MoxidizeResult<PathBuf> {
    let token_path = create_file_path_in_workspace(TOKEN_FILE_NAME);
    write_token_file(&token_path, token)?;
    log::info!("Agent token saved to: {}", token_path.display());
    Ok(token_path)
}

/// Writes the token so that only its owner can ever read it: on Unix the file is created
/// with mode 0600 (not written first and restricted afterwards, which leaves a window in
/// which others can read it) and a file left over with looser permissions is tightened;
/// on Windows the inherited permissions are replaced by SYSTEM and Administrators only.
fn write_token_file(path: &std::path::Path, token: &str) -> MoxidizeResult<()> {
    use std::io::Write;
    #[cfg(unix)]
    let mut options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.mode(0o600);
        options
    };
    #[cfg(not(unix))]
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = options
        .open(path)
        .map_err(|e| MoxidizeError::Other(format!("Cannot write token file: {}", e)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| {
                MoxidizeError::Other(format!("Cannot set token file permissions: {}", e))
            })?;
    }
    #[cfg(windows)]
    restrict_to_administrators(path)?;
    file.write_all(token.as_bytes())
        .map_err(|e| MoxidizeError::Other(format!("Cannot write token file: {}", e)))
}

/// Drops the permissions the file inherited and grants full control to SYSTEM and the
/// Administrators group only (by SID, so it works in any language).
#[cfg(windows)]
fn restrict_to_administrators(path: &std::path::Path) -> MoxidizeResult<()> {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:F",
            "*S-1-5-32-544:F",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| MoxidizeError::Other(format!("Cannot restrict token file: {}", e)))?;
    if status.success() {
        Ok(())
    } else {
        Err(MoxidizeError::Other(format!(
            "Cannot restrict token file permissions: icacls exited with {status}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // MOXIDIZE_TOKEN is process-wide state; cargo runs tests in this file on
    // separate threads by default, so both tests must hold this lock while
    // they set/read/clear it or they race each other.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_load_token_from_env() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("MOXIDIZE_TOKEN", "Agent::test_token_123");
        let token = load_agent_token();
        std::env::remove_var("MOXIDIZE_TOKEN");
        assert!(token.is_ok());
        assert_eq!(token.unwrap(), "Agent::test_token_123");
    }

    #[cfg(unix)]
    #[test]
    fn should_create_the_token_file_readable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mox-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.token");
        let _ = std::fs::remove_file(&path);

        write_token_file(&path, "Agent::secret").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Agent::secret");
    }

    #[cfg(unix)]
    #[test]
    fn should_tighten_a_token_file_that_was_left_readable_by_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mox-token-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.token");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_token_file(&path, "Agent::new").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Agent::new");
    }

    #[test]
    fn test_missing_token_error() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var("MOXIDIZE_TOKEN");
        // No token file exists in the crate's cwd either, so this must fail.
        assert!(load_agent_token().is_err());
    }
}
