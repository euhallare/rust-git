//! Branch management: list, create, delete and rename `refs/heads/*`.

use crate::checkout::{branch_ref, set_head};
use crate::error::{Error, Result};
use crate::history;
use crate::object::ObjectId;
use crate::repo::{Head, Repository};
use crate::revision;

const HEADS: &str = "refs/heads/";

/// All local branches as `(short name, tip)`, sorted by name.
pub fn list(repo: &Repository) -> Result<Vec<(String, ObjectId)>> {
    Ok(repo
        .list_refs("refs/heads")?
        .into_iter()
        .map(|(name, id)| (name[HEADS.len()..].to_owned(), id))
        .collect())
}

/// The short name of the branch `HEAD` is attached to (even if it has no
/// commits yet), or `None` when `HEAD` is detached.
pub fn current(repo: &Repository) -> Result<Option<String>> {
    Ok(match repo.head()? {
        Head::Branch(name) => Some(name.strip_prefix(HEADS).unwrap_or(&name).to_owned()),
        Head::Detached(_) => None,
    })
}

/// Creates branch `name` at `start` (any revision) or, by default, at `HEAD`.
pub fn create(repo: &Repository, name: &str, start: Option<&str>) -> Result<ObjectId> {
    let refname = branch_ref(name)?;
    if repo.resolve_ref(&refname)?.is_some() {
        return Err(Error::BranchExists(name.to_owned()));
    }
    let target = match start {
        Some(spec) => revision::resolve_commit(repo, spec)?,
        None => repo
            .head_commit()?
            .ok_or_else(|| Error::UnknownRevision("HEAD".to_owned()))?,
    };
    repo.update_ref(&refname, &target)?;
    Ok(target)
}

/// Deletes branch `name` and returns the commit it pointed at.
///
/// Without `force`, the branch must be fully merged into `HEAD`. The branch
/// that is checked out can never be deleted.
pub fn delete(repo: &Repository, name: &str, force: bool) -> Result<ObjectId> {
    let refname = branch_ref(name)?;
    let tip = repo
        .resolve_ref(&refname)?
        .ok_or_else(|| Error::NoSuchBranch(name.to_owned()))?;
    if repo.head()? == Head::Branch(refname.clone()) {
        return Err(Error::BranchCheckedOut(name.to_owned()));
    }
    if !force {
        let merged = match repo.head_commit()? {
            Some(head) => history::is_ancestor(repo, &tip, &head)?,
            None => false,
        };
        if !merged {
            return Err(Error::NotFullyMerged(name.to_owned()));
        }
    }
    repo.delete_ref(&refname)?;
    Ok(tip)
}

/// Renames `old` (default: the current branch) to `new`, moving `HEAD` along
/// if it was attached to the old name.
pub fn rename(repo: &Repository, old: Option<&str>, new: &str) -> Result<()> {
    let old_name = match old {
        Some(name) => name.to_owned(),
        None => current(repo)?.ok_or(Error::Usage(
            "branch -m needs a branch name on a detached HEAD",
        ))?,
    };
    let old_ref = branch_ref(&old_name)?;
    let new_ref = branch_ref(new)?;
    if old_ref == new_ref {
        return Ok(());
    }
    if repo.resolve_ref(&new_ref)?.is_some() {
        return Err(Error::BranchExists(new.to_owned()));
    }
    let head_on_old = repo.head()? == Head::Branch(old_ref.clone());
    match repo.resolve_ref(&old_ref)? {
        Some(tip) => repo.update_ref(&new_ref, &tip)?,
        // An unborn current branch has no ref yet; only `HEAD` can move.
        None if head_on_old => {}
        None => return Err(Error::NoSuchBranch(old_name)),
    }
    if head_on_old {
        set_head(repo, &Head::Branch(new_ref))?;
    }
    repo.delete_ref(&old_ref)?;
    Ok(())
}
