# Milestone 10 — Reset and merge recovery

[Roadmap](ROADMAP.md) · [Previous milestone](09-three-way-merge.md)

**Branch** `feat/reset-and-merge-recovery`

**Status** Implemented and verified locally.

## Goal

Let users finish a resolved merge without retyping its message, abandon a
conflicted merge while protecting unrelated work, and choose which parts of
repository state to restore with `reset`.

## Command behavior

| Command | HEAD or current branch tip | Index | Working tree |
|---|---|---|---|
| `reset --soft <rev>` | Move to target | Keep | Keep |
| `reset [--mixed] [<rev>]` | Move to target | Replace with target tree | Keep |
| `reset --hard [<rev>]` | Move to target | Replace with target tree | Restore target files and remove obsolete tracked paths |
| `reset [<rev>] -- <path>...` | Keep | Restore only selected entries | Keep |
| `merge --abort` | Keep pre-merge tip | Restore pre-merge entries | Undo merge changes and protect unrelated edits |
| `merge --continue` | Advance to two-parent commit | Require all conflicts resolved | Keep |

Default to mixed mode and to `HEAD` when no revision is given. Support
`reset HEAD file.txt` as well as `reset -- file.txt`. Use `--` when a name
could refer to either a revision or a path. A branch name used as a target
identifies a commit. Reset keeps the current branch checked out and preserves
detached HEAD when applicable.

**Data loss warning.** Hard reset discards staged and unstaged changes to
tracked files, even when resetting to the current commit. Test destructive
cases exclusively in disposable repositories. Abort must never be implemented
as an unconditional hard reset.

## Implementation sequence

### 1. Establish the Git reference cases

- [x] Build paired temporary repositories with fixed author, committer, dates,
      and configuration. Reuse the approach in `tests/three_way_merge.rs`.
- [x] Capture HEAD identity and commit ID, current branch ref, `ORIG_HEAD`,
      `git ls-files --stage`, porcelain status, merge metadata, file bytes,
      executable modes, and symlink targets before and after each operation.
- [x] Cover attached, detached, and unborn HEAD. Record Git's behavior for
      missing targets, ambiguous paths, and pending merges before coding.

### 2. Parse and plan reset

- [x] Add a reset command with mutually exclusive modes. Reject invalid
      combinations such as `--hard` with a path before any writes.
- [x] Resolve revisions with `revision::resolve_commit`. Normalize paths
      relative to the caller and reject paths outside the repository or in
      `.git`. Preserve raw path bytes.
- [x] Separate whole-repository resets from path resets. Plan ref, index,
      worktree, and merge-state changes independently before applying them.
- [x] For whole resets, record the old tip in `ORIG_HEAD` when applicable.
      Path resets must leave both HEAD and `ORIG_HEAD` alone.

### 3. Implement reset modes

- [x] Soft reset moves only the tip and records the previous tip. Reject it
      during a pending merge or with an unresolved index.
- [x] Mixed reset rebuilds stage zero from the target tree. Preserve working
      files, including conflict markers. Check merge-state cleanup against Git.
- [x] Path reset updates matching files or directory descendants only. Remove
      selected entries absent from the target and clear their conflict stages.
      Preserve unrelated stages and pending merge metadata.
- [x] Hard reset compares the target with the actual index and working tree.
      A comparison between two commits alone misses local edits and deletions
      when the target equals HEAD.
- [x] Preflight missing objects, lock conflicts, unsafe parent symlinks, and
      file/directory transitions. Preserve unrelated untracked files. Test
      obstructing untracked paths separately because Git can overwrite them
      during hard reset. Document any deliberate safety differences.

### 4. Recover a pending merge

- [x] Add `merge --abort` and `merge --continue` as alternatives to a target.
      Reject combinations with each other, a target, `--no-ff`, or `-m`.
      Both require a valid `MERGE_HEAD`.
- [x] Record `ORIG_HEAD` when starting a merge where Git does so. Milestone 9
      leaves HEAD at the original tip during conflicts. Support pending merges
      created before `ORIG_HEAD` was recorded.
- [x] For abort, compare HEAD, all index stages, and working files. Undo clean
      merge additions, edits, and deletions as well as conflicted paths. Test
      partially staged resolutions and edits made after staging. Refuse unsafe
      overwrites before changing files or clearing merge state.
- [x] For continue, require a resolved index. Use the saved `MERGE_MSG` with
      the conflict comment section removed. For this first version, use the
      saved message without launching an editor. Compare with Git using
      `GIT_EDITOR=true`.
- [x] Share the existing `commit -m` completion logic. Preserve parent order
      (HEAD, then MERGE_HEAD), including when the tree equals HEAD.
- [x] Clear pending state only after successful completion or abort. A failed
      continuation must remain retryable. Keep normal checkout protections.

## Implementation files

| File | Responsibility |
|---|---|
| `src/reset.rs` (new) | Reset modes, target selection, path selection, and state transitions |
| `src/cli.rs`, `src/main.rs`, `src/lib.rs` | Parse and dispatch commands and share merge commit creation |
| `src/merge.rs` | Abort, continue, saved message handling, and merge-state lifecycle |
| `src/checkout.rs`, existing `src/worktree.rs` helpers | Share safe path checks and file updates with distinct overwrite rules |
| `src/revision.rs` | Resolve `ORIG_HEAD` and handle invalid non-ASCII revision suffixes without panicking |
| `src/index.rs` | Rebuild stage zero and replace selected conflict entries |
| `src/repo.rs`, `src/error.rs` | Atomic `ORIG_HEAD` handling and actionable errors |
| `tests/reset.rs` (new) | Compare reset modes, path resets, and refusal cases with Git |
| `tests/three_way_merge.rs`, `tests/branches.rs` | Exercise recovery, parent order, saved state, and existing merge behavior |
| `README.md`, [roadmap](ROADMAP.md), this checklist | Document verified behavior, safety differences, and results |

## Verified behavior and limits

- Whole resets update `ORIG_HEAD` on an existing tip. A default reset on
  an unborn branch uses an empty tree. An explicit missing revision fails.
- The CLI preserves a trailing `--` so `reset name --` selects a revision
  and `reset -- name` selects a path even when both names exist.
- A hard reset refuses obstructing untracked files and unsafe parent
  symlinks. Git can remove untracked obstructions. This is intentional.
- Abort uses the current HEAD, which has not advanced during a conflicted
  merge. It also works with Milestone 9 merges lacking `ORIG_HEAD`.
- Continue reads a regular `MERGE_MSG` file and removes comment lines.
  Invalid merge metadata is rejected without echoing its contents.
- Reset prepares lock files and checks affected paths before applying
  changes. Individual metadata writes are atomic. An unexpected I/O error
  during a multi-file restore can still leave partial worktree changes.

## Acceptance checks

- [x] Compare soft, mixed, and hard resets to both `HEAD` and `HEAD~1` with
      simultaneous staged, unstaged, deleted, and untracked files.
- [x] Test individual files, nested directories, multiple paths, a staged
      addition absent from HEAD, and paths that resemble revision names.
- [x] Abort text, binary, symlink, add/add, and modify/delete conflicts.
      Verify unrelated local edits and untracked files survive.
- [x] Continue after resolving through edits and deletions. Compare commit
      IDs, parent order, message, index, and working files with Git.
- [x] Check missing merge state, unresolved paths, bad revisions, invalid
      option combinations, and locked files. Compare preflight refusals
      against the original ref values, raw index, worktree, and metadata.
- [x] Run `git fsck --strict` on completed fixtures and all three CI checks.

| Check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 174 passed, 0 failed |

## Deferred scope

Public `reset --merge` and `reset --keep` modes, interactive patch selection,
editor integration, autostash, submodule recursion, and reflog recovery are
outside this proposal. Reflog support is scheduled for Milestone 12.
