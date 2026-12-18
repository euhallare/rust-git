//! Crate-wide error type.

use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::object::{ObjectId, ObjectKind};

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

    /// No repository was found in the current directory or any parent.
    #[error("not a git repository (or any of the parent directories)")]
    NotARepository,

    /// The text given is not a full 40-character hex object id.
    #[error("invalid object id: {0:?}")]
    InvalidObjectId(String),

    /// No loose object exists for this id.
    #[error("object {0} not found")]
    ObjectNotFound(ObjectId),

    /// An object file exists but its contents are invalid.
    #[error("corrupt object {id}: {reason}")]
    CorruptObject { id: ObjectId, reason: &'static str },

    /// The object kind exists but we can't pretty-print it yet.
    #[error("pretty-printing {0} objects is not implemented yet")]
    UnsupportedKind(ObjectKind),

    /// A tree object's body doesn't follow the tree format.
    #[error("invalid tree object: {0}")]
    InvalidTree(&'static str),

    /// The id names an object that is not a tree.
    #[error("object {0} is not a tree")]
    NotATree(ObjectId),
}

impl Error {
    /// Returns a closure that wraps an `io::Error` with the path it concerned.
    ///
    /// Usage: `fs::read(&p).map_err(Error::at(&p))?`
    pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
        move |source| Error::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;
