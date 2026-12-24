//! Crate-wide error type.

use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::object::{ObjectId, ObjectKind};

/// Every way a `mini-git` operation can fail.
#[derive(Debug, Error)]
pub enum Error {
    #[error("repository integrity: {0}")]
    Integrity(String),
    #[error("remote: {0}")]
    Remote(&'static str),
    #[error("push succeeded, but the local tracking ref could not be updated: {0}")]
    Tracking(#[source] Box<Error>),
    #[error("rebase: {0}")]
    Rebase(&'static str),
    #[error(
        "rebase stopped at {0} with {1} steps remaining. Resolve conflicts with add or rm, then run rebase --continue, --skip or --abort"
    )]
    RebaseConflict(ObjectId, usize),
    #[error("no stash entries found")]
    NoStash,
    #[error("invalid stash entry: {0:?}")]
    InvalidStash(String),
    #[error("stash ref and reflog disagree or changed during the operation")]
    StashChanged,
    #[error("cannot restore the saved index; retry without --index")]
    StashIndexConflict,
    #[error("stash conflicts in:\n\t{}\nresolve with add or rm; the stash entry was kept", .0.join("\n\t"))]
    StashConflicts(Vec<String>),
    #[error("stash saved, but cleanup failed: {0}")]
    StashCleanup(Box<Error>),
    #[error("stash applied, but removal failed: {0}")]
    StashRemoval(Box<Error>),

    #[error("malformed reflog {} at line {}", .0.display(), .1)]
    InvalidReflog(PathBuf, usize),
    #[error("no reflog history for {0}")]
    NoReflog(String),
    #[error("reflog for {0} only has {1} entries")]
    ReflogRange(String, usize),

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

    #[error("invalid pack: {0}")]
    Pack(&'static str),

    /// No object exists for this id.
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

    /// A commit object's body doesn't follow the commit format.
    #[error("invalid commit object: {0}")]
    InvalidCommit(&'static str),

    /// The id names an object that is not a commit.
    #[error("object {0} is not a commit")]
    NotACommit(ObjectId),

    /// A reference name or `HEAD` file is malformed or unsafe.
    #[error("invalid reference: {0:?}")]
    InvalidRef(String),

    /// A date string isn't in the supported raw form.
    #[error("invalid date {0:?}: expected \"<unix seconds> <+HHMM>\"")]
    InvalidDate(String),

    /// No author/committer name and email could be found.
    #[error(
        "identity unknown: set user.name and user.email in your git config, \
         or the GIT_AUTHOR_*/GIT_COMMITTER_* environment variables"
    )]
    MissingIdentity,

    /// The commit message is empty after cleanup.
    #[error("aborting commit due to empty commit message")]
    EmptyMessage,

    /// The new tree is identical to the parent's tree.
    #[error("nothing to commit: the index matches the current commit")]
    NothingToCommit,

    /// `log` was asked for on a branch with no commits.
    #[error("your current branch does not have any commits yet")]
    NoCommits,

    /// The index file is malformed.
    #[error("invalid index file: {0}")]
    InvalidIndex(&'static str),

    /// A requested path lies outside the working tree (or inside `.git`).
    #[error("path {0:?} is outside the repository or inside .git")]
    PathOutsideRepository(PathBuf),

    /// A requested path did not match the available entries.
    #[error("pathspec {0:?} did not match any files")]
    PathspecNoMatch(PathBuf),

    #[error("refusing to remove directory {0:?} without -r")]
    RecursiveRequired(PathBuf),

    #[error("cannot remove {path:?}: {reason}")]
    UnsafeRemoval { path: PathBuf, reason: &'static str },

    #[error("cannot restore unmerged path {0:?} from the index")]
    UnmergedPath(PathBuf),

    /// Switching would destroy uncommitted work.
    #[error("local changes would be overwritten by checkout:\n\t{}", .0.join("\n\t"))]
    CheckoutConflict(Vec<String>),

    /// The checkout target is neither a branch nor a commit id.
    #[error("unknown branch or commit: {0:?}")]
    UnknownRevision(String),

    /// The branch name breaks Git's naming rules.
    #[error("invalid branch name: {0:?}")]
    InvalidBranchName(String),

    /// `checkout -b` named a branch that already exists.
    #[error("a branch named {0:?} already exists")]
    BranchExists(String),

    /// A tree entry that should be a file points at a non-blob object.
    #[error("object {0} is not a blob")]
    NotABlob(ObjectId),

    /// An abbreviated object id matches more than one object.
    #[error("short object id {0:?} is ambiguous")]
    AmbiguousRevision(String),

    /// `rev^N` or `rev~N` asked for a parent the commit doesn't have.
    #[error("{rev:?} has no parent number {number}")]
    NoSuchParent { rev: String, number: usize },

    /// `branch -d`/`-m` named a branch that doesn't exist.
    #[error("branch {0:?} not found")]
    NoSuchBranch(String),

    /// `branch -d` on a branch whose commits aren't all reachable from `HEAD`.
    #[error("the branch {0:?} is not fully merged (use -D to delete it anyway)")]
    NotFullyMerged(String),

    /// The branch can't be deleted because it is the one checked out.
    #[error("cannot delete the branch {0:?}: it is checked out")]
    BranchCheckedOut(String),

    #[error("no merge in progress (MERGE_HEAD missing)")]
    NoMerge,

    #[error("operation would overwrite local work or an unsafe path: {0:?}")]
    UnsafePath(PathBuf),

    #[error("{0:?} is both a revision and a path; use -- to disambiguate")]
    AmbiguousPath(PathBuf),

    #[error("unmerged paths remain; resolve them and use add first")]
    Unmerged,

    #[error("a merge is already in progress; resolve it and commit first")]
    MergeInProgress,

    #[error("a {0} is in progress; use {0} --continue or {0} --abort")]
    ReplayInProgress(&'static str),

    #[error("no {0} in progress")]
    NoReplay(&'static str),

    #[error("{0} conflicts in:\n\t{paths}\nresolve with add or rm, then run {0} --continue or {0} --abort", paths=.1.join("\n\t"))]
    ReplayConflicts(&'static str, Vec<String>),

    #[error(
        "empty cherry-pick; stage changes and run cherry-pick --continue or cherry-pick --abort"
    )]
    EmptyPick,

    #[error("commit staged changes before starting this operation")]
    StagedChanges,

    #[error("merge conflicts in:\n\t{}\nresolve conflicts, then use add and commit -m", .0.join("\n\t"))]
    MergeConflicts(Vec<String>),

    /// Two commits have no common ancestor.
    #[error("no common ancestor found")]
    NoMergeBase,

    /// The command was used with the wrong arguments.
    #[error("usage: {0}")]
    Usage(&'static str),

    /// A feature that mini-git deliberately doesn't implement.
    #[error("not supported: {0}")]
    Unsupported(&'static str),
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
