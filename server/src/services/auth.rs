use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

use moxidize_core::api::auth::{Token, TokenMetadata, TokenType, PrincipalRole, AuthError};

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
}

/// Simple in-memory token store using HashMap
pub struct InMemoryTokenStore {
    tokens: Arc<RwLock<HashMap<String, TokenMetadata>>>,
}

impl InMemoryTokenStore {
    /// Create a new empty token store
    pub fn new() -> Self {
        Self {
            tokens: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Load tokens from a pre-existing map (for initialization)
    pub fn with_tokens(tokens: HashMap<String, TokenMetadata>) -> Self {
        Self {
            tokens: Arc::new(RwLock::new(tokens)),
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

impl Default for InMemoryTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl TokenStore for InMemoryTokenStore {
    async fn validate_token(&self, token_str: &str) -> Result<TokenMetadata, AuthError> {
        // Parse token format
        let _token = Token::parse(token_str)
            .map_err(|e| AuthError::InvalidFormat(e))?;

        // Check expiration
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| AuthError::Internal("System time error".to_string()))?
            .as_secs() as i64;

        let tokens = self.tokens.read().await;
        let metadata = tokens
            .get(token_str)
            .ok_or(AuthError::TokenNotFound)?;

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

    async fn get_metadata(&self, token_str: &str) -> Result<TokenMetadata, AuthError> {
        self.tokens
            .read()
            .await
            .get(token_str)
            .cloned()
            .ok_or(AuthError::TokenNotFound)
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
        };

        store.add_token(token.clone(), metadata.clone()).await.unwrap();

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
