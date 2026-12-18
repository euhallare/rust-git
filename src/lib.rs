//! `mini-git`: a small, Git-compatible version control system.

pub mod cli;
pub mod error;
pub mod object;
pub mod repo;
pub mod tree;
pub mod worktree;

pub use error::{Error, Result};

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use cli::{Cli, Command};
use object::{ObjectId, ObjectKind};
use repo::{InitOutcome, Repository};
use tree::{EntryMode, TreeEntry};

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
        Command::WriteTree => write_tree(),
        Command::LsTree {
            recursive,
            name_only,
            tree: id,
        } => ls_tree(
            &id,
            ListOptions {
                recursive,
                name_only,
            },
        ),
    }
}

/// Wraps a failure to write to standard output.
fn stdout_err(source: io::Error) -> Error {
    Error::Io {
        path: "<stdout>".into(),
        source,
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

/// `cat-file -p <id>`: blobs print raw bytes, trees print like `ls-tree`.
fn cat_file(id: &ObjectId) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let obj = repo.read_object(id)?;
    let mut out = io::stdout().lock();
    match obj.kind {
        ObjectKind::Blob => {
            // Raw bytes, no added newline: blobs aren't necessarily UTF-8 text.
            out.write_all(&obj.content).map_err(stdout_err)?;
            out.flush().map_err(stdout_err)
        }
        ObjectKind::Tree => {
            for entry in tree::parse(&obj.content)? {
                write_entry(&mut out, &entry, &entry.name, false).map_err(stdout_err)?;
            }
            out.flush().map_err(stdout_err)
        }
        other => Err(Error::UnsupportedKind(other)),
    }
}

/// `write-tree`: snapshot the working tree and print the root tree id.
fn write_tree() -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let id = worktree::write_tree(&repo)?;
    println!("{id}");
    Ok(())
}

/// Flags for `ls-tree`.
#[derive(Debug, Clone, Copy)]
struct ListOptions {
    recursive: bool,
    name_only: bool,
}

/// `ls-tree [-r] [--name-only] <tree>`
fn ls_tree(id: &ObjectId, opts: ListOptions) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let mut out = BufWriter::new(io::stdout().lock());
    list_tree(&repo, id, b"", opts, &mut out)?;
    out.flush().map_err(stdout_err)
}

/// Prints one tree; with `-r`, descends into subtrees using `/`-joined paths.
fn list_tree<W: Write>(
    repo: &Repository,
    id: &ObjectId,
    prefix: &[u8],
    opts: ListOptions,
    out: &mut W,
) -> Result<()> {
    for entry in repo.read_tree(id)? {
        let mut path = prefix.to_vec();
        path.extend_from_slice(&entry.name);

        if opts.recursive && entry.mode == EntryMode::Tree {
            path.push(b'/');
            list_tree(repo, &entry.id, &path, opts, out)?;
        } else {
            write_entry(out, &entry, &path, opts.name_only).map_err(stdout_err)?;
        }
    }
    Ok(())
}

/// Prints `<mode> <type> <id>\t<path>\n`, or just `<path>\n`.
///
/// Paths are raw bytes (file names need not be UTF-8), so they are written
/// directly rather than through `Display`.
fn write_entry<W: Write>(
    out: &mut W,
    entry: &TreeEntry,
    path: &[u8],
    name_only: bool,
) -> io::Result<()> {
    if !name_only {
        write!(
            out,
            "{} {} {}\t",
            entry.mode.ls_octal(),
            entry.mode.kind(),
            entry.id
        )?;
    }
    out.write_all(path)?;
    out.write_all(b"\n")
}
