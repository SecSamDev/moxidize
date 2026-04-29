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

pub fn load_session_token() -> Result<String, String> {
    let path = token_path();
    let token = fs::read_to_string(&path).map_err(|e| {
        format!(
            "failed to read session token file {}: {e}",
            path.to_string_lossy()
        )
    })?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("session token file is empty".to_string());
    }
    Ok(trimmed.to_string())
}
