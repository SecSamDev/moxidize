use std::fmt::Display;

use serde::{Serialize, Deserialize};


pub type MoxidizeResult<T> = Result<T, MoxidizeError>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum MoxidizeError {
    Other(String),
    #[default]
    Unknown
}

impl From<String> for MoxidizeError {
    fn from(value: String) -> Self {
        MoxidizeError::Other(value)
    }
}

impl From<MoxidizeError> for String {
    fn from(value: MoxidizeError) -> Self {
        match value {
            MoxidizeError::Other(v) => v,
            MoxidizeError::Unknown => "Unknown error".into(),
        }
    }
}

impl Display for MoxidizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MoxidizeError::Other(v) => f.write_str(&v),
            MoxidizeError::Unknown => f.write_str("Unknown error"),
        }
    }
}