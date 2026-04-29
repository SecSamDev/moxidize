use serde::{Deserialize, Serialize};

/// Authentication token types
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Token {
    /// Agent authentication token (format: "Agent::{hex_string}")
    Agent(String),
    /// User session token (format: "Session::{hex_string}")
    Session(String),
    /// API key for task submission (format: user-defined string)
    ApiKey(String),
}

impl Token {
    /// Parse token string into Token enum variant
    pub fn parse(token_str: &str) -> Result<Self, String> {
        if token_str.starts_with("Agent::") {
            Ok(Token::Agent(token_str.to_string()))
        } else if token_str.starts_with("Session::") {
            Ok(Token::Session(token_str.to_string()))
        } else if !token_str.is_empty() {
            // Generic API key
            Ok(Token::ApiKey(token_str.to_string()))
        } else {
            Err("Empty token".to_string())
        }
    }

    /// Get the raw token string
    pub fn as_str(&self) -> &str {
        match self {
            Token::Agent(s) => s,
            Token::Session(s) => s,
            Token::ApiKey(s) => s,
        }
    }
}

/// Metadata associated with a validated token
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenMetadata {
    /// Type of token
    pub token_type: TokenType,
    /// Agent ID (if Agent token)
    pub agent_id: Option<String>,
    /// User ID (if Session or ApiKey token)
    pub user_id: Option<String>,
    /// Verified role of the principal
    pub role: PrincipalRole,
    /// Creation timestamp (Unix seconds)
    pub created_at: i64,
    /// Expiration timestamp (Unix seconds), None for indefinite
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TokenType {
    Agent,
    Session,
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrincipalRole {
    Tester,
    VmSpawner,
    VersionDetector,
    Admin,
}

impl PrincipalRole {
    /// Check if this role satisfies a required role
    pub fn satisfies(&self, required: PrincipalRole) -> bool {
        match (self, required) {
            // Admin satisfies anything
            (PrincipalRole::Admin, _) => true,
            // Exact match
            (a, b) if a == &b => true,
            // Otherwise no
            _ => false,
        }
    }
}

impl From<&str> for PrincipalRole {
    fn from(s: &str) -> Self {
        match s {
            "VmSpawner" => PrincipalRole::VmSpawner,
            "VersionDetector" => PrincipalRole::VersionDetector,
            "Admin" => PrincipalRole::Admin,
            _ => PrincipalRole::Tester,
        }
    }
}

impl From<PrincipalRole> for &'static str {
    fn from(role: PrincipalRole) -> Self {
        match role {
            PrincipalRole::Tester => "Tester",
            PrincipalRole::VmSpawner => "VmSpawner",
            PrincipalRole::VersionDetector => "VersionDetector",
            PrincipalRole::Admin => "Admin",
        }
    }
}

/// Authentication and authorization errors
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AuthError {
    /// Token not found in store
    TokenNotFound,
    /// Token has expired
    TokenExpired,
    /// Token format is invalid
    InvalidFormat(String),
    /// Principal lacks required permission
    PermissionDenied {
        reason: String,
    },
    /// Authentication failed (e.g., bad credentials)
    AuthenticationFailed(String),
    /// Internal error
    Internal(String),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::TokenNotFound => write!(f, "Token not found"),
            AuthError::TokenExpired => write!(f, "Token expired"),
            AuthError::InvalidFormat(s) => write!(f, "Invalid token format: {}", s),
            AuthError::PermissionDenied { reason } => write!(f, "Permission denied: {}", reason),
            AuthError::AuthenticationFailed(s) => write!(f, "Authentication failed: {}", s),
            AuthError::Internal(s) => write!(f, "Internal auth error: {}", s),
        }
    }
}

impl std::error::Error for AuthError {}
