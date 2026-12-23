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
    /// The application factory failed to build an app instance, for the reason
    /// in the source.
    #[error("app setup failed")]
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

    /// Return the text of the error and of its sources, for a report that
    /// carries no source chain. An application's error may print its own
    /// source, so a source that ends the text so far is not repeated.
    pub(crate) fn report(&self) -> String {
        let mut text = self.to_string();
        let mut source = self.source();
        while let Some(error) = source {
            let cause = error.to_string();
            if !text.ends_with(&cause) {
                text.push_str(": ");
                text.push_str(&cause);
            }
            source = error.source();
        }
        text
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

    /// An application's error over the error that caused it.
    #[derive(Debug, Error)]
    enum Setup {
        /// Prints its source, as some errors do.
        #[error("opening the store: {0}")]
        Prints(#[source] io::Error),
        /// Leaves its source to the report.
        #[error("opening the store")]
        Leaves(#[source] io::Error),
    }

    #[test]
    fn regression_a_setup_error_names_each_cause_once() {
        for setup in [Setup::Prints, Setup::Leaves] {
            let error = Error::app(setup(io::Error::other("disk full")));
            assert_eq!(error.to_string(), "app setup failed");
            assert_eq!(
                error.report(),
                "app setup failed: opening the store: disk full"
            );
        }
    }
}
