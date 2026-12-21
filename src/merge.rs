//! `merge`: bring another commit's history into the current branch.
//!
//! This milestone covers the cases that need no content merging: the target is
//! already part of `HEAD` (nothing to do), `HEAD` is part of the target (a
//! fast-forward, or with `--no-ff` a merge commit whose tree is simply the
//! target's). Truly diverged histories need a three-way merge, which comes next.

use crate::checkout::{self, branch_ref};
use crate::commit::{self, Commit};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::history;
use crate::identity::{self, Role};
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, Repository};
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
    let theirs = revision::resolve_commit(repo, spec)?;
    let head = repo.head()?;
    let ours = repo.head_commit()?;

    if let Some(ours) = ours {
        if history::is_ancestor(repo, &theirs, &ours)? {
            return Ok(Outcome::UpToDate);
        }
        if !history::is_ancestor(repo, &ours, &theirs)? {
            return Err(Error::Unsupported(
                "merging diverged histories (three-way merge is not implemented yet)",
            ));
        }
    }

    // From here on `ours` (if any) is an ancestor of `theirs`.
    let Some(ours) = ours.filter(|_| no_ff) else {
        checkout::switch(repo, &head, theirs)?;
        repo.update_head(&theirs)?;
        return Ok(Outcome::FastForward {
            from: ours,
            to: theirs,
        });
    };

    // --no-ff: validate and write the commit first, so a missing identity or
    // empty message fails before the working tree is touched.
    let text = match message {
        Some(text) => text.to_owned(),
        None => default_message(repo, spec, &head)?,
    };
    let text = commit::clean_message(&text).ok_or(Error::EmptyMessage)?;
    let config = Config::load(repo.git_dir())?;
    let merge_commit = Commit {
        tree: repo.read_commit(&theirs)?.tree,
        parents: vec![ours, theirs],
        author: identity::resolve(Role::Author, &config)?,
        committer: identity::resolve(Role::Committer, &config)?,
        message: text,
    };
    let id = repo.write_object(ObjectKind::Commit, &merge_commit.encode())?;
    checkout::switch(repo, &head, theirs)?;
    repo.update_head(&id)?;
    Ok(Outcome::MergeCommit(id))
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
