# Milestone 15 — Rebase

[Roadmap](ROADMAP.md) · [Previous milestone](14-stash.md)

**Branch** `feat/rebase`

**Status** Implemented and verified locally.

## Goal

Move a local branch onto a new base by replaying its commits in order.
Allow the user to resolve conflicts, skip a commit, or return to the
original tip. Interactive mode lets the user reorder, combine and drop
commits before replay begins.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git rebase main` | Replay the current branch’s unique commits onto main. |
| `mini-git rebase -i main` | Edit the replay plan before changing HEAD or working files. |
| `mini-git rebase --continue` | Commit the staged resolution and resume the remaining steps. |
| `mini-git rebase --skip` | Discard the current step’s changes and proceed to the next commit. |
| `mini-git rebase --abort` | Restore the original branch, tip, index and tracked files. |

Start with a checked-out local branch, a clean index and working tree,
and one explicit upstream revision. Preserve untracked files and refuse
any operation that would overwrite them.

## Walkthrough

Suppose `topic` is checked out. Both branches have advanced since B.

```text
Before                  After rebase main

A---B---C  main         A---B---C  main
     \                           \
      D---E  topic                D'---E'  topic
```

```sh
mini-git branch before-rebase
mini-git rebase main
mini-git log --oneline -n 3
mini-git rev-parse topic~2 main
mini-git reflog show topic
```

For two independent, nonempty changes, the last two IDs printed by
`rev-parse` should match. D′ and E′ should preserve the original authors
and messages. The backup branch should still point to E.

**History warning.** Replaying a commit onto a different parent changes
its ID. Try the walkthrough in a disposable repository. Keep a backup
branch when experimenting with interactive edits.

## Implementation sequence

### 1. Select commits and validate the starting state

- [x] Add parsing in `src/cli.rs` and dispatch in `src/lib.rs`. Reject
      conflicting modes, extra revisions and recovery flags without state.
- [x] Resolve the upstream once through `revision::resolve_commit`. Use
      `history::is_ancestor` and `history::merge_bases` to distinguish an
      up-to-date branch, a fast-forward and diverged history.
- [x] Walk the topic’s single-parent chain back to the base and reverse it.
      Preserve parent order even when timestamps are identical or skewed.
      Reject unrelated histories, ambiguous bases and merges in the replay
      range before changing files.
- [x] For ordinary rebase, leave an already up-to-date branch alone.
      Interactive rebase must still offer commits above an ancestor.
- [x] Reject unborn or detached HEAD, pending operations, unresolved paths
      and staged or unstaged tracked edits. Check untracked obstructions
      before switching to the new base and before each replay step.

### 2. Persist a resumable plan

- [x] Add `src/rebase.rs` to coordinate replay. Record the original branch
      ref, original tip, upstream ID, ordered actions, completed steps,
      active source ID and expected HEAD. Store full IDs on disk.
- [x] Reserve state with `LockedWrite` and distinguish mini-git’s state
      from a Git-owned rebase. Reject malformed, symlinked or overlapping
      state without deleting it.
- [x] Save the original tip in `ORIG_HEAD`. Replay on detached HEAD so the
      original branch stays at its starting tip until successful completion.
      Keep the saved starting ID independent of later `ORIG_HEAD` changes.
- [x] Record progress at each step. A retry after interruption must detect
      whether a commit was already written and avoid replaying it twice.

### 3. Replay and recover

- [x] Extract shared change planning from `src/replay.rs`. For each source
      commit, use its parent as the base, the current replay tip as ours
      and the source as theirs. Reuse `merge::prepare_change` and
      `checkout::Update` for conflicts and guarded worktree updates.
- [x] Create a single-parent commit with the source author and author date,
      the current committer and the planned message. Compare initially
      empty commits and changes already present upstream with Git.
- [x] On conflict, expose index stages, markers and `REBASE_HEAD`. Report
      the stopped commit and remaining actions. Allow `status`, `diff`,
      `add` and `rm`. Block unrelated operations that could invalidate
      the saved state.
- [x] Continue only after resolution. Use the staged tree, preserve later
      unstaged edits and retain recovery state if the next step fails.
- [x] Skip restores the tip immediately before the stopped step. Abort
      restores the original checkout. Adapt the guarded restore logic in
      `src/reset.rs` and `src/restore.rs` to protect unrelated local work.
- [x] Before finishing, verify the original branch still points to its
      saved tip. Update it, reattach HEAD and record reflogs. Remove
      recovery files only after all required updates succeed.

### 4. Support interactive editing

- [x] Accept `-i` and `--interactive`. Present an oldest-first todo list
      with one action, commit ID and subject per line. Use a controlled
      editor in tests and support cancellation before replay.
- [x] Support `pick`, `squash` and `drop`. Moving a line changes replay
      order. Squash combines the change with the preceding retained commit,
      preserves its author and allows editing the combined message.
- [x] Validate the entire plan before detaching HEAD. Reject unknown
      actions, duplicate or out-of-range IDs, ambiguous abbreviations and
      squash without a previous retained commit. Require explicit drops.
- [x] Preserve the edited plan and pending squash message across conflicts.
      Check cancellation, an empty todo file and an explicit all-drop plan
      separately. Never execute commands from todo lines.

## Acceptance checks

- [x] Create `tests/rebase.rs` using paired disposable repositories from
      `tests/common/mod.rs`, fixed identities, synthetic dates and scripted
      editors. Compare commit trees, parent chains, author fields, messages,
      refs, reflogs, index stages and working files against Git.
- [x] Cover the walkthrough, no-op and fast-forward cases, multiple clean
      commits, repeated conflicts, continue, skip and abort after progress.
- [x] Exercise reorder, squash and drop individually and together. Include
      a conflict during squash and an editor failure.
- [x] Check dirty paths, untracked obstructions, unsafe symlinks, missing
      objects, locked destinations, corrupt state and externally moved refs.
      Verify rejected operations preserve user work and recovery options.
- [x] Run `git fsck --strict` in fixtures. Rerun merge, reset, reflog,
      cherry-pick, revert and stash coverage. Document usage and limits
      in the README during implementation.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 247 passed, 0 failed |

## Verified behavior and limits

- The 13 tests in `tests/rebase.rs` include Git comparisons and a simulated
  interruption after HEAD advances but before the replay cursor advances.
- Mini-git stores its own checksummed checkpoint in `.git/MINI_REBASE`.
  The cursor separates completed steps from pending ones. A squash message
  is reconstructed from the preceding commit and saved source on retry.
- Each file is updated individually. A crash can leave a stale lock or
  partial worktree update requiring manual recovery.
- Empty picks are detected from tree comparisons. There is no upstream
  patch-ID scan. Editor settings accept a single executable path.

## Deferred scope

`--onto`, `--root`, `--rebase-merges`, automatic stashing, autosquash,
`exec`, `edit`, `fixup`, signing, remote branch updates and resuming a
rebase started by another implementation.
