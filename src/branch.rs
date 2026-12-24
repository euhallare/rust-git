//! Branch management: list, create, delete and rename `refs/heads/*`.

use crate::checkout::{branch_ref, prepare_head};
use crate::error::{Error, Result};
use crate::history;
use crate::object::ObjectId;
use crate::reflog;
use crate::repo::{Head, Repository};
use crate::repo::{LockedWrite, RefUpdate};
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
    let current = current(repo)?;
    let source = start.or(current.as_deref()).unwrap_or("HEAD");
    repo.prepare_branch(&refname, target, source)?.commit()?;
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
    let removal = Removal::prepare(repo, &refname)?;
    removal.commit(repo)?;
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
    crate::refs::Packed::read(repo)?.check_name(&new_ref)?;
    let head_on_old = repo.head()? == Head::Branch(old_ref.clone());
    let mut writes = Vec::new();
    if head_on_old {
        writes.push(prepare_head(repo, &Head::Branch(new_ref.clone()))?);
    }
    let Some(tip) = repo.resolve_ref(&old_ref)? else {
        if !head_on_old {
            return Err(Error::NoSuchBranch(old_name));
        }
        return RefUpdate(writes).commit();
    };
    let removal = Removal::prepare(repo, &old_ref)?;
    writes.push(LockedWrite::prepare(
        &repo.git_dir().join(&new_ref),
        format!("{tip}\n").as_bytes(),
    )?);
    let msg = format!("Branch: renamed {old_ref} to {new_ref}");
    let record = reflog::action(repo, Some(tip), tip, &msg)?;
    writes.push(reflog::move_log(repo, &old_ref, &new_ref, &record)?);
    if head_on_old {
        let mut records = reflog::action(repo, Some(tip), reflog::zero(), &msg)?;
        records.push_str(&reflog::action(repo, None, tip, &msg)?);
        writes.push(reflog::append(repo, "HEAD", &records)?);
    }
    RefUpdate(writes).commit()?;
    removal.commit(repo)
}

/// Reserve both old paths until the replacement branch is ready.
struct Removal {
    tip: LockedWrite,
    packed: Option<LockedWrite>,
    loose: bool,
    log: Option<LockedWrite>,
}
impl Removal {
    fn prepare(repo: &Repository, name: &str) -> Result<Self> {
        let ref_path = repo.ref_path(name)?;
        let tip = LockedWrite::prepare(&ref_path, &[])?;
        let loose = ref_path.try_exists().map_err(Error::at(&ref_path))?;
        let packed = crate::refs::Packed::removal(repo, name)?;
        let path = reflog::path(repo, name)?;
        repo.check_lock(&format!("logs/{name}"))?;
        let log = if path.try_exists().map_err(Error::at(&path))? {
            Some(LockedWrite::prepare(&path, &[])?)
        } else {
            None
        };
        Ok(Self {
            tip,
            packed,
            loose,
            log,
        })
    }
    fn commit(self, repo: &Repository) -> Result<()> {
        if let Some(packed) = self.packed {
            packed.commit()?;
        }
        if self.loose {
            self.tip.remove(&repo.git_dir().join("refs/heads"))?;
        }
        if let Some(log) = self.log {
            log.remove(&repo.git_dir().join("logs/refs/heads"))?;
        }
        Ok(())
    }
}
