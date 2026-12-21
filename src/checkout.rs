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
use crate::index::{Index, IndexEntry, Stat};
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, Repository, validate_ref_name, write_locked};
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

/// Resolves what `checkout <name>` means: an existing branch, else a full
/// commit id (which detaches `HEAD`).
pub fn resolve_target(repo: &Repository, name: &str) -> Result<(Head, ObjectId)> {
    if let Ok(refname) = branch_ref(name)
        && let Some(id) = repo.resolve_ref(&refname)?
    {
        return Ok((Head::Branch(refname), id));
    }
    match name.parse::<ObjectId>() {
        Ok(id) => {
            repo.read_commit(&id)?; // must exist and really be a commit
            Ok((Head::Detached(id), id))
        }
        Err(_) => Err(Error::UnknownRevision(name.to_owned())),
    }
}

/// `checkout -b <name>`: create a branch at `HEAD` and switch to it.
/// The working tree and index are unchanged. On an unborn branch only `HEAD`
/// moves, as in Git.
pub fn create_branch_and_switch(repo: &Repository, name: &str) -> Result<()> {
    let refname = branch_ref(name)?;
    if repo.resolve_ref(&refname)?.is_some() {
        return Err(Error::BranchExists(name.to_owned()));
    }
    if let Some(id) = repo.head_commit()? {
        repo.update_ref(&refname, &id)?;
    }
    set_head(repo, &Head::Branch(refname))
}

/// Rewrites the working tree and index so they match `target`, then points
/// `HEAD` at `new_head`.
pub fn switch(repo: &Repository, new_head: &Head, target: ObjectId) -> Result<()> {
    let current = snapshot_of_head(repo)?;
    let wanted = snapshot_of_commit(repo, &target)?;
    let mut index = Index::load(repo)?;
    let work_tree = repo.work_tree();

    // Paths whose (mode, blob) differ between the two commits; sorted and unique.
    let mut changed: Vec<Vec<u8>> = current
        .keys()
        .chain(wanted.keys())
        .filter(|path| current.get(*path) != wanted.get(*path))
        .cloned()
        .collect();
    changed.sort();
    changed.dedup();

    // Validate first: nothing on disk changes if any path would lose work.
    check_for_conflicts(work_tree, &changed, &current, &wanted, &index)?;

    // Remove everything that changes (deletions and files about to be replaced)...
    for path in &changed {
        if current.contains_key(path) {
            remove_tracked(work_tree, &work_tree.join(OsStr::from_bytes(path)))?;
        }
        index.remove(path);
    }
    // ...then create everything the target has among them.
    for path in &changed {
        let Some(&(mode, id)) = wanted.get(path) else {
            continue;
        };
        let abs = work_tree.join(OsStr::from_bytes(path));
        let stat = write_entry(repo, &abs, mode, &id)?;
        index.insert(path.clone(), IndexEntry { stat, mode, id });
    }

    index.save(repo)?;
    set_head(repo, new_head)
}

/// Writes `HEAD`: `ref: <name>` for a branch, or a bare id when detached.
pub fn set_head(repo: &Repository, head: &Head) -> Result<()> {
    let text = match head {
        Head::Branch(name) => {
            validate_ref_name(name)?;
            format!("ref: {name}\n")
        }
        Head::Detached(id) => format!("{id}\n"),
    };
    write_locked(&repo.git_dir().join("HEAD"), text.as_bytes())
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

fn snapshot_of_commit(repo: &Repository, id: &ObjectId) -> Result<Snapshot> {
    let commit = repo.read_commit(id)?;
    let mut out = Snapshot::new();
    flatten(repo, &commit.tree, b"", &mut out)?;
    Ok(out)
}

/// Collects every non-directory entry below `tree` with its full path.
fn flatten(repo: &Repository, tree: &ObjectId, prefix: &[u8], out: &mut Snapshot) -> Result<()> {
    for entry in repo.read_tree(tree)? {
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
fn remove_tracked(work_tree: &Path, abs: &Path) -> Result<()> {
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
fn write_entry(repo: &Repository, abs: &Path, mode: EntryMode, id: &ObjectId) -> Result<Stat> {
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
