//! A two-parent stash stores the tracked working tree atop HEAD and a
//! separate commit for the saved index. Only refs/stash moves.
mod stack;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::checkout::{self, Snapshot, Update};
use crate::cli::{StashApply, StashCommand};
use crate::commit::Commit;
use crate::config::Config;
use crate::identity::{self, Role};
use crate::index::Index;
use crate::object::ObjectKind;
use crate::repo::{LockedWrite, Repository};
use crate::restore::{Operation, WorktreePlan};
use crate::{Error, Result, branch, merge, worktree};
use stack::Stack;

pub(crate) fn run(repo: &Repository, command: Option<StashCommand>) -> Result<()> {
    let stack = Stack::load(repo)?;
    match command.unwrap_or(StashCommand::Push { message: None }) {
        StashCommand::Push { message } => push(repo, &stack, message.as_deref()),
        StashCommand::List => {
            stack.list();
            Ok(())
        }
        StashCommand::Apply(args) => restore(repo, &stack, args, false),
        StashCommand::Pop(args) => restore(repo, &stack, args, true),
        StashCommand::Drop { entry } => {
            let (n, id) = stack.select(entry.as_deref())?;
            stack.prepare_drop(repo, n)?.commit(repo)?;
            println!("Dropped refs/stash@{{{n}}} ({id})");
            Ok(())
        }
    }
}

fn snapshot(index: &Index) -> Snapshot {
    index
        .iter()
        .map(|(path, e)| (path.to_vec(), (e.mode, e.id)))
        .collect()
}

fn as_index(files: &Snapshot) -> Index {
    let mut index = Index::default();
    index.replace_selected(files, &files.keys().cloned().collect());
    index
}

fn working_snapshot(repo: &Repository, staged: &Snapshot, original: &Snapshot) -> Result<Snapshot> {
    let mut files = Snapshot::new();
    let root = repo.work_tree();
    for (path, &(mode, id)) in staged {
        if path
            .split(|b| *b == b'/')
            .any(|p| matches!(p, b"" | b"." | b".." | b".git"))
        {
            return Err(Error::InvalidIndex("unsafe stash path"));
        }
        checkout::validate_blob(repo, mode, id)?;
        let rel = Path::new(OsStr::from_bytes(path));
        match worktree::inspect_parents(root, path, &BTreeSet::new())? {
            worktree::Parents::Missing => (),
            worktree::Parents::File(_) => return Err(Error::UnsafePath(rel.into())),
            worktree::Parents::Present => (),
        }
        if let Some((mode, bytes)) = worktree::working_file(&root.join(rel))? {
            let id = repo.write_object(ObjectKind::Blob, &bytes)?;
            files.insert(path.clone(), (mode, id));
        } else if !original.contains_key(path) {
            // Git keeps a staged addition even when it was later removed
            // from disk. A plain pop must still recover that new file.
            files.insert(path.clone(), (mode, id));
        }
    }
    Ok(files)
}

fn push(repo: &Repository, stack: &Stack, message: Option<&str>) -> Result<()> {
    let index = merge::ensure_idle(repo)?;
    let head = repo.head_commit()?.ok_or(Error::NoCommits)?;
    let base = repo.read_commit(&head)?;
    let original = checkout::snapshot_of_tree(repo, &base.tree)?;
    let staged = snapshot(&index);
    // Detect busy destinations before creating loose objects.
    for name in ["index", "refs/stash", "logs/refs/stash"] {
        repo.check_lock(name)?;
    }
    let working = working_snapshot(repo, &staged, &original)?;
    if working == original && staged == original {
        println!("No local changes to save");
        return Ok(());
    }

    let paths = index
        .paths()
        .chain(original.keys().map(Vec::as_slice))
        .collect();
    let cleanup = WorktreePlan::plan(repo, &index, &original, paths, Operation::HardReset)?;
    let index_write = LockedWrite::prepare(
        &repo.git_dir().join("index"),
        &as_index(&original).encode()?,
    )?;
    if Index::load(repo)? != index || repo.head_commit()? != Some(head) {
        return Err(Error::Unsupported(
            "HEAD or index changed during stash push",
        ));
    }
    let branch = branch::current(repo)?.unwrap_or_else(|| "(no branch)".into());
    let subject = base.subject();
    let context = format!("on {branch}: {} {subject}", head.short());
    let title = match message.filter(|s| !s.is_empty()) {
        Some(text) => format!("On {branch}: {text}"),
        None => format!("WIP {context}"),
    };
    let config = Config::load(repo.git_dir())?;
    let author = identity::for_recovery(Role::Author, &config)?;
    let committer = identity::for_recovery(Role::Committer, &config)?;
    let save = |tree, parents, message| {
        let commit = Commit {
            tree,
            parents,
            author: author.clone(),
            committer: committer.clone(),
            message,
        };
        repo.write_object(ObjectKind::Commit, &commit.encode())
    };
    let saved_index = save(
        index.write_tree(repo)?,
        vec![head],
        format!("index {context}\n"),
    )?;
    let saved = save(
        as_index(&working).write_tree(repo)?,
        vec![head, saved_index],
        title.clone(),
    )?;
    stack.push(repo, saved, &title)?;
    cleanup
        .apply(repo, &original)
        .and_then(|()| index_write.commit())
        .map_err(|err| Error::StashCleanup(Box::new(err)))?;
    println!("Saved working directory and index state {title}");
    Ok(())
}

fn restore(repo: &Repository, stack: &Stack, args: StashApply, pop: bool) -> Result<()> {
    let (n, id) = stack.select(args.entry.as_deref())?;
    let index = merge::ensure_idle(repo)?;
    repo.head_commit()?.ok_or(Error::NoCommits)?;
    repo.check_lock("index")?;
    let drop = pop.then(|| stack.prepare_drop(repo, n)).transpose()?;
    let saved = repo.read_commit(&id)?;
    let [head, index_id] = saved.parents.as_slice() else {
        return Err(Error::Unsupported(
            "expected a two-parent stash without untracked files",
        ));
    };
    let staged = repo.read_commit(index_id)?;
    if staged.parents != [*head] {
        return Err(Error::InvalidStash(id.to_hex()));
    }
    let base = checkout::snapshot_of_commit(repo, head)?;
    let working = checkout::snapshot_of_tree(repo, &saved.tree)?;
    let saved_index = checkout::snapshot_of_tree(repo, &staged.tree)?;
    let current = snapshot(&index);
    for tree in [&base, &working, &saved_index] {
        for &(mode, id) in tree.values() {
            checkout::validate_blob(repo, mode, id)?;
        }
    }

    let labels = ["Updated upstream", "Stashed changes"];
    let mut final_index = if args.index && saved_index != base && saved_index != current {
        // Reapplying the saved index must never unstage local work.
        if current != checkout::snapshot_of_head(repo)? {
            return Err(Error::StashIndexConflict);
        }
        let result = merge::plan_change(repo, &base, &current, &saved_index, None)?;
        if !result.conflicts.is_empty() {
            return Err(Error::StashIndexConflict);
        }
        result.files
    } else {
        current.clone()
    };
    let plan = merge::plan_change(repo, &base, &current, &working, Some(labels))?;
    if !args.index {
        // Newly introduced files must remain tracked, even on a plain apply.
        for (path, file) in &plan.files {
            if !current.contains_key(path) {
                final_index.insert(path.clone(), *file);
            }
        }
    }
    let mut update = Update::prepare(repo, &current, plan.files, index, Some(plan.conflicts))?;
    if update.index.conflicts().next().is_some() {
        let paths = update
            .index
            .conflicts()
            .map(|(p, _)| String::from_utf8_lossy(p).into_owned())
            .collect();
        update.apply(repo, &current)?;
        return Err(Error::StashConflicts(paths));
    }
    update.index = as_index(&final_index);
    update.apply(repo, &current)?;
    if let Some(change) = drop {
        change
            .commit(repo)
            .map_err(|e| Error::StashRemoval(Box::new(e)))?;
        println!("Dropped refs/stash@{{{n}}} ({id})");
    }
    Ok(())
}
