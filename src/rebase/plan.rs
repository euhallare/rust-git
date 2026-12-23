//! An editor can change actions and order, but only the selected commits
//! may be replayed. Todo text is data and is never passed to a shell.
use super::*;
use std::{collections::HashSet, env, process::Command};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Pick,
    Squash,
    Drop,
}
impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Squash => "squash",
            Self::Drop => "drop",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "pick" | "p" => Ok(Self::Pick),
            "squash" | "s" => Ok(Self::Squash),
            "drop" | "d" => Ok(Self::Drop),
            _ => Err(Error::Rebase("expected pick, squash or drop")),
        }
    }
}

pub(super) fn range(
    repo: &Repository,
    mut tip: ObjectId,
    upstream: ObjectId,
) -> Result<Vec<ObjectId>> {
    let base = match history::merge_bases(repo, &tip, &upstream)?.as_slice() {
        [id] => *id,
        [] => return Err(Error::NoMergeBase),
        _ => return Err(Error::Rebase("multiple merge bases")),
    };
    let mut ids = Vec::new();
    while tip != base {
        let source = repo.read_commit(&tip)?;
        let [parent] = source.parents.as_slice() else {
            return Err(Error::Rebase(
                "merge commits in the replay range are unsupported",
            ));
        };
        ids.push(tip);
        tip = *parent;
    }
    ids.reverse();
    Ok(ids)
}

pub(super) fn edit(repo: &Repository, sequence: bool, initial: &str) -> Result<String> {
    let keys = if sequence {
        &["GIT_SEQUENCE_EDITOR", "GIT_EDITOR", "VISUAL", "EDITOR"][..]
    } else {
        &["GIT_EDITOR", "VISUAL", "EDITOR"][..]
    };
    let editor = keys
        .iter()
        .find_map(|key| env::var_os(key).filter(|s| !s.is_empty()))
        .ok_or(Error::Rebase(
            "set GIT_SEQUENCE_EDITOR for the todo list or GIT_EDITOR for messages",
        ))?;
    let path = repo.git_dir().join(if sequence {
        "mini-rebase-todo"
    } else {
        "mini-rebase-message"
    });
    if exists(&path)? {
        return Err(Error::Rebase("editor file already exists"));
    }
    write_locked(&path, initial.as_bytes())?;
    let result = (|| {
        let status = Command::new(editor)
            .arg(&path)
            .status()
            .map_err(|_| Error::Rebase("cannot start editor"))?;
        if !status.success() {
            return Err(Error::Rebase("editor cancelled"));
        }
        read_file(&path)
    })();
    if exists(&path)? {
        fs::remove_file(&path).map_err(Error::at(&path))?;
    }
    result
}

pub(super) fn interactive(repo: &Repository, ids: &[ObjectId]) -> Result<Vec<Step>> {
    let mut text = String::new();
    for id in ids {
        text.push_str(&format!("pick {id} {}\n", repo.read_commit(id)?.subject()));
    }
    text.push_str("\n# Reorder lines, squash into the previous pick, or drop explicitly.\n");
    let edited = edit(repo, true, &text)?;
    let mut seen = HashSet::new();
    let mut picked = false;
    let mut steps = Vec::new();
    for line in edited
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut fields = line.split_whitespace();
        let action = Action::parse(fields.next().unwrap_or(""))?;
        let prefix = fields.next().ok_or(Error::Rebase("missing commit ID"))?;
        if prefix.len() < 4 || prefix.len() > 40 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Rebase("invalid todo ID"));
        }
        let id = revision::resolve(repo, prefix)?;
        if !ids.contains(&id) || !seen.insert(id) {
            return Err(Error::Rebase("duplicate or out-of-range todo ID"));
        }
        if action == Action::Squash && !picked {
            return Err(Error::Rebase("squash needs a previous pick"));
        }
        picked |= action == Action::Pick;
        steps.push((action, id));
    }
    if seen.len() != ids.len() {
        return Err(Error::Rebase("incomplete plan, use drop to remove commits"));
    }
    Ok(steps)
}
