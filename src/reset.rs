//! Whole resets move the current tip. Path resets edit the index alone.
//! Merge abort shares the restore machinery but preserves unrelated edits.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::checkout::{self, Snapshot};
use crate::error::{Error, Result};
use crate::index::{Index, IndexEntry};
use crate::merge;
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, LockedWrite, Repository};
use crate::revision;
use crate::tree::EntryMode;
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
    whole(repo, index, target, mode)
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
    for p in paths {
        index.remove(p);
        index.remove_dir(p);
    }
    for (path, &(mode, id)) in tree {
        if selected(path) {
            index.insert(
                path.clone(),
                IndexEntry {
                    mode,
                    id,
                    stat: Default::default(),
                },
            );
        }
    }
    index.save(repo)
}

pub(crate) fn abort(repo: &Repository) -> Result<()> {
    whole(repo, Index::load(repo)?, repo.head_commit()?, Mode::Abort)
}

fn whole(repo: &Repository, index: Index, target: Option<ObjectId>, mode: Mode) -> Result<()> {
    let old = repo.head_commit()?;
    let pending = merge::pending(repo)?.is_some();
    if mode == Mode::Soft {
        if pending {
            return Err(Error::MergeInProgress);
        }
        index.ensure_resolved()?;
    }
    if pending {
        merge::check_cleanup(repo)?;
    } else {
        repo.check_lock("HEAD")?;
    }

    // Reserve each destination before applying any planned worktree changes.
    let original = old.map(|id| repo.prepare_orig_head(id)).transpose()?;
    let tip = if let Some(id) = target {
        let name = match repo.head()? {
            Head::Branch(name) => name,
            Head::Detached(_) => "HEAD".to_owned(),
        };
        Some(LockedWrite::prepare(
            &repo.git_dir().join(name),
            format!("{id}\n").as_bytes(),
        )?)
    } else {
        None
    };

    if mode != Mode::Soft {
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
        if matches!(mode, Mode::Hard | Mode::Abort) {
            Restore::plan(repo, &index, &wanted, mode == Mode::Abort)?.apply(repo, &wanted)?;
        }
        write.commit()?;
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
    Ok(())
}

/// Only exact, checked file paths may be removed. Never recursively delete
/// directories or follow a symlink into a different working tree.
#[derive(Default)]
struct Restore {
    remove: BTreeSet<Vec<u8>>,
    write: Vec<Vec<u8>>,
}

impl Restore {
    fn plan(repo: &Repository, index: &Index, wanted: &Snapshot, aborting: bool) -> Result<Self> {
        let mut plan = Self::default();
        let paths: BTreeSet<_> = index
            .paths()
            .chain(wanted.keys().map(Vec::as_slice))
            .collect();
        let mut directories = Vec::new();
        for path in paths {
            let rel = Path::new(OsStr::from_bytes(path));
            let conflict = || Error::ResetConflict(rel.to_owned());
            if path
                .split(|&c| c == b'/')
                .any(|p| matches!(p, b"" | b"." | b".." | b".git"))
            {
                return Err(Error::InvalidIndex("unsafe reset path"));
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
            if aborting && !unresolved && staged == target {
                continue;
            }
            if matches!(staged, Some((EntryMode::Submodule, _))) {
                return Err(Error::Unsupported("reset with submodules"));
            }
            if let Some((mode, id)) = target {
                if mode == EntryMode::Submodule {
                    return Err(Error::Unsupported("reset with submodules"));
                }
                let obj = repo.read_object(&id)?;
                if obj.kind != ObjectKind::Blob {
                    return Err(Error::NotABlob(id));
                }
                if mode == EntryMode::Symlink
                    && (obj.content.is_empty() || obj.content.contains(&0))
                {
                    return Err(Error::Unsupported("invalid symlink target"));
                }
            }
            let abs = repo.work_tree().join(rel);
            let disk = if plan.parents_exist(repo.work_tree(), path)? {
                worktree::working_entry(&abs)?
            } else {
                None
            };
            if aborting && !unresolved && disk.is_some() && disk != staged {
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
                Some(_) if !index.tracks(path) => return Err(conflict()),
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

    // Paths sort before their descendants. A tracked file being replaced
    // by a directory will already be in the removal set.
    fn parents_exist(&self, root: &Path, path: &[u8]) -> Result<bool> {
        for (i, &c) in path.iter().enumerate() {
            if c != b'/' {
                continue;
            }
            let prefix = &path[..i];
            if self.remove.contains(prefix) {
                return Ok(false);
            }
            let rel = Path::new(OsStr::from_bytes(prefix));
            let abs = root.join(rel);
            match abs.symlink_metadata() {
                Ok(meta) if meta.is_dir() => (),
                Ok(_) => return Err(Error::ResetConflict(rel.to_owned())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(Error::at(&abs)(e)),
            }
        }
        Ok(true)
    }

    fn check_directory(&self, root: &Path, dir: &Path) -> Result<()> {
        let mut children = fs::read_dir(dir).map_err(Error::at(dir))?.peekable();
        if children.peek().is_none() {
            return Err(Error::ResetConflict(dir.to_owned()));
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
                    return Err(Error::ResetConflict(rel.to_owned()));
                }
            }
        }
        Ok(())
    }

    fn apply(self, repo: &Repository, wanted: &Snapshot) -> Result<()> {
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
