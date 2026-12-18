//! `mini-git`: a small, Git-compatible version control system.

pub mod cli;
pub mod error;
pub mod object;
pub mod repo;

pub use error::{Error, Result};

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use cli::{Cli, Command};
use object::{ObjectId, ObjectKind};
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
        Command::HashObject { write, file } => hash_object(write, &file),
        Command::CatFile { object, .. } => cat_file(&object),
    }
}

/// `hash-object [-w] <file>`: hashing alone needs no repository; writing does.
fn hash_object(write: bool, file: &Path) -> Result<()> {
    let content = fs::read(file).map_err(Error::at(file))?;
    let id = if write {
        Repository::discover(Path::new("."))?.write_object(ObjectKind::Blob, &content)?
    } else {
        object::hash_object(ObjectKind::Blob, &content)
    };
    println!("{id}");
    Ok(())
}

/// `cat-file -p <id>`: blobs only for now; trees and commits come later.
fn cat_file(id: &ObjectId) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let obj = repo.read_object(id)?;
    match obj.kind {
        ObjectKind::Blob => {
            // Raw bytes, no added newline: blobs aren't necessarily UTF-8 text.
            let stdout = Path::new("<stdout>");
            let mut out = io::stdout().lock();
            out.write_all(&obj.content).map_err(Error::at(stdout))?;
            out.flush().map_err(Error::at(stdout))
        }
        other => Err(Error::UnsupportedKind(other)),
    }
}
