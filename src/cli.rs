//! Command-line interface definitions.

use std::path::PathBuf;

use clap::{ArgGroup, Parser, Subcommand};

use crate::object::ObjectId;

/// A Git-compatible mini version control system.
#[derive(Debug, Parser)]
#[command(name = "mini-git", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// A single commit or a recovery action for the current operation.
#[derive(Debug, clap::Args)]
#[group(required = true, multiple = false)]
pub struct ReplayArgs {
    /// Commit whose change to apply or undo
    pub revision: Option<String>,
    /// Commit the staged resolution
    #[arg(long = "continue")]
    pub resume: bool,
    /// Restore the starting state
    #[arg(long)]
    pub abort: bool,
}

/// Save or restore tracked work.
#[derive(Debug, Subcommand)]
pub enum StashCommand {
    /// Save tracked edits and restore HEAD
    Push {
        /// Describe the saved work
        #[arg(short = 'm', long)]
        message: Option<String>,
    },
    /// List entries, newest first
    List,
    /// Restore an entry and keep it in the stack
    Apply(StashApply),
    /// Drop an entry after restoring it successfully
    Pop(StashApply),
    /// Remove one saved entry
    Drop { entry: Option<String> },
}

#[derive(Debug, clap::Args)]
pub struct StashApply {
    /// Restore the saved staged changes too
    #[arg(long)]
    pub index: bool,
    /// Entry number or stash@{N} (default 0)
    pub entry: Option<String>,
}

/// Supported subcommands (one more per milestone).
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Clone a local or SSH repository and configure origin
    Clone { source: PathBuf, directory: PathBuf },
    /// Fetch branches from a configured remote
    Fetch {
        #[arg(default_value = "origin")]
        remote: String,
    },
    /// Create or fast-forward a branch on a remote
    Push { remote: String, branch: String },
    /// Replay the current branch onto an upstream commit
    Rebase {
        /// Edit the order and actions before replaying
        #[arg(short = 'i', long, requires = "upstream")]
        interactive: bool,
        /// Resume after staging a resolution
        #[arg(long="continue",conflicts_with_all=["upstream","skip","abort"])]
        resume: bool,
        /// Discard the stopped step and advance
        #[arg(long,conflicts_with_all=["upstream","abort"])]
        skip: bool,
        /// Restore the original branch and tracked files
        #[arg(long, conflicts_with = "upstream")]
        abort: bool,
        #[arg(required_unless_present_any=["resume","abort","skip"])]
        upstream: Option<String>,
    },
    /// Save tracked edits or restore a stash (defaults to push)
    Stash {
        #[command(subcommand)]
        command: Option<StashCommand>,
    },

    /// Apply one commit's change to the current HEAD
    CherryPick(ReplayArgs),
    /// Undo one commit's change in a new commit
    Revert(ReplayArgs),

    /// Display local ref updates, newest first
    Reflog {
        #[arg(short = 'n', long)]
        max_count: Option<usize>,
        #[arg(value_name = "show|ref", num_args = 0..=2)]
        args: Vec<String>,
    },
    /// Verify stored objects, references and connectivity
    Fsck,
    /// Pack protected history and collect expired loose objects
    Gc {
        /// Print the collection plan without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Pack objects reachable from HEAD and local refs
    Repack {
        #[arg(short = 'a', required = true)]
        all: bool,
    },
    /// Create an empty repository (or re-initialize an existing one)
    Init {
        /// Directory to initialize; created if missing
        #[arg(default_value = ".")]
        path: PathBuf,
    },

    /// Compute the object id of a file, optionally storing it as a blob
    HashObject {
        /// Write the object into the object database
        #[arg(short = 'w')]
        write: bool,

        /// File to hash
        file: PathBuf,
    },

    /// Show the contents, type or size of an object
    #[command(group(ArgGroup::new("mode").required(true).args(["pretty", "show_type", "show_size"])))]
    CatFile {
        /// Pretty-print the object's content
        #[arg(short = 'p')]
        pretty: bool,

        /// Print the object's type
        #[arg(short = 't', id = "show_type")]
        show_type: bool,

        /// Print the object's size in bytes
        #[arg(short = 's', id = "show_size")]
        show_size: bool,

        /// Full 40-character object id
        object: ObjectId,
    },

    /// Write the index as tree objects and print the root tree id
    WriteTree,

    /// List the entries of a tree object
    LsTree {
        /// Recurse into subtrees, listing only files and symlinks
        #[arg(short = 'r')]
        recursive: bool,

        /// Print only the paths
        #[arg(long = "name-only")]
        name_only: bool,

        /// Full 40-character tree id
        tree: ObjectId,
    },

    /// Record the staged snapshot (the index) as a new commit
    Commit {
        /// Commit message; repeat -m to add paragraphs
        #[arg(short = 'm', long = "message", required = true)]
        messages: Vec<String>,
    },

    /// Show commit history, newest first, starting at HEAD or a given revision
    Log {
        /// One line per commit: abbreviated id and subject
        #[arg(long)]
        oneline: bool,

        /// Stop after this many commits
        #[arg(short = 'n', long = "max-count")]
        max_count: Option<usize>,

        /// Where to start (default: HEAD)
        revision: Option<String>,
    },

    /// Stage files, directories or deletions for the next commit
    Add {
        /// Paths to stage; `.` stages the current directory
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },

    /// Restore selected paths from the index or a tree
    Restore {
        /// Read from a revision or tree instead of the default source
        #[arg(short = 's', long, value_name = "TREE")]
        source: Option<String>,

        /// Restore index entries (defaults to HEAD as source)
        #[arg(short = 'S', long)]
        staged: bool,

        /// Restore working files (default without --staged)
        #[arg(short = 'W', long)]
        worktree: bool,

        /// Files or directories to restore
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },

    /// Remove tracked paths from the index and optionally the working tree
    Rm {
        /// Leave working files alone
        #[arg(long)]
        cached: bool,

        /// Allow removal of tracked descendants of a directory
        #[arg(short = 'r')]
        recursive: bool,

        /// Allow removal despite staged or local changes
        #[arg(short = 'f', long)]
        force: bool,

        /// Files or directories to remove
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },

    /// Show staged, unstaged and untracked changes (short format)
    Status {
        /// Short format (the default; accepted for compatibility with git)
        #[arg(short = 's', long = "short")]
        short: bool,

        /// Stable machine-readable output (identical to the short format)
        #[arg(long)]
        porcelain: bool,
    },

    /// Show changes between the index and the working tree (or HEAD and the index)
    Diff {
        /// Compare HEAD with the index instead of the index with the working tree
        #[arg(long, visible_alias = "staged")]
        cached: bool,

        /// Lines of context around each change
        #[arg(short = 'U', long = "unified", default_value_t = 3)]
        context: usize,

        /// Only show changes below these paths
        paths: Vec<PathBuf>,
    },

    /// List, create, delete or rename branches
    Branch {
        /// Delete the named branches (only if fully merged into HEAD)
        #[arg(short = 'd', long = "delete", conflicts_with_all = ["force_delete", "rename"])]
        delete: bool,

        /// Delete the named branches even if not merged
        #[arg(short = 'D', id = "force_delete", conflicts_with = "rename")]
        force_delete: bool,

        /// Rename a branch: `-m [<old>] <new>`
        #[arg(short = 'm', long = "move")]
        rename: bool,

        /// Names (and for creation an optional start point)
        args: Vec<String>,
    },

    /// Print the full id of each revision (`HEAD~2`, `main^2`, `v1.0`, ...)
    RevParse {
        /// Print abbreviated ids (7 digits)
        #[arg(long)]
        short: bool,

        /// Print the short name of a ref instead of its id
        #[arg(long)]
        abbrev_ref: bool,

        /// Revisions to resolve
        #[arg(required = true)]
        revs: Vec<String>,
    },

    /// Print the best common ancestor of two commits
    MergeBase {
        /// Print every best common ancestor, not just the newest
        #[arg(long)]
        all: bool,

        /// First commit
        a: String,

        /// Second commit
        b: String,
    },

    /// Move the current tip or restore selected paths in the index
    #[command(group(ArgGroup::new("mode").args(["soft", "mixed", "hard"])))]
    Reset {
        /// Keep the index and working files
        #[arg(long)]
        soft: bool,
        /// Reset the index and keep working files (default)
        #[arg(long)]
        mixed: bool,
        /// Discard tracked changes in the index and working tree
        #[arg(long)]
        hard: bool,
        /// Optional revision followed by paths
        #[arg(value_name = "REV_OR_PATH")]
        args: Vec<PathBuf>,
        /// Explicit paths after --
        #[arg(last = true, value_name = "PATH")]
        paths: Option<Vec<PathBuf>>,
    },

    /// Merge another branch or commit into the current branch
    Merge {
        /// Create a merge commit even when a fast-forward is possible
        #[arg(long)]
        no_ff: bool,

        /// Merge commit message
        #[arg(short = 'm', long = "message")]
        message: Option<String>,

        /// Abandon a pending merge and restore the pre-merge snapshot
        #[arg(long, conflicts_with_all = ["resume", "target", "message", "no_ff"])]
        abort: bool,

        /// Commit resolved paths with the saved merge message
        #[arg(long = "continue", conflicts_with_all = ["target", "message", "no_ff"])]
        resume: bool,

        /// Branch or commit to merge
        #[arg(required_unless_present_any = ["abort", "resume"])]
        target: Option<String>,
    },

    /// Switch branches or check out a commit, updating the working tree
    Checkout {
        /// Create a new branch at HEAD and switch to it
        #[arg(short = 'b')]
        new_branch: bool,

        /// Branch name, or a full 40-character commit id
        target: String,
    },
}
