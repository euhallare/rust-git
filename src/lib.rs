//! `mini-git`: a small, Git-compatible version control system.

pub mod cli;
pub mod commit;
pub mod config;
pub mod date;
pub mod error;
pub mod history;
pub mod identity;
pub mod object;
pub mod repo;
pub mod tree;
pub mod worktree;

pub use error::{Error, Result};

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use cli::{Cli, Command};
use commit::Commit;
use config::Config;
use history::History;
use identity::Role;
use object::{ObjectId, ObjectKind};
use repo::{Head, InitOutcome, Repository};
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
        Command::Commit { messages } => run_commit(&messages),
        Command::Log => run_log(),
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

/// `cat-file -p <id>`: blobs and commits print raw bytes, trees print like `ls-tree`.
fn cat_file(id: &ObjectId) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let obj = repo.read_object(id)?;
    let mut out = io::stdout().lock();
    match obj.kind {
        ObjectKind::Blob | ObjectKind::Commit => {
            // Raw bytes, no added newline: the content is printed exactly as stored.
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

/// `commit -m <msg>...`: snapshot the working tree, write a commit, advance HEAD.
fn run_commit(messages: &[String]) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;

    // Validate everything cheap *before* writing any objects.
    let message = commit::clean_message(&messages.join("\n\n")).ok_or(Error::EmptyMessage)?;
    let config = Config::load(repo.git_dir())?;
    let author = identity::resolve(Role::Author, &config)?;
    let committer = identity::resolve(Role::Committer, &config)?;

    let head = repo.head()?;
    let parent = repo.head_commit()?;
    let tree = worktree::write_tree(&repo)?;

    let previous_tree = match &parent {
        Some(id) => repo.read_commit(id)?.tree,
        None => object::hash_object(ObjectKind::Tree, &[]),
    };
    if tree == previous_tree {
        return Err(Error::NothingToCommit);
    }

    let new_commit = Commit {
        tree,
        parents: parent.into_iter().collect(),
        author,
        committer,
        message,
    };
    let id = repo.write_object(ObjectKind::Commit, &new_commit.encode())?;
    repo.update_head(&id)?;

    let location = match &head {
        Head::Branch(name) => name.strip_prefix("refs/heads/").unwrap_or(name.as_str()),
        Head::Detached(_) => "detached HEAD",
    };
    let root_marker = if new_commit.parents.is_empty() {
        " (root-commit)"
    } else {
        ""
    };
    let subject = new_commit.message.lines().next().unwrap_or("");
    println!("[{location}{root_marker} {}] {subject}", id.short());
    Ok(())
}

/// `log`: print history from HEAD in `git log`'s default format.
fn run_log() -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let start = repo.head_commit()?.ok_or(Error::NoCommits)?;

    let mut out = BufWriter::new(io::stdout().lock());
    for (n, item) in History::new(&repo, start)?.enumerate() {
        let (id, commit) = item?;
        if n > 0 {
            writeln!(out).map_err(stdout_err)?;
        }
        write_log_entry(&mut out, &id, &commit).map_err(stdout_err)?;
    }
    out.flush().map_err(stdout_err)
}

/// One `git log` entry. Message lines are indented four spaces, including
/// blank lines inside the message (git does the same).
fn write_log_entry<W: Write>(out: &mut W, id: &ObjectId, commit: &Commit) -> io::Result<()> {
    writeln!(out, "commit {id}")?;
    if commit.parents.len() > 1 {
        let parents: Vec<String> = commit.parents.iter().map(ObjectId::short).collect();
        writeln!(out, "Merge: {}", parents.join(" "))?;
    }
    writeln!(
        out,
        "Author: {} <{}>",
        commit.author.name, commit.author.email
    )?;
    writeln!(
        out,
        "Date:   {}",
        date::format_log_date(&commit.author.when)
    )?;
    writeln!(out)?;
    for line in commit
        .message
        .lines()
        .skip_while(|line| line.trim().is_empty())
    {
        writeln!(out, "    {line}")?;
    }
    Ok(())
}
