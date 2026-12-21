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

/// Supported subcommands (one more per milestone).
#[derive(Debug, Subcommand)]
pub enum Command {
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

    /// Show commit history, newest first, starting at HEAD
    Log,

    /// Stage files, directories or deletions for the next commit
    Add {
        /// Paths to stage; `.` stages the current directory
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

    /// Switch branches or check out a commit, updating the working tree
    Checkout {
        /// Create a new branch at HEAD and switch to it
        #[arg(short = 'b')]
        new_branch: bool,

        /// Branch name, or a full 40-character commit id
        target: String,
    },
}
