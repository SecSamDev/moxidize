use std::fmt::Display;

use serde::{Deserialize, Serialize};

use crate::api::auth::AuthError;

pub type MoxidizeResult<T> = Result<T, MoxidizeError>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum MoxidizeError {
    /// Generic error message — use more specific variants when possible.
    Other(String),
    /// A required resource was not found (scenario, agent, run, file, etc.).
    NotFound(String),
    /// The caller provided invalid input or parameters.
    InvalidInput(String),
    /// The operation exceeded its time limit.
    Timeout(String),
    /// The caller lacks permission for the requested operation.
    Unauthorized(String),
    /// An IO or system error occurred.
    Io(String),
    /// Catch-all for unknown/unparseable errors received from older versions.
    #[serde(other)]
    #[default]
    Unknown,
}

impl MoxidizeError {
    /// True if the error is likely transient and the caller may retry.
    pub fn is_retryable(&self) -> bool {
        matches!(self, MoxidizeError::Timeout(_) | MoxidizeError::Io(_))
    }

    /// True if the error is permanent (retrying will not help).
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            MoxidizeError::NotFound(_)
                | MoxidizeError::InvalidInput(_)
                | MoxidizeError::Unauthorized(_)
        )
    }
}

impl From<String> for MoxidizeError {
    fn from(value: String) -> Self {
        MoxidizeError::Other(value)
    }
}

impl From<std::io::Error> for MoxidizeError {
    fn from(e: std::io::Error) -> Self {
        MoxidizeError::Io(e.to_string())
    }
}

impl From<MoxidizeError> for String {
    fn from(value: MoxidizeError) -> Self {
        value.to_string()
    }
}

impl Display for MoxidizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MoxidizeError::Other(v) => f.write_str(v),
            MoxidizeError::NotFound(v) => write!(f, "Not found: {v}"),
            MoxidizeError::InvalidInput(v) => write!(f, "Invalid input: {v}"),
            MoxidizeError::Timeout(v) => write!(f, "Timeout: {v}"),
            MoxidizeError::Unauthorized(v) => write!(f, "Unauthorized: {v}"),
            MoxidizeError::Io(v) => write!(f, "IO error: {v}"),
            MoxidizeError::Unknown => f.write_str("Unknown error"),
        }
    }
}

impl std::error::Error for MoxidizeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_variants() {
        assert!(MoxidizeError::Timeout("t".into()).is_retryable());
        assert!(MoxidizeError::Io("i".into()).is_retryable());
        assert!(!MoxidizeError::Other("o".into()).is_retryable());
        assert!(!MoxidizeError::NotFound("n".into()).is_retryable());
        assert!(!MoxidizeError::InvalidInput("i".into()).is_retryable());
        assert!(!MoxidizeError::Unauthorized("u".into()).is_retryable());
        assert!(!MoxidizeError::Unknown.is_retryable());
    }

    #[test]
    fn permanent_variants() {
        assert!(MoxidizeError::NotFound("n".into()).is_permanent());
        assert!(MoxidizeError::InvalidInput("i".into()).is_permanent());
        assert!(MoxidizeError::Unauthorized("u".into()).is_permanent());
        assert!(!MoxidizeError::Timeout("t".into()).is_permanent());
        assert!(!MoxidizeError::Io("i".into()).is_permanent());
        assert!(!MoxidizeError::Other("o".into()).is_permanent());
        assert!(!MoxidizeError::Unknown.is_permanent());
    }

    #[test]
    fn retryable_and_permanent_are_mutually_exclusive() {
        let variants: &[MoxidizeError] = &[
            MoxidizeError::Timeout("t".into()),
            MoxidizeError::Io("i".into()),
            MoxidizeError::NotFound("n".into()),
            MoxidizeError::InvalidInput("i".into()),
            MoxidizeError::Unauthorized("u".into()),
            MoxidizeError::Other("o".into()),
            MoxidizeError::Unknown,
        ];
        for v in variants {
            assert!(
                !(v.is_retryable() && v.is_permanent()),
                "{v:?} must not be both retryable and permanent"
            );
        }
    }
}

impl From<AuthError> for MoxidizeError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::PermissionDenied { reason } => {
                MoxidizeError::Unauthorized(format!("Permission denied: {reason}"))
            }
            AuthError::TokenNotFound => MoxidizeError::Unauthorized("Token not found".to_string()),
            AuthError::TokenExpired => MoxidizeError::Unauthorized("Token expired".to_string()),
            AuthError::InvalidFormat(s) => {
                MoxidizeError::Unauthorized(format!("Invalid token format: {s}"))
            }
            AuthError::AuthenticationFailed(s) => {
                MoxidizeError::Unauthorized(format!("Authentication failed: {s}"))
            }
            AuthError::EnrollmentExhausted => {
                MoxidizeError::Unauthorized("Enrollment token has no remaining uses".to_string())
            }
            AuthError::Internal(s) => MoxidizeError::Other(format!("Internal auth error: {s}")),
        }
    }
}
