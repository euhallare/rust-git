//! Replay a single commit's change, in either direction, onto HEAD.
//! Only a stopped operation needs persistent state. HEAD stays at the
//! starting commit until a single-parent commit is ready.
use std::path::Path;

use crate::checkout::{self, Snapshot};
use crate::cli::ReplayArgs;
use crate::commit::{Commit, Signature};
use crate::config::Config;
use crate::identity::{self, Role};
use crate::index::Index;
use crate::merge;
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{Head, LockedWrite, Repository};
use crate::{Error, Result, reset, revision};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Pick,
    Revert,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Pick => "cherry-pick",
            Self::Revert => "revert",
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::Pick => "CHERRY_PICK_HEAD",
            Self::Revert => "REVERT_HEAD",
        }
    }

    fn files(self) -> [&'static str; 3] {
        // Git may also have recorded a tree of the conflict markers.
        ["AUTO_MERGE", "MERGE_MSG", self.marker()]
    }

    pub(crate) fn check_state(self, repo: &Repository) -> Result<()> {
        merge::check_state(repo, &self.files())
    }

    pub(crate) fn finish(self, repo: &Repository) -> Result<()> {
        merge::remove_state(repo, &self.files())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Replay {
    pub(crate) kind: Kind,
    source: ObjectId,
}

pub(crate) fn pending(repo: &Repository) -> Result<Option<Replay>> {
    // A multi-commit sequence belongs to Git. Never discard its current step.
    let sequence = repo.git_dir().join("sequencer");
    if sequence.try_exists().map_err(Error::at(&sequence))? {
        return Err(Error::Unsupported("multi-commit sequence in progress"));
    }
    let mut active = None;
    for kind in [Kind::Pick, Kind::Revert] {
        if let Some(source) = repo.read_pseudoref(kind.marker())? {
            if active.is_some() || merge::pending(repo)?.is_some() {
                return Err(Error::Unsupported("conflicting operation markers"));
            }
            active = Some(Replay { kind, source });
        }
    }
    Ok(active)
}

pub(crate) fn run(kind: Kind, args: ReplayArgs) -> Result<()> {
    let repo = Repository::discover(Path::new("."))?;
    if let Some(spec) = args.revision {
        let index = merge::ensure_idle(&repo)?;
        let source = revision::resolve_commit(&repo, &spec)?;
        return Replay { kind, source }.start(&repo, index);
    }
    let state = pending(&repo)?
        .filter(|s| s.kind == kind)
        .ok_or(Error::NoReplay(kind.name()))?;
    kind.check_state(&repo)?;
    let head = repo.head_commit()?.ok_or(Error::NoCommits)?;
    if args.abort {
        state.source_commit(&repo)?;
        return reset::abort(&repo, &head.to_string());
    }
    Index::load(&repo)?.ensure_resolved()?;
    crate::run_commit(&repo, &merge::read_message(&repo)?)
}

impl Replay {
    fn source_commit(self, repo: &Repository) -> Result<Commit> {
        let commit = repo.read_commit(&self.source)?;
        if commit.parents.len() > 1 {
            return Err(Error::Unsupported(
                "replaying merge commits requires mainline selection",
            ));
        }
        Ok(commit)
    }

    /// A manual commit and --continue both finish the pending operation.
    pub(crate) fn author(self, repo: &Repository, config: &Config) -> Result<Signature> {
        self.kind.check_state(repo)?;
        repo.head_commit()?.ok_or(Error::NoCommits)?;
        let source = self.source_commit(repo)?;
        match self.kind {
            Kind::Pick => Ok(source.author),
            Kind::Revert => identity::resolve(Role::Author, config),
        }
    }

    fn start(self, repo: &Repository, index: Index) -> Result<()> {
        let head = repo.head()?;
        let ours = repo.head_commit()?.ok_or(Error::NoCommits)?;
        self.kind.check_state(repo)?;
        if let Head::Branch(name) = &head {
            repo.check_lock(name)?;
            repo.check_lock(&format!("logs/{name}"))?;
        }
        repo.check_lock("logs/HEAD")?;

        let source = self.source_commit(repo)?;
        let old_tree = repo.read_commit(&ours)?.tree;
        let current = checkout::snapshot_of_tree(repo, &old_tree)?;
        let (parent, selected) = change_snapshots(repo, &source)?;
        let subject = source.message.lines().next().unwrap_or("");
        let label = format!("{} ({subject})", self.source.short());
        // Swapping the two ends of the change inverts it. No ancestry walk
        // or merge parent is involved, even when the selected tip is ahead.
        let (base, target, label, message) = match self.kind {
            Kind::Pick => (&parent, &selected, label, source.message),
            Kind::Revert => (
                &selected,
                &parent,
                format!("parent of {label}"),
                revert_message(subject, self.source),
            ),
        };
        let update = prepare_change(repo, index, base, &current, target, &label)?;
        if update.index.conflicts().next().is_some() {
            let (msg, paths) = merge::conflict_message(message, &update.index);
            self.begin(repo, &msg)?;
            if let Err(e) = update.apply(repo, &current) {
                self.kind.finish(repo)?;
                return Err(e);
            }
            return Err(Error::ReplayConflicts(self.kind.name(), paths));
        }

        let tree = update.index.write_tree(repo)?;
        if tree == old_tree {
            if self.kind == Kind::Pick {
                self.begin(repo, message.as_bytes())?;
                return Err(Error::EmptyPick);
            }
            return Err(Error::NothingToCommit);
        }
        if message.trim().is_empty() {
            return Err(Error::EmptyMessage);
        }
        let config = Config::load(repo.git_dir())?;
        let author = match self.kind {
            Kind::Pick => source.author,
            Kind::Revert => identity::resolve(Role::Author, &config)?,
        };
        let new = Commit {
            tree,
            parents: vec![ours],
            author,
            committer: identity::resolve(Role::Committer, &config)?,
            message,
        };
        let id = repo.write_object(ObjectKind::Commit, &new.encode())?;
        let subject = new.message.lines().next().unwrap_or("");
        let tip = repo.prepare_tip(id, &format!("{}: {subject}", self.kind.name()))?;
        update.apply(repo, &current)?;
        tip.commit()?;
        crate::print_commit(&head, id, &new);
        Ok(())
    }

    fn begin(self, repo: &Repository, message: &[u8]) -> Result<()> {
        let marker = LockedWrite::prepare(
            &repo.git_dir().join(self.kind.marker()),
            format!("{}\n", self.source).as_bytes(),
        )?;
        let msg = LockedWrite::prepare(&repo.git_dir().join("MERGE_MSG"), message)?;
        marker.commit()?;
        if let Err(err) = msg.commit() {
            self.kind.finish(repo)?;
            return Err(err);
        }
        Ok(())
    }
}

// Git gives a revert of a standard revert a shorter title.
fn revert_message(subject: &str, id: ObjectId) -> String {
    let title = match subject.strip_prefix("Revert ") {
        Some(rest) if rest.starts_with('"') && !rest.starts_with("\"Revert \"") => {
            format!("Reapply {rest}")
        }
        _ => format!("Revert \"{subject}\""),
    };
    format!("{title}\n\nThis reverts commit {id}.\n")
}

pub(crate) fn change_snapshots(repo: &Repository, source: &Commit) -> Result<(Snapshot, Snapshot)> {
    let parent = match source.parents.first() {
        Some(id) => checkout::snapshot_of_commit(repo, id)?,
        None => Snapshot::new(),
    };
    let selected = checkout::snapshot_of_tree(repo, &source.tree)?;
    Ok((parent, selected))
}
pub(crate) fn prepare_change(
    repo: &Repository,
    index: Index,
    base: &Snapshot,
    current: &Snapshot,
    target: &Snapshot,
    label: &str,
) -> Result<checkout::Update> {
    // The planner can decide deletions without reading a blob. Validate
    // both ends so even a modify/delete conflict has usable index stages.
    for (before, after) in [(base, target), (target, base)] {
        for (path, &(mode, id)) in before {
            if before.get(path) != after.get(path) {
                checkout::validate_blob(repo, mode, id)?;
            }
        }
    }
    merge::prepare_change(repo, index, base, current, target, label)
}
