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
    let original = repo
        .head_commit()?
        .map(|id| repo.prepare_orig_head(id))
        .transpose()?;
    let result = merge_inner(repo, spec, no_ff, message);
    // A conflict starts a real merge. A rejected operation must leave the
    // previous ORIG_HEAD intact.
    if let Some(saved) = original
        && matches!(result, Ok(_) | Err(Error::MergeConflicts(_)))
    {
        saved.commit()?;
    }
    result
}

fn merge_inner(
    repo: &Repository,
    spec: &str,
    no_ff: bool,
    message: Option<&str>,
) -> Result<Outcome> {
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
        let detail = if message.is_some() {
            " (no commit created; -m option ignored)"
        } else {
            ""
        };
        let tip = repo.prepare_tip(theirs, &format!("merge {spec}: Fast-forward{detail}"))?;
        checkout::update_tree(repo, theirs)?;
        tip.commit()?;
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
        let tip = repo.prepare_tip(
            id,
            &format!("merge {spec}: Merge made by the 'ort' strategy."),
        )?;
        checkout::update_tree(repo, theirs)?;
        tip.commit()?;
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
    repo.check_lock("index")?;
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

    repo.check_lock(match &head {
        Head::Branch(name) => name,
        Head::Detached(_) => "HEAD",
    })?;
    let tree = update.index.write_tree(repo)?;
    let id = write_commit(repo, ours, theirs, tree, text)?;
    let tip = repo.prepare_tip(
        id,
        &format!("merge {spec}: Merge made by the 'ort' strategy."),
    )?;
    update.apply(repo, &current)?;
    tip.commit()?;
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

pub(crate) fn ensure_idle(repo: &Repository) -> Result<Index> {
    if pending(repo)?.is_some() {
        return Err(Error::MergeInProgress);
    }
    let index = Index::load(repo)?;
    index.ensure_resolved()?;
    Ok(index)
}

pub(crate) fn pending(repo: &Repository) -> Result<Option<ObjectId>> {
    repo.read_pseudoref("MERGE_HEAD")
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

const STATE: [&str; 4] = ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "AUTO_MERGE"];

/// Avoid following unexpected links or losing an autostash we cannot apply.
pub(crate) fn check_cleanup(repo: &Repository) -> Result<()> {
    if repo
        .git_dir()
        .join("MERGE_AUTOSTASH")
        .symlink_metadata()
        .is_ok()
    {
        return Err(Error::Unsupported("merge autostash"));
    }
    repo.check_lock("index")?;
    repo.check_lock("HEAD")?;
    for name in STATE {
        repo.check_lock(name)?;
        let path = repo.git_dir().join(name);
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => return Err(Error::Unsupported("non-file merge state")),
            Ok(_) => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(Error::at(&path)(err)),
        }
    }
    Ok(())
}

fn require_pending(repo: &Repository) -> Result<()> {
    check_cleanup(repo)?;
    let target = pending(repo)?.ok_or(Error::NoMerge)?;
    repo.read_commit(&target)?;
    repo.head_commit()?.ok_or(Error::NoCommits)?;
    Ok(())
}

/// HEAD has not moved during a conflict. This also recovers older merges
/// which did not record ORIG_HEAD.
pub fn abort(repo: &Repository) -> Result<()> {
    require_pending(repo)?;
    crate::reset::abort(repo)
}

pub(crate) fn saved_message(repo: &Repository) -> Result<String> {
    require_pending(repo)?;
    Index::load(repo)?.ensure_resolved()?;
    let path = repo.git_dir().join("MERGE_MSG");
    let text = fs::read_to_string(&path).map_err(Error::at(&path))?;
    Ok(text
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub(crate) fn finish(repo: &Repository) -> Result<()> {
    // Git also creates MERGE_MODE and AUTO_MERGE when it starts the merge.
    for name in STATE {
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
