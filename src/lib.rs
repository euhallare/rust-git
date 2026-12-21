//! `mini-git`: a small, Git-compatible version control system.

pub mod checkout;
pub mod cli;
pub mod commit;
pub mod config;
pub mod date;
pub mod diff;
pub mod error;
pub mod history;
pub mod identity;
pub mod ignore;
pub mod index;
pub mod object;
pub mod patch;
pub mod repo;
pub mod status;
pub mod tree;
pub mod worktree;

pub use error::{Error, Result};

use std::fs;
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use cli::{Cli, Command};
use commit::Commit;
use config::Config;
use history::History;
use identity::Role;
use index::Index;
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
        Command::CatFile {
            pretty,
            show_type,
            object,
            ..
        } => {
            let mode = if show_type {
                CatMode::Type
            } else if pretty {
                CatMode::Pretty
            } else {
                CatMode::Size
            };
            cat_file(mode, &object)
        }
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
        Command::Add { paths } => add(&paths),
        Command::Status { .. } => run_status(),
        Command::Diff {
            cached,
            context,
            paths,
        } => run_diff(cached, context, &paths),
        Command::Checkout { new_branch, target } => run_checkout(new_branch, &target),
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

/// What `cat-file` should print about an object.
#[derive(Debug, Clone, Copy)]
enum CatMode {
    /// `-p`: the content.
    Pretty,
    /// `-t`: the kind (`blob`, `tree`, ...).
    Type,
    /// `-s`: the content length in bytes.
    Size,
}

/// `cat-file (-p|-t|-s) <id>`. `-p` prints blobs and commits as raw bytes and
/// trees like `ls-tree`; `-t` and `-s` work for every object kind.
fn cat_file(mode: CatMode, id: &ObjectId) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let obj = repo.read_object(id)?;
    let mut out = io::stdout().lock();
    match mode {
        CatMode::Type => return writeln!(out, "{}", obj.kind).map_err(stdout_err),
        CatMode::Size => return writeln!(out, "{}", obj.content.len()).map_err(stdout_err),
        CatMode::Pretty => {}
    }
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

/// `write-tree`: write the index as tree objects and print the root tree id.
fn write_tree() -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let id = Index::load(&repo)?.write_tree(&repo)?;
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

/// `commit -m <msg>...`: commit the index, write a commit, advance HEAD.
fn run_commit(messages: &[String]) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;

    // Validate everything cheap *before* writing any objects.
    let message = commit::clean_message(&messages.join("\n\n")).ok_or(Error::EmptyMessage)?;
    let config = Config::load(repo.git_dir())?;
    let author = identity::resolve(Role::Author, &config)?;
    let committer = identity::resolve(Role::Committer, &config)?;

    let head = repo.head()?;
    let parent = repo.head_commit()?;
    let tree = Index::load(&repo)?.write_tree(&repo)?;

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

/// `add <path>...`: stage files, whole directories, or deletions.
///
/// The index is saved only if every path succeeded, so a typo in one path
/// can't leave a half-updated staging area.
fn add(paths: &[PathBuf]) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let cwd = std::env::current_dir().map_err(Error::at(Path::new(".")))?;
    let mut index = Index::load(&repo)?;
    for path in paths {
        let rel = worktree::relative_path(&repo, &cwd, path)?;
        worktree::stage_path(&repo, &mut index, &rel)?;
    }
    index.save(&repo)
}

/// `status`: staged, unstaged and untracked changes in the short format.
fn run_status() -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let status = status::compute(&repo)?;
    let mut out = BufWriter::new(io::stdout().lock());
    status.write_short(&mut out).map_err(stdout_err)?;
    out.flush().map_err(stdout_err)
}

/// `diff [--cached] [-U<n>] [<path>...]`: unified diff of what changed.
fn run_diff(cached: bool, context: usize, paths: &[PathBuf]) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let cwd = std::env::current_dir().map_err(Error::at(Path::new(".")))?;
    let filters = paths
        .iter()
        .map(|path| {
            Ok(worktree::relative_path(&repo, &cwd, path)?
                .as_os_str()
                .as_bytes()
                .to_vec())
        })
        .collect::<Result<Vec<_>>>()?;

    let mut out = BufWriter::new(io::stdout().lock());
    for pair in patch::collect(&repo, cached, &filters)? {
        patch::write_pair(&mut out, &pair, context).map_err(stdout_err)?;
    }
    out.flush().map_err(stdout_err)
}

/// `checkout [-b] <target>`: switch branches or detach HEAD at a commit.
fn run_checkout(new_branch: bool, target: &str) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    if new_branch {
        checkout::create_branch_and_switch(&repo, target)?;
        println!("Switched to a new branch '{target}'");
        return Ok(());
    }

    let (head, id) = checkout::resolve_target(&repo, target)?;
    checkout::switch(&repo, &head, id)?;
    match &head {
        Head::Branch(name) => {
            let short = name.strip_prefix("refs/heads/").unwrap_or(name.as_str());
            println!("Switched to branch '{short}'");
        }
        Head::Detached(_) => {
            let commit = repo.read_commit(&id)?;
            let subject = commit.message.lines().next().unwrap_or("");
            println!("HEAD is now at {} {subject}", id.short());
        }
    }
    Ok(())
}
