use moxidize_core::err::{MoxidizeError, MoxidizeResult};
use std::collections::HashMap;

/// User credential store. Stores usernames mapped to bcrypt password hashes.
pub struct CredentialStore {
    users: HashMap<String, String>,
}

impl CredentialStore {
    pub fn new() -> Self {
        Self {
            users: HashMap::new(),
        }
    }

    /// Register a user with a **plaintext** password (hashed with bcrypt before storing).
    pub fn add_user_plaintext(&mut self, username: &str, password: &str) -> MoxidizeResult<()> {
        let hash = bcrypt::hash(password, bcrypt::DEFAULT_COST)
            .map_err(|e| MoxidizeError::Other(format!("bcrypt error: {}", e)))?;
        self.users.insert(username.to_string(), hash);
        Ok(())
    }

    /// Register a user with a pre-computed bcrypt hash (for loading from config files).
    pub fn add_user_hash(&mut self, username: &str, password_hash: &str) {
        self.users
            .insert(username.to_string(), password_hash.to_string());
    }

    /// Verify credentials. Returns Ok(()) on success, Err on failure.
    pub fn verify_credentials(&self, username: &str, password: &str) -> MoxidizeResult<()> {
        let stored_hash = self
            .users
            .get(username)
            .ok_or_else(|| MoxidizeError::Other("Invalid credentials".to_string()))?;
        let ok = bcrypt::verify(password, stored_hash)
            .map_err(|e| MoxidizeError::Other(format!("bcrypt verify error: {}", e)))?;
        if ok {
            Ok(())
        } else {
            Err(MoxidizeError::Other("Invalid credentials".to_string()))
        }
    }

    pub fn user_exists(&self, username: &str) -> bool {
        self.users.contains_key(username)
    }

    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    /// Load credentials from a YAML file.
    ///
    /// Expected format:
    /// ```yaml
    /// users:
    ///   alice: "$2b$12$..."   # bcrypt hash
    ///   bob:   "$2b$12$..."
    /// ```
    pub fn load_from_file(path: &str) -> MoxidizeResult<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            MoxidizeError::Other(format!("Cannot read credentials file '{}': {}", path, e))
        })?;
        let data: serde_yaml::Value = serde_yaml::from_str(&content).map_err(|e| {
            MoxidizeError::Other(format!("Invalid YAML in credentials file: {}", e))
        })?;
        let mut store = Self::new();
        if let Some(users_map) = data.get("users").and_then(|v| v.as_mapping()) {
            for (key, value) in users_map {
                if let (Some(username), Some(hash)) = (key.as_str(), value.as_str()) {
                    store.add_user_hash(username, hash);
                }
            }
        }
        if store.users.is_empty() {
            return Err(MoxidizeError::Other(
                "No users found in credentials file — cannot start without at least one user"
                    .to_string(),
            ));
        }
        log::info!("Loaded {} user(s) from credentials file", store.users.len());
        Ok(store)
    }

    /// Load from file if the env var CREDENTIALS_FILE is set, otherwise from
    /// ADMIN_USER / ADMIN_PASSWORD env vars, otherwise fail.
    pub fn from_env() -> MoxidizeResult<Self> {
        if let Ok(path) = std::env::var("CREDENTIALS_FILE") {
            return Self::load_from_file(&path);
        }
        if let (Ok(user), Ok(pass)) = (std::env::var("ADMIN_USER"), std::env::var("ADMIN_PASSWORD"))
        {
            let mut store = Self::new();
            store.add_user_plaintext(&user, &pass)?;
            log::info!("Initialised credential store from ADMIN_USER env var");
            return Ok(store);
        }
        Err(MoxidizeError::Other(
            "No credentials configured. Set CREDENTIALS_FILE or ADMIN_USER+ADMIN_PASSWORD env vars.".to_string(),
        ))
    }
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_add_and_verify_user() {
        let mut store = CredentialStore::new();
        store.add_user_plaintext("alice", "secret123").unwrap();
        assert!(store.verify_credentials("alice", "secret123").is_ok());
        assert!(store.verify_credentials("alice", "wrong").is_err());
    }

    #[test]
    fn test_user_not_found() {
        let store = CredentialStore::new();
        assert!(store.verify_credentials("nobody", "pass").is_err());
    }

    #[test]
    fn test_user_exists() {
        let mut store = CredentialStore::new();
        store.add_user_plaintext("charlie", "pass").unwrap();
        assert!(store.user_exists("charlie"));
        assert!(!store.user_exists("dave"));
    }
}
