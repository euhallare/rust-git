//! `mini-git`: a small, Git-compatible version control system.

pub mod branch;
pub mod checkout;
pub mod cli;
pub mod commit;
pub mod config;
pub mod date;
pub mod diff;
pub mod error;
mod graph;
pub mod history;
pub mod identity;
pub mod ignore;
pub mod index;
mod maintenance;
pub mod merge;
pub mod object;
mod pack;
pub mod patch;
mod rebase;
mod reflog;
mod refs;
mod remote;
mod rename;
mod replay;
pub mod repo;
mod reset;
mod restore;
pub mod revision;
mod rm;
mod stash;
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
    if matches!(
        &cli.command,
        Command::Commit { .. }
            | Command::Checkout { .. }
            | Command::Merge { .. }
            | Command::CherryPick(_)
            | Command::Revert(_)
            | Command::Reset { .. }
            | Command::Stash {
                command: None
                    | Some(
                        cli::StashCommand::Push { .. }
                            | cli::StashCommand::Pop(_)
                            | cli::StashCommand::Apply(_)
                    )
            }
            | Command::Branch { rename: true, .. }
            | Command::Branch { delete: true, .. }
            | Command::Branch {
                force_delete: true,
                ..
            }
    ) {
        rebase::ensure_idle(&Repository::discover(Path::new("."))?)?;
    }
    match cli.command {
        Command::Clone { source, directory } => remote::clone(&source, &directory),
        Command::Fetch { remote } => remote::fetch(&Repository::discover(Path::new("."))?, &remote),
        Command::Push { remote, branch } => {
            remote::push(&Repository::discover(Path::new("."))?, &remote, &branch)
        }
        Command::Rebase {
            interactive,
            resume: _,
            skip,
            abort,
            upstream,
        } => rebase::run(
            &Repository::discover(Path::new("."))?,
            upstream.as_deref(),
            interactive,
            skip,
            abort,
        ),
        Command::Fsck => maintenance::fsck(),
        Command::Gc { dry_run } => maintenance::gc(dry_run),
        Command::Repack { .. } => pack::write::repack(&Repository::discover(Path::new("."))?),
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
        Command::Stash { command } => stash::run(&Repository::discover(Path::new("."))?, command),
        Command::CherryPick(args) => replay::run(replay::Kind::Pick, args),
        Command::Revert(args) => replay::run(replay::Kind::Revert, args),
        Command::Commit { messages } => {
            let repo = Repository::discover(Path::new("."))?;
            run_commit(&repo, &messages.join("\n\n"))
        }
        Command::Reflog { max_count, args } => {
            reflog::show(&Repository::discover(Path::new("."))?, &args, max_count)
        }
        Command::Log {
            oneline,
            max_count,
            revision,
        } => run_log(revision.as_deref(), oneline, max_count),
        Command::Branch {
            delete,
            force_delete,
            rename,
            args,
        } => run_branch(delete, force_delete, rename, &args),
        Command::RevParse {
            short,
            abbrev_ref,
            revs,
        } => run_rev_parse(short, abbrev_ref, &revs),
        Command::MergeBase { all, a, b } => run_merge_base(all, &a, &b),
        Command::Reset {
            soft,
            hard,
            args,
            paths,
            ..
        } => {
            let repo = Repository::discover(Path::new("."))?;
            let mode = if soft {
                reset::Mode::Soft
            } else if hard {
                reset::Mode::Hard
            } else {
                reset::Mode::Mixed
            };
            reset::run(&repo, mode, &args, paths.as_deref())
        }
        Command::Merge {
            abort,
            resume,
            no_ff,
            message,
            target,
        } => {
            let repo = Repository::discover(Path::new("."))?;
            if abort {
                merge::abort(&repo)
            } else if resume {
                run_commit(&repo, &merge::saved_message(&repo)?)
            } else {
                run_merge(
                    &repo,
                    target.as_deref().ok_or(Error::Usage("merge <target>"))?,
                    no_ff,
                    message.as_deref(),
                )
            }
        }
        Command::Add { paths } => add(&paths),
        Command::Restore {
            source,
            staged,
            worktree,
            paths,
        } => {
            let repo = Repository::discover(Path::new("."))?;
            restore::run(
                &repo,
                source.as_deref(),
                staged,
                worktree || !staged,
                &paths,
            )
        }
        Command::Rm {
            cached,
            recursive,
            force,
            paths,
        } => {
            let repo = Repository::discover(Path::new("."))?;
            rm::run(&repo, cached, recursive, force, &paths)
        }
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

/// `cat-file (-p|-t|-s) <id>`. `-p` prints blobs, tags and commits as raw bytes and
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
        ObjectKind::Blob | ObjectKind::Commit | ObjectKind::Tag => {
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
fn run_commit(repo: &Repository, text: &str) -> Result<()> {
    // Validate everything cheap *before* writing any objects.
    let message = commit::clean_message(text).ok_or(Error::EmptyMessage)?;
    let config = Config::load(repo.git_dir())?;
    let replay = replay::pending(repo)?;
    let author = match replay {
        Some(state) => state.author(repo, &config)?,
        None => identity::resolve(Role::Author, &config)?,
    };
    let committer = identity::resolve(Role::Committer, &config)?;

    let head = repo.head()?;
    let parent = repo.head_commit()?;
    let second_parent = merge::pending(repo)?;
    if let Some(id) = second_parent {
        parent.ok_or(Error::NoCommits)?;
        repo.read_commit(&id)?;
        merge::check_cleanup(repo)?;
    }
    let index = Index::load(repo)?;
    if replay.is_some() {
        index.ensure_resolved()?;
        for (_, entry) in index.iter() {
            if entry.mode != EntryMode::Submodule {
                checkout::validate_blob(repo, entry.mode, entry.id)?;
            }
        }
    }
    let tree = index.write_tree(repo)?;

    let previous_tree = match &parent {
        Some(id) => repo.read_commit(id)?.tree,
        None => object::hash_object(ObjectKind::Tree, &[]),
    };
    if tree == previous_tree && second_parent.is_none() {
        return Err(Error::NothingToCommit);
    }

    let new_commit = Commit {
        tree,
        parents: parent.into_iter().chain(second_parent).collect(),
        author,
        committer,
        message,
    };
    let id = repo.write_object(ObjectKind::Commit, &new_commit.encode())?;
    let action = match new_commit.parents.len() {
        0 => "commit (initial)",
        1 if replay.is_some_and(|state| state.kind == replay::Kind::Pick) => "commit (cherry-pick)",
        1 => "commit",
        _ => "commit (merge)",
    };
    let subject = new_commit.message.lines().next().unwrap_or("");
    repo.prepare_tip(id, &format!("{action}: {subject}"))?
        .commit()?;
    if second_parent.is_some() {
        merge::finish(repo)?;
    }
    if let Some(state) = replay {
        state.kind.finish(repo)?;
    }

    print_commit(&head, id, &new_commit);
    Ok(())
}

fn print_commit(head: &Head, id: ObjectId, new_commit: &Commit) {
    let subject = new_commit.message.lines().next().unwrap_or("");
    let location = match head {
        Head::Branch(name) => name.strip_prefix("refs/heads/").unwrap_or(name.as_str()),
        Head::Detached(_) => "detached HEAD",
    };
    let root_marker = if new_commit.parents.is_empty() {
        " (root-commit)"
    } else {
        ""
    };
    println!("[{location}{root_marker} {}] {subject}", id.short());
}

/// `log [--oneline] [-n <n>] [<rev>]`: history from `rev` (default `HEAD`).
fn run_log(revision: Option<&str>, oneline: bool, max_count: Option<usize>) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let start = match revision {
        Some(spec) => revision::resolve_commit(&repo, spec)?,
        None => repo.head_commit()?.ok_or(Error::NoCommits)?,
    };

    let mut out = BufWriter::new(io::stdout().lock());
    let walk = History::new(&repo, start)?.take(max_count.unwrap_or(usize::MAX));
    for (n, item) in walk.enumerate() {
        let (id, commit) = item?;
        if oneline {
            writeln!(out, "{} {}", id.short(), commit.subject()).map_err(stdout_err)?;
            continue;
        }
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

/// `branch`: list with no arguments, create with a name (and optional start
/// point), `-d`/`-D` to delete, `-m` to rename.
fn run_branch(delete: bool, force_delete: bool, rename: bool, args: &[String]) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    if delete || force_delete {
        if args.is_empty() {
            return Err(Error::Usage("branch -d <name>..."));
        }
        for name in args {
            let tip = branch::delete(&repo, name, force_delete)?;
            println!("Deleted branch {name} (was {}).", tip.short());
        }
        return Ok(());
    }
    if rename {
        return match args {
            [new] => branch::rename(&repo, None, new),
            [old, new] => branch::rename(&repo, Some(old), new),
            _ => Err(Error::Usage("branch -m [<old>] <new>")),
        };
    }
    match args {
        [] => {
            if let Head::Detached(id) = repo.head()? {
                println!("* (HEAD detached at {})", id.short());
            }
            let current = branch::current(&repo)?;
            for (name, _) in branch::list(&repo)? {
                let marker = if current.as_deref() == Some(name.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!("{marker} {name}");
            }
            Ok(())
        }
        [name] => branch::create(&repo, name, None).map(drop),
        [name, start] => branch::create(&repo, name, Some(start)).map(drop),
        _ => Err(Error::Usage("branch [<name> [<start-point>]]")),
    }
}

/// `rev-parse [--short] [--abbrev-ref] <rev>...`
fn run_rev_parse(short: bool, abbrev_ref: bool, revs: &[String]) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    for rev in revs {
        if abbrev_ref {
            println!("{}", revision::abbreviated_ref(&repo, rev)?);
        } else {
            let id = revision::resolve(&repo, rev)?;
            println!("{}", if short { id.short() } else { id.to_hex() });
        }
    }
    Ok(())
}

/// `merge-base [--all] <a> <b>`
fn run_merge_base(all: bool, a: &str, b: &str) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    let a = revision::resolve_commit(&repo, a)?;
    let b = revision::resolve_commit(&repo, b)?;
    let bases = history::merge_bases(&repo, &a, &b)?;
    if bases.is_empty() {
        return Err(Error::NoMergeBase);
    }
    for id in bases.iter().take(if all { usize::MAX } else { 1 }) {
        println!("{id}");
    }
    Ok(())
}

/// `merge [--no-ff] [-m <msg>] <target>`
fn run_merge(repo: &Repository, target: &str, no_ff: bool, message: Option<&str>) -> Result<()> {
    match merge::merge(repo, target, no_ff, message)? {
        merge::Outcome::UpToDate => println!("Already up to date."),
        merge::Outcome::FastForward { from, to } => {
            if let Some(from) = from {
                println!("Updating {}..{}", from.short(), to.short());
            }
            println!("Fast-forward");
        }
        merge::Outcome::MergeCommit(id) => println!("Merge commit {} created.", id.short()),
    }
    Ok(())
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
    checkout::switch_to(&repo, &head, id, target)?;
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
