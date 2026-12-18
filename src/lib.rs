//! `mini-git`: a small, Git-compatible version control system.

pub mod cli;
pub mod error;
pub mod repo;

pub use error::{Error, Result};

use cli::{Cli, Command};
use repo::{InitOutcome, Repository};

/// Executes a parsed command line.
pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Init { path } => {
            let (repo, outcome) = Repository::init(&path)?;
            let verb = match outcome {
                InitOutcome::Created => "Initialized empty",
                InitOutcome::Reinitialized => "Reinitialized existing",
            };
            println!("{verb} Git repository in {}/", repo.git_dir().display());
            Ok(())
        }
    }
}
