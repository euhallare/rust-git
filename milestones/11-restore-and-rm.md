# Milestone 11 — Restore and remove files

[Roadmap](ROADMAP.md) · [Previous milestone](10-reset-and-merge-recovery.md)

**Branch** `feat/restore-and-rm`

**Status** Implemented and verified locally.

## Goal

Let users discard selected working edits, unstage changes, recover files
from a revision, and stage deletions. Neither command moves HEAD, changes
the current branch, updates `ORIG_HEAD`, or ends a pending merge.

## Command behavior

| Command | Source | Index | Working tree |
|---|---|---|---|
| `restore -- file` | Index | Keep | Replace with staged version |
| `restore --worktree -- file` | Index | Keep | Same as plain restore |
| `restore --staged -- file` | HEAD | Restore selected entry | Keep |
| `restore --staged --worktree -- file` | HEAD | Restore selected entry | Restore selected file |
| `restore --source=HEAD~1 -- file` | Earlier commit | Keep | Restore selected file |
| `rm -- file` | Tracked path | Remove entry | Remove file if present |
| `rm --cached -- file` | Tracked path | Remove entry | Keep |
| `rm -r -- dir` | Tracked descendants | Remove matching entries | Remove matching files, preserve untracked neighbors |

`--source` overrides the default source for either or both destinations.
Support `-s`, `-S`, and `-W` for source, staged, and worktree. Both commands
accept multiple literal paths and an optional `--` before filenames.

**Data loss warning.** Plain restore discards unstaged edits to selected
files. Restoring both destinations can discard staged edits too. When a
selected tracked path is absent from the source, restoring it can mean
deleting it. Test these operations only in disposable repositories.

## Implementation sequence

### 1. Establish reference behavior

- [x] Create paired temporary repositories with isolated Git configuration
      and synthetic identities. Follow the pattern in `tests/reset.rs`.
- [x] Give one file three distinct versions in HEAD, the index, and the
      working tree. Compare each restore destination and removal mode with Git.
- [x] Record exit status, diagnostics, index stages, porcelain status, file
      bytes, executable modes, symlink targets, refs, and merge metadata.
- [x] Check unborn and detached HEAD, staged additions and deletions, missing
      working files, and unresolved paths before finalizing edge-case rules.

### 2. Parse commands and select paths

- [x] Require at least one path. Parse restore destinations independently
      so `--staged --worktree` works in either order.
- [x] Parse `rm --cached`, `-r`, and `-f` / `--force`. Require `-r` for
      directory removal, including cached removal.
- [x] Normalize paths relative to the caller using `worktree::relative_path`.
      Preserve raw filename bytes, support `.` and nested directories, and
      reject paths outside the repository or inside `.git`.
- [x] Match exact paths and directory descendants on component boundaries.
      Deduplicate overlapping selections. Report unmatched arguments before
      changing any file, including when another argument is valid.

### 3. Restore selected paths

- [x] Default to the index for working-tree-only restores and HEAD whenever
      the index is a destination. Resolve explicit sources as commits, tags
      that peel to commits, or tree objects.
- [x] Select from both the source and tracked destination paths so deleted
      files can be recovered and entries absent from the source can be removed.
- [x] Reuse the path-reset logic for index updates where behavior agrees.
      Compare `restore --staged -- file` with `reset HEAD -- file`.
- [x] Restore blob bytes, executable bits, and symlinks without following
      links. A working-tree-only restore must preserve staged content.
- [x] Reject plain restore from an unmerged index entry. Test restoring
      from HEAD into the index to clear only the selected conflict stages.
      Preserve other conflicts and the pending merge message and target.

### 4. Remove tracked files

- [x] Select paths from the index. Never recursively delete a directory.
      Remove tracked files individually and prune only empty parents.
- [x] For ordinary removal, protect staged and unstaged changes. For
      `--cached`, allow removal when the staged version matches HEAD or
      the working file. Refuse when the index holds a distinct version
      unless the user explicitly supplies `--force`.
- [x] Compare missing files, newly staged files, and unmerged entries with
      Git separately. Cover choosing deletion as a conflict resolution and
      finishing the merge with `merge --continue`.
- [x] Keep working files intact with `--cached`, including recursive use.
      Force may bypass content checks only. It must never bypass path
      validation, recursive selection rules, or repository boundaries.

### 5. Validate before applying

- [x] Check all selected paths, required blobs, parent symlinks, directory
      transitions, and index locks before the first destructive write.
- [x] Match Git when restoring over an untracked file or a conflicting
      file entry in the index. Protect unrelated untracked and ignored files.
- [x] Reserve index updates with `LockedWrite`. Verify that preflight
      failures leave the raw index, worktree, refs, and merge state intact.
      Document the limits of recovery from mid-operation I/O failures.

## Implementation files

| File | Responsibility |
|---|---|
| `src/restore.rs` (new) | Select the source and destinations and plan restoration |
| `src/rm.rs` (new) | Check removal safety and apply tracked deletions |
| `src/cli.rs`, `src/lib.rs` | Parse flags, dispatch commands, and report results |
| `src/worktree.rs`, `src/checkout.rs` | Share path validation, tree loading, and safe file operations |
| `src/index.rs`, `src/reset.rs` | Share selected index updates without changing reset behavior |
| `src/error.rs` | Explain unmatched paths, unsafe removals, and invalid combinations |
| `tests/restore.rs`, `tests/rm.rs` (new) | Compare successful and refused operations with Git |
| `tests/common/mod.rs` (new), `tests/reset.rs` | Share isolated temporary repository, comparison, and refusal helpers across all three suites |
| `README.md`, [roadmap](ROADMAP.md), this checklist | Record verified behavior, safety differences, and test results |

## Verified behavior and limits

- Plain restore works on an unborn branch when the file is staged. The
  default staged restore needs an existing HEAD.
- An already missing working file can be removed from the index, including
  a staged addition. An unmerged entry can be resolved by deletion.
- Like Git, a working-tree restore can replace an untracked file at the
  selected path or a regular file blocking a directory. Restoring a child
  into the index replaces a conflicting ancestor entry. With `--staged`
  alone, the working file stays untouched.
- Mini-git still refuses to follow parent symlinks or delete untracked
  children to replace a directory. Hard reset and merge abort retain
  their own overwrite checks.
- Preflight refusals preserve working files and the raw index. Index updates
  use a lock and rename. A disk failure during application can still leave
  partial working-tree changes.
- The two new suites contain 22 tests. Their Git subprocesses run with a
  cleared environment, synthetic identities, and isolated configuration.

## Acceptance checks

- [x] Verify all command-table examples with Git, including restored
      content from an older revision and a raw tree ID.
- [x] Exercise multiple paths, subdirectory invocation, non-UTF-8 names,
      spaces, leading dashes, and directories with similar names.
- [x] Verify ordinary, cached, recursive, and forced removal with clean,
      staged, unstaged, missing, and conflicting files.
- [x] Check that a bad second path, missing object, locked index, or unsafe
      parent symlink prevents partial updates. Verify external files survive.
- [x] Confirm Git can read the resulting index, commit the staged changes,
      and pass `git fsck --strict`. Rerun reset, checkout, and merge tests.
- [x] Run all CI checks and record results below.

| Check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 196 passed, 0 failed |

## Deferred scope

Interactive patch selection, wildcard pathspecs, sparse checkout, submodule
recursion, `restore --ours`, `--theirs`, `--merge`, overlay modes, and
`rm --dry-run` are outside this first proposal.
