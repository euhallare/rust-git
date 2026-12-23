//! Whole resets move the current tip. Path resets edit the index alone.
//! Merge abort shares the restore machinery but preserves unrelated edits.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::checkout::{self, Snapshot};
use crate::error::{Error, Result};
use crate::index::{Index, IndexEntry};
use crate::merge;
use crate::object::ObjectId;
use crate::repo::{LockedWrite, Repository};
use crate::restore::{Operation, WorktreePlan};
use crate::revision;
use crate::worktree;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Soft,
    Mixed,
    Hard,
    /// Restore only changed index paths and protect later unstaged edits.
    Abort,
}

pub(crate) fn run(
    repo: &Repository,
    mode: Mode,
    args: &[PathBuf],
    explicit_paths: Option<&[PathBuf]>,
) -> Result<()> {
    let index = Index::load(repo)?;
    let cwd = std::env::current_dir().map_err(Error::at(Path::new(".")))?;
    let (target, paths) = parse_target(repo, &index, &cwd, args, explicit_paths)?;
    if !paths.is_empty() {
        if mode != Mode::Mixed {
            return Err(Error::Usage("reset [<rev>] -- <path>..."));
        }
        let paths = paths
            .iter()
            .map(|p| {
                let rel = worktree::relative_path(repo, &cwd, p)?;
                Ok(rel.as_os_str().as_bytes().to_vec())
            })
            .collect::<Result<Vec<_>>>()?;
        let tree = snapshot(repo, target)?;
        return reset_paths(repo, index, &tree, &paths);
    }
    whole(
        repo,
        index,
        target,
        mode,
        args.first().and_then(|s| s.to_str()).unwrap_or("HEAD"),
    )
}

fn parse_target<'a>(
    repo: &Repository,
    index: &Index,
    cwd: &Path,
    args: &'a [PathBuf],
    explicit: Option<&'a [PathBuf]>,
) -> Result<(Option<ObjectId>, &'a [PathBuf])> {
    let Some((first, rest)) = args.split_first() else {
        return Ok((repo.head_commit()?, explicit.unwrap_or_default()));
    };
    if let Some(explicit) = explicit {
        if !rest.is_empty() {
            return Err(Error::Usage("reset [<rev>] -- <path>..."));
        }
        let rev = first
            .to_str()
            .ok_or(Error::Usage("reset <rev> -- <path>..."))?;
        return Ok((Some(revision::resolve_commit(repo, rev)?), explicit));
    }
    // Without --, an existing path can stand in place of the revision.
    // Never turn an unknown name into a whole-repository reset.
    let resolved = first.to_str().map(|s| revision::resolve_commit(repo, s));
    let rel = worktree::relative_path(repo, cwd, first)?;
    let raw = rel.as_os_str().as_bytes();
    let exists = cwd.join(first).symlink_metadata().is_ok();
    match resolved {
        Some(Ok(_)) if exists => Err(Error::AmbiguousPath(first.clone())),
        Some(Ok(id)) => Ok((Some(id), rest)),
        Some(Err(e)) if first.to_str().is_some_and(|s| s.contains("@{")) => Err(e),
        _ if exists || index.tracks(raw) || index.contains_dir(raw) => {
            Ok((repo.head_commit()?, args))
        }
        Some(Err(e)) => Err(e),
        None => Err(Error::PathspecNoMatch(first.clone())),
    }
}

fn snapshot(repo: &Repository, id: Option<ObjectId>) -> Result<Snapshot> {
    match id {
        Some(id) => checkout::snapshot_of_commit(repo, &id),
        None => Ok(Snapshot::new()), // default reset on an unborn branch
    }
}

fn reset_paths(
    repo: &Repository,
    mut index: Index,
    tree: &Snapshot,
    paths: &[Vec<u8>],
) -> Result<()> {
    let selected = |path: &[u8]| {
        paths.iter().any(|p| {
            p.is_empty() || path == p || (path.starts_with(p) && path.get(p.len()) == Some(&b'/'))
        })
    };
    let paths = index
        .paths()
        .chain(tree.keys().map(Vec::as_slice))
        .filter(|p| selected(p))
        .map(<[u8]>::to_vec)
        .collect();
    index.replace_selected(tree, &paths);
    index.save(repo)
}

pub(crate) fn abort(repo: &Repository, spec: &str) -> Result<()> {
    whole(
        repo,
        Index::load(repo)?,
        repo.head_commit()?,
        Mode::Abort,
        spec,
    )
}

fn whole(
    repo: &Repository,
    index: Index,
    target: Option<ObjectId>,
    mode: Mode,
    spec: &str,
) -> Result<()> {
    let old = repo.head_commit()?;
    let pending = merge::pending(repo)?.is_some();
    let replay = crate::replay::pending(repo)?;
    if mode == Mode::Soft {
        if pending {
            return Err(Error::MergeInProgress);
        }
        index.ensure_resolved()?;
    }
    if pending {
        merge::check_cleanup(repo)?;
    } else if let Some(state) = replay {
        state.kind.check_state(repo)?;
    } else {
        repo.check_lock("HEAD")?;
    }

    // Reserve each destination before applying any planned worktree changes.
    let original = old.map(|id| repo.prepare_orig_head(id)).transpose()?;
    let tip = target
        .map(|id| repo.prepare_tip(id, &format!("reset: moving to {spec}")))
        .transpose()?;
    if mode != Mode::Soft {
        restore_snapshot(repo, index, target, mode)?;
    }
    if let Some(original) = original {
        original.commit()?;
    }
    if let Some(tip) = tip {
        tip.commit()?;
    }
    if pending {
        merge::finish(repo)?;
    }
    if let Some(state) = replay {
        state.kind.finish(repo)?;
    }
    Ok(())
}

pub(crate) fn restore_snapshot(
    repo: &Repository,
    index: Index,
    target: Option<ObjectId>,
    mode: Mode,
) -> Result<()> {
    let wanted = snapshot(repo, target)?;
    let mut next = Index::default();
    for (path, &(mode, id)) in &wanted {
        next.insert(
            path.clone(),
            IndexEntry {
                mode,
                id,
                stat: Default::default(),
            },
        );
    }
    let write = LockedWrite::prepare(&repo.git_dir().join("index"), &next.encode()?)?;
    let operation = match mode {
        Mode::Hard => Some(Operation::HardReset),
        Mode::Abort => Some(Operation::Abort),
        Mode::Mixed | Mode::Soft => None,
    };
    if let Some(operation) = operation {
        let paths = index
            .paths()
            .chain(wanted.keys().map(Vec::as_slice))
            .collect();
        WorktreePlan::plan(repo, &index, &wanted, paths, operation)?.apply(repo, &wanted)?;
    }
    write.commit()?;
    Ok(())
}
