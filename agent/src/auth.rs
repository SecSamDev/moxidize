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
    std::fs::write(&token_path, token)
        .map_err(|e| MoxidizeError::Other(format!("Cannot write token file: {}", e)))?;

    // Set permissions to 0600 on Unix
    #[cfg(unix)]
    {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt;
        let perms = Permissions::from_mode(0o600);
        std::fs::set_permissions(&token_path, perms).map_err(|e| {
            MoxidizeError::Other(format!("Cannot set token file permissions: {}", e))
        })?;
    }

    log::info!("Agent token saved to: {}", token_path.display());
    Ok(token_path)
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

    #[test]
    fn test_missing_token_error() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var("MOXIDIZE_TOKEN");
        // No token file exists in the crate's cwd either, so this must fail.
        assert!(load_agent_token().is_err());
    }
}
