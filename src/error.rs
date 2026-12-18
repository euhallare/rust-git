//! Crate-wide error type.

use std::io;
use std::path::PathBuf;
use thiserror::Error;

/// Every way a `mini-git` operation can fail.
#[derive(Debug, Error)]
pub enum Error {
    /// An I/O failure, tagged with the path involved so messages are useful.
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;
