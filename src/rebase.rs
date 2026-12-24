//! Linear rebase. Replay on detached HEAD and publish the branch once.
mod plan;
mod state;
use crate::commit::{self, Commit};
use crate::config::Config;
use crate::identity::{self, Role};
use crate::index::Index;
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, LockedWrite, RefUpdate, Repository, write_locked};
use crate::{Error, Result, checkout, history, merge, object, reflog, replay, reset, revision};
use plan::Action;
use state::State;
use std::{fs, io, path::Path};

type Step = (Action, ObjectId);
const STATE: &str = "MINI_REBASE";
const MARKER: &str = "REBASE_HEAD";

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::at(path)(e)),
    }
}

fn read_file(path: &Path) -> Result<String> {
    if !path.symlink_metadata().map_err(Error::at(path))?.is_file() {
        return Err(Error::Rebase("unsafe state file"));
    }
    fs::read_to_string(path).map_err(Error::at(path))
}

fn foreign(repo: &Repository) -> Result<()> {
    for name in ["rebase-merge", "rebase-apply"] {
        if exists(&repo.git_dir().join(name))? {
            return Err(Error::Rebase("finish the existing rebase with Git"));
        }
    }
    Ok(())
}

pub(crate) fn recovery_roots(repo: &Repository) -> Result<Vec<ObjectId>> {
    foreign(repo)?;
    if !exists(&repo.git_dir().join(STATE))? {
        return Ok(Vec::new());
    }
    let state = State::load(repo)?;
    let mut ids = vec![state.original, state.onto, state.tip];
    ids.extend(state.writing);
    ids.extend(state.steps.into_iter().map(|(_, id)| id));
    Ok(ids)
}

pub(crate) fn ensure_idle(repo: &Repository) -> Result<()> {
    foreign(repo)?;
    if exists(&repo.git_dir().join(STATE))? {
        return Err(Error::Rebase(
            "operation in progress, use rebase --continue, --skip or --abort",
        ));
    }
    Ok(())
}

fn clear_marker(repo: &Repository) -> Result<()> {
    let path = repo.git_dir().join(MARKER);
    if exists(&path)? {
        fs::remove_file(&path).map_err(Error::at(&path))?;
    }
    Ok(())
}

pub(crate) fn run(
    repo: &Repository,
    upstream: Option<&str>,
    interactive: bool,
    skip: bool,
    abort: bool,
) -> Result<()> {
    foreign(repo)?;
    let _guard = LockedWrite::prepare(&repo.git_dir().join("MINI_REBASE_BUSY"), b"")?;
    for name in [STATE, MARKER, "HEAD", "index", "logs/HEAD"] {
        repo.check_lock(name)?;
    }
    let marker = repo.read_pseudoref(MARKER)?;
    let mut state = if let Some(spec) = upstream {
        ensure_idle(repo)?;
        if marker.is_some() {
            return Err(Error::Rebase("existing REBASE_HEAD"));
        }
        let Some(state) = start(repo, spec, interactive)? else {
            return Ok(());
        };
        state
    } else {
        if !exists(&repo.git_dir().join(STATE))? {
            return Err(Error::Rebase("no rebase in progress"));
        }
        let mut s = State::load(repo)?;
        s.check_branch(repo)?;
        if merge::pending(repo)?.is_some() || replay::pending(repo)?.is_some() {
            return Err(Error::Rebase("overlapping operation"));
        }
        let actual = match repo.head()? {
            Head::Detached(id) => id,
            Head::Branch(name)
                if abort
                    && s.cursor == 0
                    && name == s.branch
                    && !s.conflict
                    && s.writing.is_none() =>
            {
                // Initial checkout was interrupted before HEAD detached.
                reset::restore_snapshot(
                    repo,
                    Index::load(repo)?,
                    Some(s.original),
                    reset::Mode::Abort,
                )?;
                let path = repo.git_dir().join(STATE);
                return fs::remove_file(&path).map_err(Error::at(&path));
            }
            _ => return Err(Error::Rebase("expected detached HEAD")),
        };
        if let Some(id) = s.writing
            && actual == id
        {
            if skip {
                return Err(Error::Rebase("step already committed, use --continue"));
            }
            s.advance(repo, id)?;
        } else if actual != s.tip {
            return Err(Error::Rebase("HEAD moved during replay"));
        }
        if abort {
            return finish(repo, &s, true);
        }
        if skip {
            if s.cursor == s.steps.len() {
                return Err(Error::Rebase("no step to skip"));
            }
            reset::restore_snapshot(repo, Index::load(repo)?, Some(s.tip), reset::Mode::Abort)?;
            s.advance(repo, s.tip)?;
        } else if let Some(id) = s.writing {
            let index = Index::load(repo)?;
            let tree = index.write_tree(repo)?;
            let written = repo.read_commit(&id)?;
            if tree == written.tree {
                repo.prepare_tip(id, &format!("rebase (continue): {}", written.subject()))?
                    .commit()?;
                s.advance(repo, id)?;
            } else if tree == repo.read_commit(&s.tip)?.tree && !s.conflict {
                s.writing = None;
                s.save(repo)?;
            } else {
                return Err(Error::Rebase("interrupted step has an unexpected index"));
            }
        } else if s.conflict && marker != Some(s.steps[s.cursor].1) {
            return Err(Error::Rebase("missing or mismatched REBASE_HEAD"));
        }
        s
    };
    while let Some(&(action, id)) = state.steps.get(state.cursor) {
        state.check_branch(repo)?;
        if repo.head()? != Head::Detached(state.tip) {
            return Err(Error::Rebase("HEAD moved during replay"));
        }
        if action == Action::Drop {
            state.advance(repo, state.tip)?;
            continue;
        }
        step(repo, &mut state, action, id)?;
    }
    finish(repo, &state, false)
}

fn clean(repo: &Repository) -> Result<Index> {
    use std::{collections::BTreeSet, ffi::OsStr, os::unix::ffi::OsStrExt};
    let index = merge::ensure_idle(repo)?;
    let current = checkout::snapshot_of_head(repo)?;
    if !index
        .iter()
        .map(|(p, e)| (p, (e.mode, e.id)))
        .eq(current.iter().map(|(p, e)| (p.as_slice(), *e)))
    {
        return Err(Error::StagedChanges);
    }
    for (path, &file) in &current {
        let rel = Path::new(OsStr::from_bytes(path));
        if !matches!(
            crate::worktree::inspect_parents(repo.work_tree(), path, &BTreeSet::new())?,
            crate::worktree::Parents::Present
        ) || crate::worktree::working_entry(&repo.work_tree().join(rel))? != Some(file)
        {
            return Err(Error::Rebase("commit or stash tracked changes first"));
        }
    }
    Ok(index)
}

fn start(repo: &Repository, spec: &str, interactive: bool) -> Result<Option<State>> {
    let Head::Branch(branch) = repo.head()? else {
        return Err(Error::Rebase("check out a local branch first"));
    };
    checkout::branch_ref(
        branch
            .strip_prefix("refs/heads/")
            .ok_or(Error::Rebase("expected a local branch"))?,
    )?;
    let original = repo.head_commit()?.ok_or(Error::NoCommits)?;
    let onto = revision::resolve_commit(repo, spec)?;
    clean(repo)?;
    if !interactive && history::is_ancestor(repo, &onto, &original)? {
        println!("Current branch is up to date.");
        return Ok(None);
    }
    let ids = plan::range(repo, original, onto)?;
    // Missing historical blobs can otherwise strand a user on detached HEAD.
    let mut checked = std::collections::BTreeSet::new();
    for tip in ids.iter().copied().chain([original, onto]) {
        for (_, (mode, id)) in checkout::snapshot_of_commit(repo, &tip)? {
            if checked.insert((id, mode as u32)) {
                checkout::validate_blob(repo, mode, id)?;
            }
        }
    }
    let steps = if interactive && !ids.is_empty() {
        plan::interactive(repo, &ids)?
    } else {
        ids.into_iter().map(|id| (Action::Pick, id)).collect()
    };
    let state = State {
        branch,
        original,
        onto,
        tip: onto,
        steps,
        cursor: 0,
        conflict: false,
        writing: None,
    };
    state.check_branch(repo)?;
    if repo.head()? != Head::Branch(state.branch.clone()) {
        return Err(Error::Rebase("checkout changed during planning"));
    }
    repo.check_lock(&state.branch)?;
    repo.check_lock(&format!("logs/{}", state.branch))?;
    let index = clean(repo)?;
    let current = checkout::snapshot_of_commit(repo, &original)?;
    let target = checkout::snapshot_of_commit(repo, &onto)?;
    let update =
        checkout::Update::prepare(repo, &current, target, index, Some(Default::default()))?;
    let orig = repo.prepare_orig_head(original)?;
    let head = checkout::prepare_head(repo, &Head::Detached(onto))?;
    let log = reflog::append(
        repo,
        "HEAD",
        &reflog::action(
            repo,
            Some(original),
            onto,
            &format!("rebase (start): checkout {spec}"),
        )?,
    )?;
    state.save(repo)?;
    update.apply(repo, &current)?;
    orig.commit()?;
    head.commit()?;
    log.commit()?;
    Ok(Some(state))
}

fn step(repo: &Repository, s: &mut State, action: Action, id: ObjectId) -> Result<()> {
    let source = repo.read_commit(&id)?;
    let previous = repo.read_commit(&s.tip)?;
    let index = Index::load(repo)?;
    index.ensure_resolved()?;
    let before_edit = index.clone();
    let (base, target) = replay::change_snapshots(repo, &source)?;
    let current = checkout::snapshot_of_tree(repo, &previous.tree)?;
    let continuing = s.conflict;
    let mut update = None;
    let tree = if continuing {
        for (_, entry) in index.iter() {
            checkout::validate_blob(repo, entry.mode, entry.id)?;
        }
        index.write_tree(repo)?
    } else {
        let label = format!(
            "{} ({})",
            id.short(),
            source.message.lines().next().unwrap_or("")
        );
        let change = replay::prepare_change(repo, index, &base, &current, &target, &label)?;
        if change.index.conflicts().next().is_some() {
            let marker =
                LockedWrite::prepare(&repo.git_dir().join(MARKER), format!("{id}\n").as_bytes())?;
            change.apply(repo, &current)?;
            marker.commit()?;
            s.conflict = true;
            s.save(repo)?;
            return Err(Error::RebaseConflict(id, s.steps.len() - s.cursor - 1));
        }
        let tree = change.index.write_tree(repo)?;
        update = Some(change);
        tree
    };
    if tree == previous.tree && base != target && action != Action::Squash {
        return s.advance(repo, s.tip);
    }
    let (parents, author, message, operation) = if action == Action::Squash {
        if s.tip == s.onto {
            return Err(Error::Rebase("no previous replayed commit to squash into"));
        }
        let text = format!("{}\n\n{}", previous.message.trim_end(), source.message);
        let edited = plan::edit(repo, false, &text)?;
        let text = edited
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        (
            previous.parents,
            previous.author,
            commit::clean_message(&text).ok_or(Error::EmptyMessage)?,
            "squash",
        )
    } else {
        (
            vec![s.tip],
            source.author,
            source.message,
            if continuing { "continue" } else { "pick" },
        )
    };
    let committer = identity::resolve(Role::Committer, &Config::load(repo.git_dir())?)?;
    let new = Commit {
        tree,
        parents,
        author,
        committer,
        message,
    };
    let next = if action == Action::Pick && source.parents == [s.tip] && !continuing {
        id
    } else {
        repo.write_object(ObjectKind::Commit, &new.encode())?
    };
    s.check_branch(repo)?;
    if repo.head()? != Head::Detached(s.tip) || Index::load(repo)? != before_edit {
        return Err(Error::Rebase("HEAD or index changed during the step"));
    }
    let tip = repo.prepare_tip(next, &format!("rebase ({operation}): {}", new.subject()))?;
    s.writing = Some(next);
    s.save(repo)?;
    if let Some(change) = update {
        change.apply(repo, &current)?;
    }
    tip.commit()?;
    s.advance(repo, next)
}

fn finish(repo: &Repository, s: &State, abort: bool) -> Result<()> {
    let target = if abort { s.original } else { s.tip };
    let branch = &s.branch;
    let branch_write = LockedWrite::prepare(
        &repo.git_dir().join(branch),
        format!("{target}\n").as_bytes(),
    )?;
    let head = checkout::prepare_head(repo, &Head::Branch(branch.clone()))?;
    s.check_branch(repo)?;
    if repo.head()? != Head::Detached(s.tip) {
        return Err(Error::Rebase("HEAD moved during replay"));
    }
    let mut writes = Vec::new();
    if target != s.original {
        let msg = format!("rebase (finish): {branch} onto {}", s.onto);
        writes.push(branch_write);
        writes.push(reflog::append(
            repo,
            branch,
            &reflog::action(repo, Some(s.original), target, &msg)?,
        )?);
    }
    let op = if abort { "abort" } else { "finish" };
    let msg = format!("rebase ({op}): returning to {branch}");
    writes.push(head);
    writes.push(reflog::append(
        repo,
        "HEAD",
        &reflog::action(repo, Some(s.tip), target, &msg)?,
    )?);
    if abort {
        reset::restore_snapshot(repo, Index::load(repo)?, Some(target), reset::Mode::Abort)?;
    }
    RefUpdate(writes).commit()?;
    clear_marker(repo)?;
    let path = repo.git_dir().join(STATE);
    fs::remove_file(&path).map_err(Error::at(&path))?;
    println!("Rebase {op} complete on {branch}.");
    Ok(())
}
