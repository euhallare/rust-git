# Milestone 16 — Rename detection

[Roadmap](ROADMAP.md) · [Previous milestone](15-rebase.md)

**Branch** `feat/rename-detection`

**Status** Implemented and verified locally.

## Goal

Recognize when a deleted file reappears at a new path, even after edits.
Show the move in status and diff. When one branch moves a file and the
other edits it, carry the edits to the new path during a three-way merge.

Infer renames from each pair of snapshots. Keep the index and tree
formats unchanged.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git status --porcelain` | Show a staged move as `R  old -> new`. Report later edits in the second column. |
| `mini-git diff --cached` | Show the similarity percentage, rename headers and any content changes. |
| `mini-git diff` | Compare the index with tracked working files. Leave untracked destinations out of the patch. |
| `mini-git merge topic` | Follow a rename on either side and surface conflicting edits or destinations for resolution. |
| `mini-git merge --abort` | Restore the original tracked paths and index after a conflicted merge. |

## Walkthrough

Start on `main` with a committed `notes.txt` and a clean checkout.

```sh
mini-git branch topic
mv notes.txt guide.txt
mini-git status --porcelain
mini-git add notes.txt guide.txt
mini-git status --porcelain
mini-git diff --cached
mini-git commit -m "Move notes to guide"

mini-git checkout topic
echo "Review the examples" >> notes.txt
mini-git add notes.txt
mini-git commit -m "Add review reminder"
mini-git checkout main
mini-git merge topic
```

Before staging, expect a missing tracked file and an untracked file.
After staging, expect one rename at 100% similarity. The merged tree
should contain `guide.txt` with the reminder appended and no `notes.txt`.

## Implementation sequence

### 1. Establish reference behavior

- [x] Build temporary repositories for exact moves, moves with edits,
      unrelated replacements and copies. Capture Git’s short status and
      cached patches with rename detection enabled.
- [x] Compare merge results in both directions. Record the resulting tree
      for clean merges and `git ls-files -u` for conflicts.

### 2. Match deleted and added paths

- [x] Collect deleted and added entries from the snapshot comparison.
      Exclude sources that still exist and entries with incompatible types.
- [x] Pair identical blob IDs first. Resolve duplicate candidates
      deterministically and consume each source and destination once.
- [x] Score remaining regular files by shared content. Start with a 50%
      threshold, skip impossible size pairs and prefer higher scores.
      Bound the number of comparisons and retain exact matches at the limit.

### 3. Report renames in status and diff

- [x] Share the matcher across both commands. Preserve unmatched additions
      and deletions and look up unstaged edits at the destination.
- [x] Emit rename headers once. Include patch hunks for edits and preserve
      mode changes, path quoting, context options and path filtering.

### 4. Follow renames in three-way merges

- [x] Match the base against each side independently. Merge edits using the
      original base blob and write clean results at the agreed destination.
- [x] Handle rename/delete, divergent renames and competing additions.
      Preserve the paths and stages needed to inspect and resolve conflicts.
- [x] Check all affected paths before writing. Protect untracked files and
      ensure abort restores both sides of each move.

## Acceptance checks

- [x] Compare status and patches with Git for the walkthrough, staged moves
      followed by edits, paths with spaces and filters selecting either path.
- [x] Cover scores below, at and above the threshold, duplicate blobs,
      empty files, binary files, copies and the comparison limit.
- [x] Compare merged trees and conflict stages with Git. Resolve and commit
      each conflict type, then repeat with abort. Check that an obstructed
      destination leaves HEAD, the index and working files intact.
- [x] Run `git fsck --strict` in fixtures and check existing merge,
      cherry-pick, revert, stash and rebase behavior for regressions.
- [x] Document supported behavior and limits in the README.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 252 passed, 0 failed |

## Verified behavior and limits

The walkthrough produced a clean merge with the reminder in `guide.txt`
and passed `git fsck --strict`. The integration tests compare both merge
directions against Git, including conflict stages, markers and abort.
The matcher skips similarity scoring above one million remaining pairs.
Its deterministic tie breaking may differ from Git for ambiguous matches.

## Deferred scope

Copy detection, directory rename inference, following renames across
history and user-configurable similarity thresholds.
