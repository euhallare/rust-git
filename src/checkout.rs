//! `checkout`: switch branches or detach `HEAD`, rewriting the working tree.
//!
//! The algorithm works on two flat snapshots, `path -> (mode, blob id)`:
//! what `HEAD` has now and what the target commit has. Only paths that differ
//! are touched, so unrelated local edits and untracked files survive. Before
//! anything changes on disk, every differing path is checked for local work
//! that would be lost.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::Path;

use crate::error::{Error, Result};
use crate::index::{Index, IndexEntry, Stages, Stat};
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, LockedWrite, RefUpdate, Repository, validate_ref_name};
use crate::revision;
use crate::tree::EntryMode;
use crate::worktree;

/// Every file in a commit's tree, keyed by its full path.
pub(crate) type Snapshot = BTreeMap<Vec<u8>, (EntryMode, ObjectId)>;

/// Validates a short branch name and returns its full ref name.
pub fn branch_ref(name: &str) -> Result<String> {
    let invalid = name.is_empty()
        || name == "HEAD"
        || name.starts_with('-')
        || name.ends_with('/')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("@{")
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'));
    if invalid {
        return Err(Error::InvalidBranchName(name.to_owned()));
    }
    let full = format!("refs/heads/{name}");
    validate_ref_name(&full).map_err(|_| Error::InvalidBranchName(name.to_owned()))?;
    Ok(full)
}

/// Resolves what `checkout <name>` means: an existing branch, else any
/// revision (`HEAD~2`, a tag, an abbreviated id), which detaches `HEAD`.
pub fn resolve_target(repo: &Repository, name: &str) -> Result<(Head, ObjectId)> {
    if let Ok(refname) = branch_ref(name)
        && let Some(id) = repo.resolve_ref(&refname)?
    {
        return Ok((Head::Branch(refname), id));
    }
    let id = revision::resolve_commit(repo, name)?;
    Ok((Head::Detached(id), id))
}

/// `checkout -b <name>`: create a branch at `HEAD` and switch to it.
/// The working tree and index are unchanged. On an unborn branch only `HEAD`
/// moves, as in Git.
pub fn create_branch_and_switch(repo: &Repository, name: &str) -> Result<()> {
    crate::merge::ensure_idle(repo)?;
    let refname = branch_ref(name)?;
    if repo.resolve_ref(&refname)?.is_some() {
        return Err(Error::BranchExists(name.to_owned()));
    }
    let id = repo.head_commit()?;
    let switch = prepare_switch(repo, &Head::Branch(refname.clone()), id, name)?;
    if let Some(id) = id {
        repo.prepare_branch(&refname, id, "HEAD")?.commit()?;
    }
    switch.commit()
}

/// Rewrites the working tree and index so they match `target`, then points
/// `HEAD` at `new_head`.
pub fn switch(repo: &Repository, new_head: &Head, target: ObjectId) -> Result<()> {
    switch_to(repo, new_head, target, &head_label(new_head))
}

fn head_label(head: &Head) -> String {
    match head {
        Head::Branch(name) => name.strip_prefix("refs/heads/").unwrap_or(name).to_owned(),
        Head::Detached(id) => id.to_string(),
    }
}

pub(crate) fn switch_to(
    repo: &Repository,
    new_head: &Head,
    target: ObjectId,
    spec: &str,
) -> Result<()> {
    let switch = prepare_switch(repo, new_head, Some(target), spec)?;
    update_tree(repo, target)?;
    switch.commit()
}

fn prepare_switch(
    repo: &Repository,
    head: &Head,
    target: Option<ObjectId>,
    spec: &str,
) -> Result<RefUpdate> {
    let mut writes = vec![prepare_head(repo, head)?];
    let old = repo.head()?;
    if let Some(id) = target
        && !(matches!(head, Head::Detached(_)) && old == *head)
    {
        let from = head_label(&old);
        let record = crate::reflog::action(
            repo,
            repo.head_commit()?,
            id,
            &format!("checkout: moving from {from} to {spec}"),
        )?;
        writes.push(crate::reflog::append(repo, "HEAD", &record)?);
    }
    Ok(RefUpdate(writes))
}

pub(crate) fn update_tree(repo: &Repository, target: ObjectId) -> Result<()> {
    let index = crate::merge::ensure_idle(repo)?;
    let current = snapshot_of_head(repo)?;
    let wanted = snapshot_of_commit(repo, &target)?;
    let update = Update::prepare(repo, &current, wanted, index, None)?;
    update.apply(repo, &current)
}

/// A preflighted worktree update. A merge can write its tree from the planned
/// index and validate the commit before touching any working files.
pub(crate) struct Update {
    pub index: Index,
    changed: Vec<Vec<u8>>,
    wanted: Snapshot,
}

impl Update {
    pub fn prepare(
        repo: &Repository,
        current: &Snapshot,
        wanted: Snapshot,
        mut index: Index,
        conflicts: Option<BTreeMap<Vec<u8>, Stages>>,
    ) -> Result<Self> {
        let mut changed: Vec<Vec<u8>> = current
            .keys()
            .chain(wanted.keys())
            .filter(|path| current.get(*path) != wanted.get(*path))
            .cloned()
            .collect();
        if let Some(stages) = &conflicts {
            // A conflicted binary or symlink may keep our blob on disk.
            changed.extend(stages.keys().cloned());
        }
        changed.sort();
        changed.dedup();

        if conflicts.is_some() {
            for path in &changed {
                check_merge_path(repo.work_tree(), path)?;
                if let Some(&(mode, id)) = wanted.get(path) {
                    validate_blob(repo, mode, id)?;
                }
            }
        }
        check_for_conflicts(repo.work_tree(), &changed, current, &wanted, &index)?;
        // A conflict that keeps our version needs index stages only.
        changed.retain(|path| current.get(path) != wanted.get(path));
        for path in &changed {
            index.remove(path);
        }
        for path in &changed {
            if let Some(&(mode, id)) = wanted.get(path) {
                index.insert(
                    path.clone(),
                    IndexEntry {
                        mode,
                        id,
                        stat: Stat::default(),
                    },
                );
            }
        }
        if let Some(conflicts) = conflicts {
            for (path, stages) in conflicts {
                index.set_conflict(path, stages);
            }
        }
        Ok(Self {
            index,
            changed,
            wanted,
        })
    }

    pub fn apply(mut self, repo: &Repository, current: &Snapshot) -> Result<()> {
        let path = repo.git_dir().join("index");
        LockedWrite::prepare_with(&path, |file| {
            self.apply_files(repo, current)?;
            file.write_all(&self.index.encode()?)
                .map_err(Error::at(&path))
        })?
        .commit()
    }

    fn apply_files(&mut self, repo: &Repository, current: &Snapshot) -> Result<()> {
        let work_tree = repo.work_tree();
        for path in &self.changed {
            if current.contains_key(path) {
                remove_tracked(work_tree, &work_tree.join(OsStr::from_bytes(path)))?;
            }
        }
        for path in &self.changed {
            let Some(&(mode, id)) = self.wanted.get(path) else {
                continue;
            };
            let abs = work_tree.join(OsStr::from_bytes(path));
            let stat = write_entry(repo, &abs, mode, &id)?;
            // A stash may restore different versions to the index and disk.
            if self
                .index
                .get(path)
                .is_some_and(|entry| (entry.mode, entry.id) == (mode, id))
            {
                self.index.refresh_stat(path, stat);
            }
        }
        Ok(())
    }
}

pub(crate) fn validate_blob(repo: &Repository, mode: EntryMode, id: ObjectId) -> Result<()> {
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

/// Diverged merges reject file/directory swaps. Check every parent from the
/// root down without following a symlink or writing through it.
fn check_merge_path(root: &Path, path: &[u8]) -> Result<()> {
    let mut abs = root.to_owned();
    let mut parts = path.split(|&b| b == b'/').peekable();
    while let Some(part) = parts.next() {
        abs.push(OsStr::from_bytes(part));
        match fs::symlink_metadata(&abs) {
            Ok(meta) if parts.peek().is_some() && meta.is_dir() => continue,
            Ok(meta) if parts.peek().is_none() && (meta.is_file() || meta.is_symlink()) => break,
            Ok(_) => {
                return Err(Error::CheckoutConflict(vec![
                    String::from_utf8_lossy(path).into_owned(),
                ]));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(Error::at(&abs)(e)),
        }
    }
    Ok(())
}

/// Writes `HEAD`: `ref: <name>` for a branch, or a bare id when detached.
pub fn set_head(repo: &Repository, head: &Head) -> Result<()> {
    let target = match head {
        Head::Branch(name) => repo.resolve_ref(name)?,
        Head::Detached(id) => Some(*id),
    };
    prepare_switch(repo, head, target, &head_label(head))?.commit()
}

pub(crate) fn prepare_head(repo: &Repository, head: &Head) -> Result<LockedWrite> {
    let text = match head {
        Head::Branch(name) => {
            validate_ref_name(name)?;
            format!("ref: {name}\n")
        }
        Head::Detached(id) => format!("{id}\n"),
    };
    LockedWrite::prepare(&repo.git_dir().join("HEAD"), text.as_bytes())
}

/// A changed path is safe to overwrite only if the index still matches the
/// current commit there *and* the file on disk matches it too.
fn check_for_conflicts(
    work_tree: &Path,
    changed: &[Vec<u8>],
    current: &Snapshot,
    wanted: &Snapshot,
    index: &Index,
) -> Result<()> {
    let mut conflicts = Vec::new();
    for path in changed {
        let tracked = current.get(path);
        let staged = index.get(path).map(|entry| (entry.mode, entry.id));
        let on_disk = worktree::working_entry(&work_tree.join(OsStr::from_bytes(path)))?;

        let index_clean = staged.as_ref() == tracked;
        let disk_clean = match (&on_disk, tracked) {
            (None, None) => true,
            // Deleted locally: harmless only if the target deletes it too.
            (None, Some(_)) => !wanted.contains_key(path),
            (Some(found), Some(expected)) => found == expected,
            // A directory here is judged by the files inside it.
            (Some((EntryMode::Tree, _)), None) => true,
            // An untracked file is in the way.
            (Some(_), None) => false,
        };
        if !(index_clean && disk_clean) {
            conflicts.push(String::from_utf8_lossy(path).into_owned());
        }
    }
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(Error::CheckoutConflict(conflicts))
    }
}

pub(crate) fn snapshot_of_head(repo: &Repository) -> Result<Snapshot> {
    match repo.head_commit()? {
        Some(id) => snapshot_of_commit(repo, &id),
        None => Ok(Snapshot::new()),
    }
}

pub(crate) fn snapshot_of_commit(repo: &Repository, id: &ObjectId) -> Result<Snapshot> {
    snapshot_of_tree(repo, &repo.read_commit(id)?.tree)
}

pub(crate) fn snapshot_of_tree(repo: &Repository, tree: &ObjectId) -> Result<Snapshot> {
    let mut out = Snapshot::new();
    flatten(repo, tree, b"", &mut out)?;
    Ok(out)
}

/// Collects every non-directory entry below `tree` with its full path.
fn flatten(repo: &Repository, tree: &ObjectId, prefix: &[u8], out: &mut Snapshot) -> Result<()> {
    for entry in repo.read_tree(tree)? {
        if matches!(entry.name.as_slice(), b"" | b"." | b".." | b".git")
            || entry.name.contains(&b'/')
        {
            return Err(Error::InvalidTree("unsafe path component"));
        }
        let mut path = prefix.to_vec();
        path.extend_from_slice(&entry.name);
        if entry.mode == EntryMode::Tree {
            path.push(b'/');
            flatten(repo, &entry.id, &path, out)?;
        } else {
            out.insert(path, (entry.mode, entry.id));
        }
    }
    Ok(())
}

/// Deletes a tracked file, then removes parent directories that became empty
/// (Git does not leave empty directories behind). The work tree itself stays.
pub(crate) fn remove_tracked(work_tree: &Path, abs: &Path) -> Result<()> {
    match fs::remove_file(abs) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::at(abs)(e)),
    }
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if d == work_tree || fs::remove_dir(d).is_err() {
            break; // reached the root, or the directory still has content
        }
        dir = d.parent();
    }
    Ok(())
}

/// Creates one file or symlink from a blob and returns its fresh stat data.
pub(crate) fn write_entry(
    repo: &Repository,
    abs: &Path,
    mode: EntryMode,
    id: &ObjectId,
) -> Result<Stat> {
    let object = repo.read_object(id)?;
    if object.kind != ObjectKind::Blob {
        return Err(Error::NotABlob(*id));
    }
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(Error::at(parent))?;
    }

    match mode {
        EntryMode::Symlink => {
            symlink(OsStr::from_bytes(&object.content), abs).map_err(Error::at(abs))?;
        }
        EntryMode::File | EntryMode::Executable => {
            // Ask for 0666/0777 and let the umask trim it, like Git does.
            let permissions = if mode == EntryMode::Executable {
                0o777
            } else {
                0o666
            };
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(permissions)
                .open(abs)
                .map_err(Error::at(abs))?;
            file.write_all(&object.content).map_err(Error::at(abs))?;
        }
        EntryMode::Tree | EntryMode::Submodule => {
            return Err(Error::Unsupported("submodule entries"));
        }
    }

    let meta = fs::symlink_metadata(abs).map_err(Error::at(abs))?;
    Ok(Stat::from_metadata(&meta))
}
