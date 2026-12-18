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
}
