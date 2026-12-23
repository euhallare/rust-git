# Milestone 13 — Cherry-pick and revert

[Roadmap](ROADMAP.md) · [Previous milestone](12-reflog-and-history-recovery.md)

**Branch** `feat/cherry-pick-and-revert`

**Status** Implemented and verified locally.

## Goal

Apply one existing commit’s changes to the current branch or undo them
with a new commit. Keep later, unrelated changes intact. If the changes
conflict, let the user inspect the result, resolve it and continue, or
abort and return to the starting state.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git cherry-pick <rev>` | Apply the change from the selected commit’s parent to that commit. |
| `mini-git revert <rev>` | Apply the inverse change and record which commit was reverted. |
| `mini-git cherry-pick --continue` | Commit the staged resolution using the original author and saved message. |
| `mini-git revert --continue` | Commit the staged resolution using the current author and saved revert message. |
| `mini-git cherry-pick --abort` | Cancel the pending cherry-pick and restore affected paths. |
| `mini-git revert --abort` | Cancel the pending revert and restore affected paths. |

Start with one root or single-parent commit and an existing HEAD.
Accept revisions supported by `revision::resolve_commit`, including
`topic~1` and `HEAD@{2}`. Resolve the revision once and save its full ID.
Reject merge commits until mainline selection is supported.

### Walkthrough

In a disposable repository, start on `main` with a clean working tree.
Suppose `topic` has two extra commits, A and B, that edit different files.

```sh
mini-git cherry-pick topic
mini-git log --oneline -n 2
mini-git revert HEAD
mini-git log --oneline -n 3
mini-git reflog -n 3
```

Only B’s change should appear after the pick. After the revert, the tree
should match the starting tree. Both new commits should remain in history,
each with the preceding HEAD as its only parent. The tip of `topic` stays put.

## Implementation sequence

### 1. Establish reference behavior

- [x] Use paired disposable repositories and isolated synthetic identities
      from `tests/common/mod.rs`. Give the source author and current
      committer different identities and dates.
- [x] Compare with `git cherry-pick <rev>` and `git revert --no-edit <rev>`.
      Disable interactive editing for Git’s continue commands.
- [x] Record commit bytes, index stages, file contents, operation files,
      HEAD, branch refs, `ORIG_HEAD` and reflogs before and after each step.
- [x] Check root commits, empty changes, dirty paths, detached HEAD and
      abort after partial resolution before settling edge-case rules.

### 2. Parse commands and validate the starting state

- [x] In `src/cli.rs` and `src/lib.rs`, require exactly one revision,
      `--continue` or `--abort`. Reject mixed modes and extra revisions.
- [x] Share operation handling in `src/replay.rs`. Distinguish
      a pending merge, cherry-pick and revert even after all paths are staged.
- [x] Reject overlapping operations, unmerged index entries, staged
      changes at start, unsupported targets and missing required objects
      before editing tracked files.
- [x] Preserve unrelated unstaged edits. Refuse to overwrite local edits,
      untracked obstructions or unsafe symlink parents.

### 3. Plan the change with three snapshots

Let C be the selected commit, P its parent and H the starting HEAD.
Use an empty snapshot for P when C is a root commit.

| Operation | Base (stage 1) | Ours (stage 2) | Theirs (stage 3) |
|---|---|---|---|
| Cherry-pick | P | H | C |
| Revert | C | H | P |

- [x] Expose a narrow helper around `merge::three_way::plan` for explicit
      snapshots. The selected change determines the base. Do not compute
      a merge base or fast-forward the branch.
- [x] Reuse `checkout::Update` for worktree and index safety. Compare
      conflict labels, stages, deletions, executable modes, binary files
      and symlinks with Git.
- [x] Prepare objects and reserve required writes before applying changes.
      Distinguish a legitimate conflict from an I/O or validation failure.

### 4. Commit clean results

- [x] Create a single-parent commit on H. Preserve C’s author, author date
      and message for cherry-pick. For revert, use the current author and
      generate Git’s default subject and body with C’s full ID.
- [x] Use the current committer for both. Compare encoded commits with Git
      under fixed timestamps. Handle empty results explicitly and avoid
      silently creating an empty commit.
- [x] Use `Repository::prepare_tip` for the ref and reflog writes. Verify
      action messages for clean and continued operations. A detached HEAD
      must leave local branch tips unchanged.

### 5. Resolve or abort conflicts

- [x] On conflict, keep HEAD at H. Write `CHERRY_PICK_HEAD` or
      `REVERT_HEAD` with C’s ID and save the proposed message in
      `MERGE_MSG`. Keep `MERGE_HEAD` exclusive to actual merges.
- [x] Allow `status`, `add` and `rm` during resolution. Reject the wrong
      operation’s continue or abort command without changing state.
- [x] Continue only when all stages are resolved. Use the staged tree,
      remove conflict comments from the message and preserve unstaged
      edits. Keep recovery state available if the commit fails.
- [x] Review `run_commit`, `merge::ensure_idle` and reset cleanup together.
      Test explicit `commit -m`, checkout, path reset and whole reset
      while pending. Avoid interpreting the source ID as a second parent.
- [x] Adapt the guarded restore path in `src/reset.rs` for abort. Protect
      unrelated edits and untracked files. Clear only the active operation’s
      metadata after successful recovery.

## Acceptance checks

- [x] Automate the walkthrough in `tests/replay.rs`. Verify parent lists,
      tree IDs, author and committer details, messages and reflogs.
- [x] Compare both operations against Git for root commits, independent
      edits to one file, additions, deletions and detached HEAD.
- [x] Exercise text, binary, add/add and modify/delete conflicts. For each
      operation, test resolution by staging, continuation and abort.
- [x] Check invalid revisions, missing objects, bad metadata, lock failures,
      empty changes, overlapping operations and unsafe paths. Compare state
      before and after refusals and check for leftover locks.
- [x] Run `git fsck --strict` in the fixtures. Rerun merge, reset, restore,
      removal and reflog tests. Document supported behavior in the README
      during implementation.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 220 passed, 0 failed |

## Verified behavior and limits

- The 16 tests in `tests/replay.rs` include cross-tool continuation of
  conflicts, manual commits, detached HEAD and Git-readable reflogs.
- An empty cherry-pick leaves recovery state. An empty revert fails without
  changing HEAD or starting a pending operation. Mini-git leaves no new
  message file in that case.
- A path reset leaves recovery state in place. Whole mixed and hard resets
  clear it. Soft reset requires a resolved index.
- A clean pick preserves the source message verbatim. Continuation removes
  comment lines from the saved message and uses normal commit cleanup.
- The index invalidates cached stat data for files as new as the previous
  index. This keeps same-size edits visible to Git across index rewrites.
- Files are locked and replaced individually. A crash or an unexpected
  I/O failure between writes can still leave a partial update.

## Deferred scope

Multiple commits and ranges, sequencer queues, `--skip`, `--quit`,
`--no-commit`, `--mainline`, interactive message editing, signing,
automatic rename detection and replay onto an unborn branch.
