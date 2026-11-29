use std::path::PathBuf;

use ato_portable_bundle::PortableBundleError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PortableApplicationError {
    #[error(transparent)]
    Bundle(#[from] PortableBundleError),
    #[error("portable application I/O failed at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("portable application JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("capsule.toml is invalid: {0}")]
    CapsuleToml(String),
    #[error("contract binding failed: {0}")]
    Binding(String),
    #[error("portable application profile violation: {0}")]
    Profile(String),
    /// A Contract-preserving transformation refused before execution. The
    /// code is stable and user-facing; the detail names the refs involved.
    #[error("{code}: {detail}")]
    Transformation { code: &'static str, detail: String },
}

impl PortableApplicationError {
    /// The stable code of a transformation refusal, when this error is one.
    pub fn transformation_code(&self) -> Option<&'static str> {
        match self {
            Self::Transformation { code, .. } => Some(code),
            _ => None,
        }
    }
}
