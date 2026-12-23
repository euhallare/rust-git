//! Restore selected paths from the index or a revision. Whole resets and
//! merge abort also use the checked worktree plan below.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::checkout::{self, Snapshot};
use crate::error::{Error, Result};
use crate::index::Index;
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{LockedWrite, Repository};
use crate::tree::EntryMode;
use crate::{revision, worktree};

pub(crate) fn run(
    repo: &Repository,
    source: Option<&str>,
    staged: bool,
    working: bool,
    args: &[PathBuf],
) -> Result<()> {
    let mut index = Index::load(repo)?;
    let source = source.or(staged.then_some("HEAD"));
    let wanted = match source {
        None => index
            .iter()
            .map(|(p, e)| (p.to_vec(), (e.mode, e.id)))
            .collect(),
        Some(spec) => {
            let id = revision::resolve(repo, spec)?;
            match repo.read_object(&id)?.kind {
                ObjectKind::Tree => checkout::snapshot_of_tree(repo, &id)?,
                ObjectKind::Commit | ObjectKind::Tag => {
                    checkout::snapshot_of_commit(repo, &revision::peel_to_commit(repo, id)?)?
                }
                ObjectKind::Blob => return Err(Error::NotATree(id)),
            }
        }
    };
    let selected = worktree::select_paths(
        repo,
        args,
        index.paths().chain(wanted.keys().map(Vec::as_slice)),
        true,
    )?;
    if source.is_none()
        && let Some((path, _)) = index.conflicts().find(|(p, _)| selected.contains(*p))
    {
        return Err(Error::UnmergedPath(PathBuf::from(OsStr::from_bytes(path))));
    }

    let plan = if working {
        repo.check_lock("index")?;
        let paths = selected.iter().map(Vec::as_slice).collect();
        Some(WorktreePlan::plan(
            repo,
            &index,
            &wanted,
            paths,
            Operation::Restore,
        )?)
    } else {
        for path in &selected {
            // A regular file can remain on disk while the index contains
            // its descendants. Index::insert removes the conflicting entry.
            worktree::inspect_parents(repo.work_tree(), path, &selected)?;
            if let Some(&(mode, id)) = wanted.get(path) {
                validate_blob(repo, mode, id)?;
            }
        }
        None
    };
    let lock = if staged {
        index.replace_selected(&wanted, &selected);
        Some(LockedWrite::prepare(
            &repo.git_dir().join("index"),
            &index.encode()?,
        )?)
    } else {
        None
    };
    if let Some(plan) = plan {
        plan.apply(repo, &wanted)?;
    }
    if let Some(lock) = lock {
        lock.commit()?;
    }
    Ok(())
}

fn validate_blob(repo: &Repository, mode: EntryMode, id: ObjectId) -> Result<()> {
    if mode == EntryMode::Submodule {
        return Err(Error::Unsupported("restoring submodules"));
    }
    let obj = repo.read_object(&id)?;
    if obj.kind != ObjectKind::Blob {
        return Err(Error::NotABlob(id));
    }
    if mode == EntryMode::Symlink && (obj.content.is_empty() || obj.content.contains(&0)) {
        return Err(Error::Unsupported("invalid symlink target"));
    }
    Ok(())
}

/// Restore may replace a selected untracked file or a regular file blocking
/// its path. Reset and abort retain their existing local-work checks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Restore,
    HardReset,
    Abort,
}

/// Only exact, checked file paths may be removed. Never recursively delete
/// directories or follow a symlink into a different working tree.
#[derive(Default)]
pub(crate) struct WorktreePlan {
    remove: BTreeSet<Vec<u8>>,
    write: Vec<Vec<u8>>,
}

impl WorktreePlan {
    pub(crate) fn plan(
        repo: &Repository,
        index: &Index,
        wanted: &Snapshot,
        paths: BTreeSet<&[u8]>,
        operation: Operation,
    ) -> Result<Self> {
        let mut plan = Self::default();
        let mut directories = Vec::new();
        for path in paths {
            let rel = Path::new(OsStr::from_bytes(path));
            let conflict = || Error::UnsafePath(rel.to_owned());
            if path
                .split(|&c| c == b'/')
                .any(|p| matches!(p, b"" | b"." | b".." | b".git"))
            {
                return Err(Error::InvalidIndex("unsafe restore path"));
            }
            let target = wanted.get(path).copied();
            if target.is_some()
                && path
                    .iter()
                    .enumerate()
                    .any(|(i, &c)| c == b'/' && wanted.contains_key(&path[..i]))
            {
                return Err(Error::InvalidTree("file is also a directory"));
            }
            let staged = index.get(path).map(|e| (e.mode, e.id));
            let unresolved = staged.is_none() && index.tracks(path);
            if operation == Operation::Abort && !unresolved && staged == target {
                continue;
            }
            if matches!(staged, Some((EntryMode::Submodule, _))) {
                return Err(Error::Unsupported("restoring submodules"));
            }
            if let Some((mode, id)) = target {
                validate_blob(repo, mode, id)?;
            }
            let abs = repo.work_tree().join(rel);
            let disk = match worktree::inspect_parents(repo.work_tree(), path, &plan.remove)? {
                worktree::Parents::Present => worktree::working_entry(&abs)?,
                worktree::Parents::Missing => None,
                worktree::Parents::File(prefix) if operation == Operation::Restore => {
                    if target.is_some() {
                        plan.remove.insert(prefix.to_vec());
                    }
                    None
                }
                worktree::Parents::File(prefix) => {
                    return Err(Error::UnsafePath(OsStr::from_bytes(prefix).into()));
                }
            };
            if operation == Operation::Abort && !unresolved && disk.is_some() && disk != staged {
                return Err(conflict());
            }
            if disk == target {
                continue;
            }
            match disk {
                Some((EntryMode::Tree, _)) => {
                    // Directory-to-file transitions are safe only if every
                    // descendant is already scheduled for removal.
                    if target.is_some() {
                        directories.push(abs);
                    }
                }
                Some(_) if operation != Operation::Restore && !index.tracks(path) => {
                    return Err(conflict());
                }
                Some(_) => {
                    plan.remove.insert(path.to_vec());
                }
                None => (),
            }
            if target.is_some() {
                plan.write.push(path.to_vec());
            }
        }
        for dir in directories {
            plan.check_directory(repo.work_tree(), &dir)?;
        }
        Ok(plan)
    }

    fn check_directory(&self, root: &Path, dir: &Path) -> Result<()> {
        let mut children = fs::read_dir(dir).map_err(Error::at(dir))?.peekable();
        if children.peek().is_none() {
            return Err(Error::UnsafePath(dir.to_owned()));
        }
        for child in children {
            let child = child.map_err(Error::at(dir))?;
            let path = child.path();
            if child.file_type().map_err(Error::at(&path))?.is_dir() {
                self.check_directory(root, &path)?;
            } else {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| Error::PathOutsideRepository(path.clone()))?;
                if !self.remove.contains(rel.as_os_str().as_bytes()) {
                    return Err(Error::UnsafePath(rel.to_owned()));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn apply(self, repo: &Repository, wanted: &Snapshot) -> Result<()> {
        let root = repo.work_tree();
        for path in self.remove {
            checkout::remove_tracked(root, &root.join(OsStr::from_bytes(&path)))?;
        }
        for path in self.write {
            let (mode, id) = wanted[&path];
            checkout::write_entry(repo, &root.join(OsStr::from_bytes(&path)), mode, &id)?;
        }
        Ok(())
    }
}
