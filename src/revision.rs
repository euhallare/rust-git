//! Revision parsing: turning `HEAD~2`, `main^2`, `a1b2c3d` or `v1.0` into an id.
//!
//! Grammar (a small subset of `gitrevisions`):
//!
//! ```text
//! <rev>   = <base> <suffix>*
//! <base>  = 40 hex digits | HEAD | <ref name> | 4..39 hex digits (abbreviation)
//! <suffix> = ^ [N]   the N-th parent (default 1; ^0 is the commit itself)
//!          | ~ [N]   N generations back along first parents (default 1)
//! ```
//!
//! A base is looked up in Git's order: full id, then refs (`<name>`,
//! `refs/<name>`, tags, local branches and remote-tracking refs), then abbreviated
//! ids, so a branch named `abcd` beats an object starting with `abcd`.
//! HEAD and local branches accept a numeric `@{N}` before any suffix.
//! Not supported: date selectors, `^{type}`, `:path`, `:/text`.

use crate::error::{Error, Result};
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, Repository, validate_ref_name};

/// One `^N` or `~N` step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// `^N`: the N-th parent.
    Parent(usize),
    /// `~N`: N first-parent steps.
    Back(usize),
}

/// Resolves `spec` to an object id of any kind. Without `^`/`~` suffixes the
/// object is returned as is (so an annotated tag stays the tag); with them it
/// is first peeled to a commit.
pub fn resolve(repo: &Repository, spec: &str) -> Result<ObjectId> {
    resolve_with(repo, spec, false)
}

/// Resolves `spec` to a commit id, following annotated tags.
pub fn resolve_commit(repo: &Repository, spec: &str) -> Result<ObjectId> {
    resolve_with(repo, spec, true)
}

fn resolve_with(repo: &Repository, spec: &str, want_commit: bool) -> Result<ObjectId> {
    let unknown = || Error::UnknownRevision(spec.to_owned());
    let split = spec.find(['^', '~']).unwrap_or(spec.len());
    let (base, suffix) = spec.split_at(split);
    let steps = parse_steps(suffix).ok_or_else(unknown)?;

    let id = resolve_base(repo, base)?.ok_or_else(unknown)?;
    if steps.is_empty() && !want_commit {
        return Ok(id);
    }

    let mut commit = peel_to_commit(repo, id)?;
    for step in steps {
        commit = match step {
            Step::Parent(0) => commit,
            Step::Parent(n) => nth_parent(repo, spec, commit, n)?,
            Step::Back(n) => {
                for _ in 0..n {
                    commit = nth_parent(repo, spec, commit, 1)?;
                }
                commit
            }
        };
    }
    Ok(commit)
}

/// Parses `^2~3^`-style suffixes; `None` if anything is malformed.
fn parse_steps(mut text: &str) -> Option<Vec<Step>> {
    let mut steps = Vec::new();
    while let Some(marker) = text.chars().next() {
        text = &text[marker.len_utf8()..];
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let number = if digits == 0 {
            1
        } else {
            text[..digits].parse().ok()?
        };
        text = &text[digits..];
        steps.push(match marker {
            '^' => Step::Parent(number),
            '~' => Step::Back(number),
            _ => return None,
        });
    }
    Some(steps)
}

/// Finds the object a bare name refers to; `None` if nothing matches.
fn resolve_base(repo: &Repository, name: &str) -> Result<Option<ObjectId>> {
    if name.contains("@{") {
        return crate::reflog::resolve(repo, name).map(Some);
    }
    if name.is_empty() {
        return Ok(None);
    }
    if name.len() == 40
        && let Ok(id) = name.parse()
    {
        return Ok(Some(id));
    }
    if name == "HEAD" {
        return repo.head_commit();
    }
    if name == "FETCH_HEAD" {
        let file = repo.git_dir().join(name);
        return match std::fs::read_to_string(&file) {
            Ok(text) => text.split_whitespace().next().map(str::parse).transpose(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::at(&file)(e)),
        };
    }
    if matches!(
        name,
        "REBASE_HEAD" | "ORIG_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD"
    ) {
        return repo.read_pseudoref(name);
    }
    for candidate in [
        name.to_owned(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/remotes/{name}/HEAD"),
    ] {
        // Names that can't be refs (`..`, empty parts, ...) simply don't match.
        if validate_ref_name(&candidate).is_err() {
            continue;
        }
        if let Some(id) = repo.resolve_ref(&candidate)? {
            return Ok(Some(id));
        }
    }
    if name.len() >= 4 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut matches = repo.find_by_prefix(name)?;
        return match matches.len() {
            0 => Ok(None),
            1 => Ok(matches.pop()),
            _ => Err(Error::AmbiguousRevision(name.to_owned())),
        };
    }
    Ok(None)
}

/// `rev-parse --abbrev-ref`: the short name of the ref `spec` names. `HEAD`
/// gives the current branch, or `HEAD` itself when detached.
pub fn abbreviated_ref(repo: &Repository, spec: &str) -> Result<String> {
    let unknown = || Error::UnknownRevision(spec.to_owned());
    if spec == "HEAD" {
        repo.head_commit()?.ok_or_else(unknown)?; // an unborn HEAD names nothing yet
        return Ok(match repo.head()? {
            Head::Branch(name) => name.strip_prefix("refs/heads/").unwrap_or(&name).to_owned(),
            Head::Detached(_) => "HEAD".to_owned(),
        });
    }
    for prefix in ["refs/heads/", "refs/tags/", "refs/remotes/"] {
        let full = format!("{prefix}{spec}");
        if validate_ref_name(&full).is_ok() && repo.resolve_ref(&full)?.is_some() {
            return Ok(spec.to_owned());
        }
    }
    Err(unknown())
}

/// Follows annotated tags until a commit is reached.
pub fn peel_to_commit(repo: &Repository, mut id: ObjectId) -> Result<ObjectId> {
    loop {
        let object = repo.read_object(&id)?;
        match object.kind {
            ObjectKind::Commit => return Ok(id),
            ObjectKind::Tag => id = tag_target(id, &object.content)?,
            _ => return Err(Error::NotACommit(id)),
        }
    }
}

/// The `object <id>` header of an annotated tag.
pub(crate) fn tag_target(id: ObjectId, content: &[u8]) -> Result<ObjectId> {
    let corrupt = || Error::CorruptObject {
        id,
        reason: "tag has no object line",
    };
    let text = std::str::from_utf8(content).map_err(|_| corrupt())?;
    let line = text.lines().next().ok_or_else(corrupt)?;
    line.strip_prefix("object ").ok_or_else(corrupt)?.parse()
}

fn nth_parent(repo: &Repository, spec: &str, commit: ObjectId, n: usize) -> Result<ObjectId> {
    repo.read_commit(&commit)?
        .parents
        .get(n - 1)
        .copied()
        .ok_or_else(|| Error::NoSuchParent {
            rev: spec.to_owned(),
            number: n,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_suffix_chains() {
        assert_eq!(parse_steps(""), Some(vec![]));
        assert_eq!(parse_steps("^"), Some(vec![Step::Parent(1)]));
        assert_eq!(parse_steps("~"), Some(vec![Step::Back(1)]));
        assert_eq!(
            parse_steps("~3^2^0"),
            Some(vec![Step::Back(3), Step::Parent(2), Step::Parent(0)])
        );
        assert_eq!(
            parse_steps("^^"),
            Some(vec![Step::Parent(1), Step::Parent(1)])
        );
    }

    #[test]
    fn rejects_malformed_suffixes() {
        assert_eq!(parse_steps("^x"), None);
        assert_eq!(parse_steps("~-1"), None);
        assert_eq!(parse_steps("^99999999999999999999999"), None);
    }
}
