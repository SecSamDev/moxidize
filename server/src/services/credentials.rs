use moxidize_core::err::{MoxidizeError, MoxidizeResult};
use std::collections::HashMap;

/// User credential store for authentication
/// Stores usernames and password hashes
pub struct CredentialStore {
    /// Map of username -> password_hash (bcrypt format)
    users: HashMap<String, String>,
}

impl CredentialStore {
    /// Create a new credential store
    pub fn new() -> Self {
        Self {
            users: HashMap::new(),
        }
    }

    /// Add a user with credentials
    pub fn add_user(&mut self, username: &str, password_hash: &str) {
        self.users.insert(username.to_string(), password_hash.to_string());
    }

    /// Verify user credentials (password hash comparison)
    pub fn verify_credentials(&self, username: &str, password_hash: &str) -> MoxidizeResult<()> {
        let stored_hash = self
            .users
            .get(username)
            .ok_or_else(|| MoxidizeError::Other("User not found".to_string()))?;

        if stored_hash == password_hash {
            Ok(())
        } else {
            Err(MoxidizeError::Other("Invalid credentials".to_string()))
        }
    }

    /// Check if a user exists
    pub fn user_exists(&self, username: &str) -> bool {
        self.users.contains_key(username)
    }

    /// Load credentials from a YAML configuration file
    /// Format:
    /// users:
    ///   alice: "$2b$12$..." (bcrypt hash)
    ///   bob: "$2b$12$..." 
    pub fn load_from_file(path: &str) -> MoxidizeResult<Self> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| MoxidizeError::Other(format!("Cannot read credentials file: {}", e)))?;

        let data: serde_yaml::Value = serde_yaml::from_str(&content)
            .map_err(|e| MoxidizeError::Other(format!("Invalid YAML format: {}", e)))?;

        let mut store = Self::new();

        if let Some(users_section) = data.get("users") {
            if let Some(users_map) = users_section.as_mapping() {
                for (key, value) in users_map {
                    if let (Some(username), Some(hash)) = (key.as_str(), value.as_str()) {
                        store.add_user(username, hash);
                    }
                }
            }
        }

        if store.users.is_empty() {
            log::warn!("No users loaded from credentials file");
        }

        Ok(store)
    }

    /// Create a default store with demo users (for testing only)
    pub fn demo() -> Self {
        let mut store = Self::new();
        // Add demo user: alice/demo_password_123
        // In production, these should be bcrypt hashes
        store.add_user("alice", "demo_password_123");
        store.add_user("bob", "demo_password_456");
        store
    }

    /// Get count of users
    pub fn user_count(&self) -> usize {
        self.users.len()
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
        store.add_user("alice", "hash_123");

        assert!(store.verify_credentials("alice", "hash_123").is_ok());
        assert!(store.verify_credentials("alice", "wrong_hash").is_err());
    }

    #[test]
    fn test_user_not_found() {
        let store = CredentialStore::new();
        assert!(store.verify_credentials("nonexistent", "password").is_err());
    }

    #[test]
    fn test_user_exists() {
        let mut store = CredentialStore::new();
        store.add_user("charlie", "hash");
        assert!(store.user_exists("charlie"));
        assert!(!store.user_exists("dave"));
    }

    #[test]
    fn test_demo_store() {
        let store = CredentialStore::demo();
        assert!(store.user_exists("alice"));
        assert!(store.user_exists("bob"));
        assert_eq!(store.user_count(), 2);
    }
}
