//! Command-line interface definitions.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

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

    /// Show the contents of an object
    CatFile {
        /// Pretty-print the object's content
        #[arg(short = 'p', required = true)]
        pretty: bool,

        /// Full 40-character object id
        object: ObjectId,
    },

    /// Snapshot the working directory as tree objects and print the root tree id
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

    /// Record a snapshot of the working directory as a new commit
    Commit {
        /// Commit message; repeat -m to add paragraphs
        #[arg(short = 'm', long = "message", required = true)]
        messages: Vec<String>,
    },

    /// Show commit history, newest first, starting at HEAD
    Log,
}
