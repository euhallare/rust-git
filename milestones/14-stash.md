# Milestone 14 — Stash

[Roadmap](ROADMAP.md) · [Previous milestone](13-cherry-pick-and-revert.md)

**Branch** `feat/stash`

**Status** Implemented and verified locally.

## Goal

Set aside staged and unstaged changes to tracked files, switch tasks, and
restore the saved work later. Keep the user’s branch and HEAD in place.
Make the saved entries readable by Git and support ordinary two-parent
stashes created by Git.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git stash` | Same as `stash push`. |
| `mini-git stash push -m "draft"` | Save the index and tracked working files, then restore them to HEAD. |
| `mini-git stash list` | List entries newest first with selectors and descriptions. |
| `mini-git stash apply` | Restore the newest entry and keep it in the list. |
| `mini-git stash apply --index 'stash@{1}'` | Also try to restore the original staged changes. |
| `mini-git stash pop [--index] [<entry>]` | Apply the entry and drop it only after success. |
| `mini-git stash drop [<entry>]` | Remove one saved entry without changing working files or the index. |

Accept `stash@{N}` and decimal entry numbers for apply, pop and drop.
Default to entry zero. A clean push creates no entry. An empty list
prints nothing. Report unavailable entries before making changes.

## Walkthrough

In a disposable repository, start with a clean tracked file named `notes`.
Give it distinct versions in HEAD, the index and the working tree.

```sh
printf 'staged\n' >> notes
mini-git add notes
printf 'unstaged\n' >> notes
mini-git stash push -m "two edits"
mini-git status
mini-git stash list
mini-git stash pop --index
mini-git diff --cached
mini-git diff
mini-git stash list
```

After push, status should be clean. After pop, the cached diff should
show the first addition and the working diff should show the second.
The saved entry should be gone. Repeat with plain apply and check that
both edits return unstaged and the entry remains available.

## Implementation sequence

### 1. Establish reference behavior

- [x] Build paired disposable repositories with `tests/common/mod.rs`.
      Use fixed identities and timestamps. Compare command results, raw
      commits, reflogs, index stages, file bytes and porcelain status.
- [x] Check staged additions, staged and unstaged deletions, executable
      bits, symlinks, binary files and edits that undo a staged change.
- [x] Check detached and unborn HEAD, an empty stack, pending operations,
      unresolved paths and an existing dirty destination.

### 2. Save two snapshots

- [x] Add command parsing in `src/cli.rs`, dispatch in `src/lib.rs` and
      stash operations in `src/stash.rs`. Require an existing HEAD.
      Refuse an unresolved index or pending merge, cherry-pick or revert.
- [x] Let H be HEAD. Write an index commit I with parent H. Write a
      working-tree commit W with parents H and I in that order. Include
      staged additions and preserve tracked deletions. Leave untracked
      and ignored files alone.
- [x] Build the working snapshot in memory. Reuse index, tree, object and
      identity code. Compare both commit messages and parent order with Git.
- [x] Plan cleanup with the guarded worktree code in `src/restore.rs`.
      Validate objects, paths and locks before editing files. Publish the
      saved entry before discarding edits. If cleanup fails, keep the
      entry recoverable and explain what remains.
- [x] Keep HEAD, the current branch, their reflogs and `ORIG_HEAD` intact.
      Avoid whole reset, which records a tip update.

### 3. Store and list entries

- [x] Point `refs/stash` at W and record each push in `logs/refs/stash`.
      Use `LockedWrite` in `src/repo.rs` and extend `src/reflog.rs` to
      read this ref explicitly. Its current lookup assumes HEAD or a branch.
- [x] Resolve entries newest first in file order, including equal timestamps.
      Support `git`-readable selectors in `src/revision.rs`. Keep stash
      command lookup distinct from a local branch named `stash`.
- [x] Validate the selected commit and parent structure. Reject unsupported
      third-parent stashes before applying or popping them.

### 4. Apply saved work

- [x] Use H as the merge base, the current index snapshot as ours, and W
      as theirs. Reuse the explicit three-way planner from Milestone 13.
      Review its clean-index requirement before allowing staged local work.
- [x] Separate worktree updates from final index staging. Compare plain
      apply with Git, especially for files newly introduced by the stash.
      With `--index`, restore the staged change from H to I on the current
      index. Preserve unrelated edits and refuse unsafe overwrites.
- [x] On conflict, retain the stash, expose conflict stages and leave
      markers where appropriate. Support resolution through `add` or `rm`.
      Avoid creating merge or replay state. No continue command is needed.

### 5. Drop entries safely

- [x] Remove the selected reflog record and repair the old ID of the
      following record. Update `refs/stash` when dropping the newest entry.
      Remove the ref and log when dropping the last entry.
- [x] Make pop drop only the entry that was successfully applied. Recheck
      the selected record under lock. If the stack changed or removal
      fails, keep the saved work and report that application succeeded.
- [x] Never delete loose objects directly. Verify remaining selectors and
      parent links after dropping the oldest, middle and newest entries.

## Acceptance checks

- [x] Automate the walkthrough in `tests/stash.rs`. Check clean pushes,
      default messages, custom messages and multiple entries.
- [x] Apply Git-created entries with mini-git and mini-git entries with
      Git. Compare plain and `--index` behavior on original and moved HEAD.
- [x] Exercise conflicting pops, obstructing untracked files, unsafe
      symlink parents, invalid selectors, missing objects and locked
      destinations. Verify saved work survives each failure.
- [x] Confirm unrelated edits, ignored files, branch tips and operation
      state remain safe. Run `git fsck --strict` in the fixtures.
- [x] Document the commands and recovery steps in the README.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 234 passed, 0 failed |

## Verified behavior and limits

- The 14 integration tests in `tests/stash.rs` exercise both directions
  of interoperability with Git, including raw refs and logs, staged and
  unstaged edits, detached HEAD, and conflicts after HEAD moves.
- If restoring the saved index would require merging it with unrelated
  staged changes, mini-git refuses before editing files. Plain apply
  can preserve unrelated staged changes.
- Mini-git keeps `ORIG_HEAD` and branch reflogs intact during stash
  operations. Git can update them while resetting the index.
- Stash creation uses the local recovery identity when author or committer
  details are missing. A clean push creates no entry.
- Pop reserves the ref and log before applying changes. Files are replaced
  individually, so an interruption between writes can leave partial state.
  If push reports a cleanup failure, the entry has already been saved.
  If pop reports a removal failure, inspect the worktree and stack before
  retrying.

## Deferred scope

Untracked and ignored file capture, path filters, patch selection,
`--keep-index`, `--staged`, `stash show`, `clear`, `branch`, `create`,
`store`, automatic stashing and reflog expiration.
