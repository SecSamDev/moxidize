use std::fs;
use std::path::PathBuf;

pub fn token_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
        return PathBuf::from(base).join("moxidize").join("session.token");
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home)
            .join(".config")
            .join("moxidize")
            .join("session.token")
    }
}

pub fn save_session_token(token: &str) -> Result<(), String> {
    let path = token_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create token directory: {e}"))?;
    }
    fs::write(&path, token).map_err(|e| format!("failed to write token file: {e}"))?;
    Ok(())
}

/// Environment variable that carries a credential for non-interactive use (CI): an API key
/// made with `create-api-key`, or a session token. It wins over the token file. It is not
/// `MOXIDIZE_TOKEN`, which is the agent's variable and may be set on the same machine.
pub const API_KEY_ENV: &str = "MOXIDIZE_API_KEY";

pub fn load_session_token() -> Result<String, String> {
    if let Ok(value) = std::env::var(API_KEY_ENV) {
        let value = value.trim();
        if !value.is_empty() {
            return Ok(value.to_string());
        }
    }
    let path = token_path();
    let token = fs::read_to_string(&path).map_err(|e| {
        format!(
            "no credential: {API_KEY_ENV} is not set and the session token file {} cannot be read ({e}); \
             set {API_KEY_ENV} or run 'moxidize-cli login'",
            path.to_string_lossy()
        )
    })?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("session token file is empty".to_string());
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // HOME and MOXIDIZE_API_KEY are process-wide; hold this while a test touches them.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Runs `f` with HOME pointing at a fresh directory (optionally holding a token file)
    /// and MOXIDIZE_API_KEY set to `env`, then restores both.
    fn with_env<T>(env: Option<&str>, file: Option<&str>, f: impl FnOnce() -> T) -> T {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!(
            "mox-cli-auth-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(home.join(".config/moxidize")).unwrap();
        if let Some(content) = file {
            fs::write(home.join(".config/moxidize/session.token"), content).unwrap();
        }
        let old_home = std::env::var("HOME").ok();
        let old_key = std::env::var(API_KEY_ENV).ok();
        std::env::set_var("HOME", &home);
        match env {
            Some(v) => std::env::set_var(API_KEY_ENV, v),
            None => std::env::remove_var(API_KEY_ENV),
        }
        let out = f();
        match old_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match old_key {
            Some(v) => std::env::set_var(API_KEY_ENV, v),
            None => std::env::remove_var(API_KEY_ENV),
        }
        let _ = fs::remove_dir_all(&home);
        out
    }

    #[test]
    fn should_use_the_api_key_from_the_environment_over_the_token_file() {
        let got = with_env(
            Some("  ApiKey::abc::ci \n"),
            Some("Session::file"),
            load_session_token,
        );
        assert_eq!(got.unwrap(), "ApiKey::abc::ci");
    }

    #[test]
    fn should_fall_back_to_the_token_file_when_the_variable_is_unset_or_blank() {
        assert_eq!(
            with_env(None, Some("Session::file\n"), load_session_token).unwrap(),
            "Session::file"
        );
        assert_eq!(
            with_env(Some("   "), Some("Session::file"), load_session_token).unwrap(),
            "Session::file"
        );
    }

    #[test]
    fn should_name_both_sources_when_there_is_no_credential() {
        let err = with_env(None, None, load_session_token).unwrap_err();
        assert!(err.contains(API_KEY_ENV), "{err}");
        assert!(err.contains("session.token"), "{err}");
    }
}
