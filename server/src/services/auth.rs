use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

use moxidize_core::api::auth::{AuthError, PrincipalRole, Token, TokenMetadata, TokenType};

/// 256 bits from the thread CSPRNG, hex encoded. Token secrets must not be derived
/// from the clock: a timestamp can be enumerated.
pub fn random_secret() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// TokenStore trait for managing authentication tokens
#[async_trait::async_trait]
pub trait TokenStore: Send + Sync {
    /// Validate a token and return its metadata
    async fn validate_token(&self, token_str: &str) -> Result<TokenMetadata, AuthError>;

    /// Add a new token to the store
    async fn add_token(&self, token: Token, metadata: TokenMetadata) -> Result<(), AuthError>;

    /// Revoke a token by removing it from the store
    async fn revoke_token(&self, token_str: &str) -> Result<(), AuthError>;

    /// Check if a token exists
    async fn token_exists(&self, token_str: &str) -> Result<bool, AuthError>;

    /// Get metadata for a token without checking expiration
    async fn get_metadata(&self, token_str: &str) -> Result<TokenMetadata, AuthError>;

    /// Atomically validate an enrollment token and consume one use.
    /// Returns the metadata as it was *before* the decrement (for reading `role`).
    /// Removes the token from the store once its uses are exhausted.
    async fn consume_enrollment_token(&self, token_str: &str) -> Result<TokenMetadata, AuthError>;

    /// Persist durable tokens (ApiKey) to disk. No-op for stores without a backing file.
    async fn save(&self) {}
}

/// Simple in-memory token store using HashMap
pub struct InMemoryTokenStore {
    tokens: Arc<RwLock<HashMap<String, TokenMetadata>>>,
    persist_path: Option<PathBuf>,
}

impl InMemoryTokenStore {
    /// Create a new empty token store with no backing file.
    pub fn new() -> Self {
        Self {
            tokens: Arc::new(RwLock::new(HashMap::new())),
            persist_path: None,
        }
    }

    /// Create a store that loads existing tokens (including user sessions) from
    /// `path` on startup and saves them back on `save()`. Expired tokens are
    /// dropped on load rather than kept around indefinitely.
    pub fn with_persist_path(path: PathBuf) -> Self {
        let mut initial: HashMap<String, TokenMetadata> = HashMap::new();
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(content) => {
                    match serde_json::from_str::<HashMap<String, TokenMetadata>>(&content) {
                        Ok(loaded) => {
                            let now = now_unix_secs();
                            let count_before = loaded.len();
                            for (k, v) in loaded {
                                if v.expires_at.map_or(true, |exp| exp > now) {
                                    initial.insert(k, v);
                                }
                            }
                            log::info!(
                                "Loaded {}/{} persisted token(s) from {}",
                                initial.len(),
                                count_before,
                                path.display()
                            );
                        }
                        Err(e) => {
                            log::warn!("Cannot parse token store at {}: {}", path.display(), e)
                        }
                    }
                }
                Err(e) => log::warn!("Cannot read token store at {}: {}", path.display(), e),
            }
        }
        Self {
            tokens: Arc::new(RwLock::new(initial)),
            persist_path: Some(path),
        }
    }

    /// Load tokens from a pre-existing map (for initialization)
    pub fn with_tokens(tokens: HashMap<String, TokenMetadata>) -> Self {
        Self {
            tokens: Arc::new(RwLock::new(tokens)),
            persist_path: None,
        }
    }

    /// Get a snapshot of all token IDs (for debugging)
    pub async fn list_token_ids(&self) -> Vec<String> {
        self.tokens.read().await.keys().cloned().collect()
    }

    /// Get total token count
    pub async fn token_count(&self) -> usize {
        self.tokens.read().await.len()
    }
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Default for InMemoryTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl TokenStore for InMemoryTokenStore {
    async fn validate_token(&self, token_str: &str) -> Result<TokenMetadata, AuthError> {
        // Parse token format
        let _token = Token::parse(token_str).map_err(|e| AuthError::InvalidFormat(e))?;

        // Check expiration
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| AuthError::Internal("System time error".to_string()))?
            .as_secs() as i64;

        let tokens = self.tokens.read().await;
        let metadata = tokens.get(token_str).ok_or(AuthError::TokenNotFound)?;

        // Check expiration
        if let Some(expires_at) = metadata.expires_at {
            if now > expires_at {
                return Err(AuthError::TokenExpired);
            }
        }

        Ok(metadata.clone())
    }

    async fn add_token(&self, token: Token, metadata: TokenMetadata) -> Result<(), AuthError> {
        let token_str = token.as_str().to_string();
        self.tokens.write().await.insert(token_str, metadata);
        Ok(())
    }

    async fn revoke_token(&self, token_str: &str) -> Result<(), AuthError> {
        self.tokens.write().await.remove(token_str);
        Ok(())
    }

    async fn token_exists(&self, token_str: &str) -> Result<bool, AuthError> {
        Ok(self.tokens.read().await.contains_key(token_str))
    }

    async fn consume_enrollment_token(&self, token_str: &str) -> Result<TokenMetadata, AuthError> {
        let _token = Token::parse(token_str).map_err(AuthError::InvalidFormat)?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| AuthError::Internal("System time error".to_string()))?
            .as_secs() as i64;

        let mut tokens = self.tokens.write().await;
        let metadata = tokens.get(token_str).ok_or(AuthError::TokenNotFound)?;

        if metadata.token_type != TokenType::Enrollment {
            return Err(AuthError::InvalidFormat(
                "not an enrollment token".to_string(),
            ));
        }
        if let Some(expires_at) = metadata.expires_at {
            if now > expires_at {
                return Err(AuthError::TokenExpired);
            }
        }
        if metadata.remaining_uses == Some(0) {
            return Err(AuthError::EnrollmentExhausted);
        }

        let result = metadata.clone();
        match metadata.remaining_uses {
            Some(1) => {
                tokens.remove(token_str);
            }
            Some(n) => {
                let entry = tokens.get_mut(token_str).expect("checked above");
                entry.remaining_uses = Some(n - 1);
            }
            None => {}
        }

        Ok(result)
    }

    async fn get_metadata(&self, token_str: &str) -> Result<TokenMetadata, AuthError> {
        self.tokens
            .read()
            .await
            .get(token_str)
            .cloned()
            .ok_or(AuthError::TokenNotFound)
    }

    async fn save(&self) {
        let Some(path) = &self.persist_path else {
            return;
        };
        let now = now_unix_secs();
        let snapshot: HashMap<String, TokenMetadata> = self
            .tokens
            .read()
            .await
            .iter()
            .filter(|(_, meta)| meta.expires_at.map_or(true, |exp| exp > now))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        match serde_json::to_string(&snapshot) {
            Ok(json) => {
                if let Err(e) = crate::paths::write_private_atomic(path, json.as_bytes()) {
                    log::error!("Cannot save token store to {}: {}", path.display(), e);
                } else {
                    log::info!("Saved {} token(s) to {}", snapshot.len(), path.display());
                }
            }
            Err(e) => log::error!("Cannot serialize token store: {}", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_add_and_validate_token() {
        let store = InMemoryTokenStore::new();
        let token = Token::Agent("Agent::test_token_123".to_string());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let metadata = TokenMetadata {
            token_type: TokenType::Agent,
            agent_id: Some("agent-1".to_string()),
            user_id: None,
            role: PrincipalRole::Tester,
            created_at: now,
            expires_at: None,
            remaining_uses: None,
        };

        store
            .add_token(token.clone(), metadata.clone())
            .await
            .unwrap();

        let result = store.validate_token(token.as_str()).await.unwrap();
        assert_eq!(result.agent_id, Some("agent-1".to_string()));
        assert_eq!(result.role, PrincipalRole::Tester);
    }

    #[tokio::test]
    async fn test_token_not_found() {
        let store = InMemoryTokenStore::new();
        let result = store.validate_token("Agent::nonexistent").await;
        assert!(matches!(result, Err(AuthError::TokenNotFound)));
    }

    #[tokio::test]
    async fn test_token_expiration() {
        let store = InMemoryTokenStore::new();
        let token = Token::Session("Session::expired_token".to_string());

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let metadata = TokenMetadata {
            token_type: TokenType::Session,
            agent_id: None,
            user_id: Some("user-1".to_string()),
            role: PrincipalRole::Tester,
            created_at: now - 100,
            expires_at: Some(now - 50), // Expired 50 seconds ago
            remaining_uses: None,
        };

        store.add_token(token.clone(), metadata).await.unwrap();

        let result = store.validate_token(token.as_str()).await;
        assert!(matches!(result, Err(AuthError::TokenExpired)));
    }

    #[tokio::test]
    async fn test_revoke_token() {
        let store = InMemoryTokenStore::new();
        let token = Token::ApiKey("api_key_123".to_string());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let metadata = TokenMetadata {
            token_type: TokenType::ApiKey,
            agent_id: None,
            user_id: Some("user-1".to_string()),
            role: PrincipalRole::Admin,
            created_at: now,
            expires_at: None,
            remaining_uses: None,
        };

        store.add_token(token.clone(), metadata).await.unwrap();
        assert!(store.token_exists(token.as_str()).await.unwrap());

        store.revoke_token(token.as_str()).await.unwrap();
        assert!(!store.token_exists(token.as_str()).await.unwrap());
    }

    #[test]
    fn test_principal_role_satisfies() {
        assert!(PrincipalRole::Admin.satisfies(PrincipalRole::Tester));
        assert!(PrincipalRole::Admin.satisfies(PrincipalRole::VmSpawner));
        assert!(PrincipalRole::Admin.satisfies(PrincipalRole::Admin));

        assert!(PrincipalRole::Tester.satisfies(PrincipalRole::Tester));
        assert!(!PrincipalRole::Tester.satisfies(PrincipalRole::VmSpawner));

        assert!(PrincipalRole::VmSpawner.satisfies(PrincipalRole::VmSpawner));
        assert!(!PrincipalRole::VmSpawner.satisfies(PrincipalRole::Tester));
    }
}

#[cfg(test)]
mod random_secret_tests {
    use super::random_secret;

    #[test]
    fn secrets_are_long_hex_and_distinct() {
        let a = random_secret();
        let b = random_secret();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
