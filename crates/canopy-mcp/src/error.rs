use std::{
    error::Error as StdError,
    io,
    path::{Path, PathBuf},
    result::Result as StdResult,
};

use canopy::{error::Error as CanopyError, runtime::TurnError};
use thiserror::Error;

/// Result type used by `canopy-mcp`.
pub type Result<T> = StdResult<T, Error>;

/// Errors returned by `canopy-mcp`.
#[derive(Debug, Error)]
pub enum Error {
    /// A canopy runtime error.
    #[error(transparent)]
    Canopy(#[from] CanopyError),
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// An MCP transport or protocol error.
    #[error(transparent)]
    Tmcp(#[from] tmcp::Error),
    /// The application factory failed to build an app instance.
    #[error("app setup failed: {0}")]
    App(#[source] Box<dyn StdError + Send + Sync>),
    /// The UDS listener thread panicked while shutting down.
    #[error("UDS listener thread panicked")]
    ListenerThreadPanicked,
    /// The UDS listener stopped before reporting startup readiness.
    #[error("UDS listener failed to report readiness")]
    ListenerReadinessClosed,
    /// The launch arguments conflict, or no configuration home resolves.
    #[error("configuration: {0}")]
    Config(String),
    /// A smoke suite did not resolve to any Luau scripts.
    #[error("no .luau scripts found under {0}")]
    NoScripts(PathBuf),
}

impl Error {
    /// Wrap an application-specific setup error.
    pub fn app(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self::App(error.into())
    }

    /// Wrap an I/O error of the file at `path`, which the error of the system
    /// does not name.
    pub(crate) fn file(path: &Path, error: &io::Error) -> Self {
        Self::Io(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        ))
    }
}

impl From<TurnError> for Error {
    fn from(failure: TurnError) -> Self {
        Self::Canopy(failure.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_error_preserves_source_chain() {
        let error = Error::app(io::Error::other("setup exploded"));
        let source = StdError::source(&error).expect("app error source");

        assert_eq!(source.to_string(), "setup exploded");
    }
}
