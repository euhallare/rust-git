//! `merge`: bring another commit's history into the current branch.

mod content;
mod three_way;

use std::{fs, io};

use crate::checkout::{self, branch_ref};
use crate::commit::{self, Commit};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::history;
use crate::identity::{self, Role};
use crate::index::Index;
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, Repository, write_locked};
use crate::revision;

/// What a merge did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The target was already contained in `HEAD`.
    UpToDate,
    /// `HEAD` moved forward to the target without creating a commit.
    FastForward {
        from: Option<ObjectId>,
        to: ObjectId,
    },
    /// A merge commit with two parents was created.
    MergeCommit(ObjectId),
}

/// Merges `spec` into the current `HEAD`.
///
/// `no_ff` forces a merge commit even when a fast-forward is possible, and
/// `message` replaces the default `Merge branch '<spec>'` text.
pub fn merge(repo: &Repository, spec: &str, no_ff: bool, message: Option<&str>) -> Result<Outcome> {
    let index = ensure_idle(repo)?;
    let theirs = revision::resolve_commit(repo, spec)?;
    let head = repo.head()?;
    let ours = repo.head_commit()?;

    let base = if let Some(ours) = ours {
        match history::merge_bases(repo, &ours, &theirs)?.as_slice() {
            [] => return Err(Error::NoMergeBase),
            [id] if *id == theirs => return Ok(Outcome::UpToDate),
            [id] if *id == ours => None,
            [id] => Some(*id),
            _ => return Err(Error::Unsupported("multiple best merge bases")),
        }
    } else {
        None
    };

    let Some(ours) = ours.filter(|_| no_ff || base.is_some()) else {
        checkout::switch(repo, &head, theirs)?;
        repo.update_head(&theirs)?;
        return Ok(Outcome::FastForward {
            from: ours,
            to: theirs,
        });
    };

    let text = match message {
        Some(text) => text.to_owned(),
        None => default_message(repo, spec, &head)?,
    };
    let text = commit::clean_message(&text).ok_or(Error::EmptyMessage)?;
    let Some(base) = base else {
        // --no-ff on a fast-forwardable history always takes the target tree.
        let tree = repo.read_commit(&theirs)?.tree;
        let id = write_commit(repo, ours, theirs, tree, text)?;
        checkout::switch(repo, &head, theirs)?;
        repo.update_head(&id)?;
        return Ok(Outcome::MergeCommit(id));
    };

    let current = checkout::snapshot_of_commit(repo, &ours)?;
    if !index
        .iter()
        .map(|(p, e)| (p, (e.mode, e.id)))
        .eq(current.iter().map(|(p, e)| (p.as_slice(), *e)))
    {
        return Err(Error::StagedChanges);
    }
    let ancestor = checkout::snapshot_of_commit(repo, &base)?;
    let target = checkout::snapshot_of_commit(repo, &theirs)?;
    let plan = three_way::plan(repo, &ancestor, &current, &target, spec)?;
    let update =
        checkout::Update::prepare(repo, &current, plan.files, index, Some(plan.conflicts))?;
    check_lock(repo, "index")?;
    if update.index.conflicts().next().is_some() {
        let mut msg = text.into_bytes();
        msg.extend_from_slice(b"\n# Conflicts:\n");
        let mut paths = Vec::new();
        for (path, _) in update.index.conflicts() {
            msg.extend_from_slice(b"#\t");
            msg.extend_from_slice(&crate::status::quote_path_with(path, false));
            msg.push(b'\n');
            paths.push(String::from_utf8_lossy(path).into_owned());
        }
        begin(repo, theirs, &msg)?;
        if let Err(err) = update.apply(repo, &current) {
            finish(repo)?;
            return Err(err);
        }
        return Err(Error::MergeConflicts(paths));
    }

    check_lock(
        repo,
        match &head {
            Head::Branch(name) => name,
            Head::Detached(_) => "HEAD",
        },
    )?;
    let tree = update.index.write_tree(repo)?;
    let id = write_commit(repo, ours, theirs, tree, text)?;
    update.apply(repo, &current)?;
    repo.update_head(&id)?;
    Ok(Outcome::MergeCommit(id))
}

fn write_commit(
    repo: &Repository,
    ours: ObjectId,
    theirs: ObjectId,
    tree: ObjectId,
    message: String,
) -> Result<ObjectId> {
    let config = Config::load(repo.git_dir())?;
    let merge_commit = Commit {
        tree,
        parents: vec![ours, theirs],
        author: identity::resolve(Role::Author, &config)?,
        committer: identity::resolve(Role::Committer, &config)?,
        message,
    };
    repo.write_object(ObjectKind::Commit, &merge_commit.encode())
}

/// Fail before changing files if another writer already holds the lock.
/// Actual writes still use the repository's exclusive lock and rename.
fn check_lock(repo: &Repository, name: &str) -> Result<()> {
    let lock = repo.git_dir().join(format!("{name}.lock"));
    if lock.try_exists().map_err(Error::at(&lock))? {
        return Err(Error::at(&lock)(io::ErrorKind::AlreadyExists.into()));
    }
    Ok(())
}

pub(crate) fn ensure_idle(repo: &Repository) -> Result<Index> {
    if pending(repo)?.is_some() {
        return Err(Error::MergeInProgress);
    }
    let index = Index::load(repo)?;
    index.ensure_resolved()?;
    Ok(index)
}

pub(crate) fn pending(repo: &Repository) -> Result<Option<ObjectId>> {
    let path = repo.git_dir().join("MERGE_HEAD");
    match fs::read_to_string(&path) {
        Ok(text) => text.trim().parse().map(Some),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::at(&path)(err)),
    }
}

fn begin(repo: &Repository, theirs: ObjectId, msg: &[u8]) -> Result<()> {
    let head = repo.git_dir().join("MERGE_HEAD");
    write_locked(&head, format!("{theirs}\n").as_bytes())?;
    if let Err(err) = write_locked(&repo.git_dir().join("MERGE_MSG"), msg) {
        fs::remove_file(&head).map_err(Error::at(&head))?;
        return Err(err);
    }
    Ok(())
}

pub(crate) fn finish(repo: &Repository) -> Result<()> {
    // Git also creates MERGE_MODE and AUTO_MERGE when it starts the merge.
    for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "AUTO_MERGE"] {
        let path = repo.git_dir().join(name);
        match fs::remove_file(&path) {
            Ok(()) => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(Error::at(&path)(err)),
        }
    }
    Ok(())
}

/// Git's default merge message: `Merge branch 'x'`, `Merge tag 'x'` or
/// `Merge commit 'x'`, plus ` into <branch>` unless that branch is `main` or
/// `master`.
fn default_message(repo: &Repository, spec: &str, head: &Head) -> Result<String> {
    let exists = |prefix: &str| -> Result<bool> {
        match branch_ref(spec) {
            Ok(_) => Ok(repo.resolve_ref(&format!("{prefix}{spec}"))?.is_some()),
            Err(_) => Ok(false),
        }
    };
    let kind = if exists("refs/heads/")? {
        "branch"
    } else if exists("refs/tags/")? {
        "tag"
    } else {
        "commit"
    };
    let into = match head {
        Head::Branch(name) => {
            let short = name.strip_prefix("refs/heads/").unwrap_or(name);
            if matches!(short, "main" | "master") {
                String::new()
            } else {
                format!(" into {short}")
            }
        }
        Head::Detached(_) => " into HEAD".to_owned(),
    };
    Ok(format!("Merge {kind} '{spec}'{into}"))
}
