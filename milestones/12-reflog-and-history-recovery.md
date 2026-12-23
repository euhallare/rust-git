# Milestone 12 — Reflog and history recovery

[Roadmap](ROADMAP.md) · [Previous milestone](11-restore-and-rm.md)

**Branch** `feat/reflog-and-history-recovery`

**Status** Implemented and verified locally.

## Goal

Record changes to HEAD and local branches so users can find a previous
tip after a reset or checkout and save it on a new branch. A reflog follows
local ref updates. Commit history follows parent links.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git reflog` | Show HEAD updates, newest first. |
| `mini-git reflog show main` | Show updates to the local branch main. |
| `mini-git reflog -n 3` | Show at most three entries. |
| `mini-git rev-parse 'HEAD@{0}'` | Print the new object ID of the latest HEAD entry. |
| `mini-git rev-parse 'main@{1}~1'` | Follow the first parent of the previous recorded main tip. |
| `mini-git branch rescue 'HEAD@{1}'` | Preserve the previous HEAD tip without switching branches. |
| `mini-git reset --soft 'HEAD@{1}'` | Resolve the selector before recording the reset. Keep the index and working files. |

Accept `reflog [show] [-n <count>] [<ref>]`. Default to HEAD. Accept short
local branch names and full `refs/heads/...` names. Display one line per
entry, for example `a1b2c3d HEAD@{0}: reset: moving to HEAD~1`.

## Recovery walkthrough

In a disposable repository with two commits A and B and HEAD at B, run

```sh
mini-git rev-parse HEAD
mini-git reset --soft HEAD~1
mini-git reflog
mini-git branch rescue 'HEAD@{1}'
mini-git rev-parse rescue
```

The first and last IDs should both be B. HEAD should still point to A,
with the changes from B staged. The rescue branch keeps B reachable even
after later HEAD updates change the selector numbers. Reflogs cannot
recover uncommitted working files discarded by a hard reset.

## Implementation sequence

### 1. Establish reference behavior

- [x] Use paired temporary repositories, fixed committer identities and
      timestamps, and isolated Git configuration. Follow `tests/reset.rs`.
- [x] Compare raw logs and `git reflog show --format='%H %gd %gs'`.
      Check same-tip resets, switching branches at the same commit,
      merge abort, and branch rename explicitly. Equal IDs alone do not
      tell us whether Git records an event.
- [x] Check how Git handles an unborn HEAD, an existing branch with no
      log, and selectors at and beyond the oldest available entry.

### 2. Read and write Git-compatible entries

- [x] Add `src/reflog.rs` for parsing, formatting, and looking up records
      in `.git/logs/HEAD` and `.git/logs/refs/heads/<name>`. Validate
      ref names before constructing paths. Support nested branch names.
- [x] Store entries oldest first, one per line, in Git's loose log format
      `<old-id> <new-id> <name> <email-in-angle-brackets> <seconds> <±HHMM>\t<message>\n`.
      Use 40 zeroes for a missing old tip. Keep messages on one line.
- [x] Reuse committer identity and date handling. Cover checkout and reset
      without configured user details so logging preserves existing workflows.
- [x] Preserve existing log bytes when adding records. Read Git-created
      logs without rewriting them. Report malformed records with the log
      path and line number so skipping a record cannot shift selectors.

### 3. Connect ref updates

| Operation | Logs to consider |
|---|---|
| Initial commit, regular commit, completed merge, fast-forward, whole reset | HEAD and the current branch when attached, HEAD alone when detached |
| Checkout of an existing branch or detached commit | HEAD only |
| Branch creation | New branch, plus HEAD if checkout switches to it |
| Branch rename | Move the branch log, preserve its history, record the rename and check attached HEAD behavior against Git |
| Branch deletion | Remove the branch log and retain HEAD history |
| Path reset, restore, rm, add, unresolved merge | No tip update |

- [x] Share update preparation in `src/repo.rs`. Capture the old ID before
      writing and pass the action message from the calling command.
      Keep `ORIG_HEAD` and pending merge files separate from reflogs.
- [x] Cover `update_head` in `src/lib.rs` and `src/merge.rs`, `set_head`
      in `src/checkout.rs`, and branch operations in `src/branch.rs`.
      Avoid duplicate records when one command calls several helpers.
- [x] Integrate with `reset::whole` in `src/reset.rs`. It prepares the tip
      directly through `LockedWrite`. Reserve required log and ref writes
      before changing working files. Test lock failures and cleanup.
- [x] Keep old repositories usable. Start logging on the next update
      without inventing earlier entries from commit ancestry.

### 4. Display logs and resolve selectors

- [x] Wire the command through `src/cli.rs` and `src/lib.rs`. Number
      entries from zero in reverse file order, even for equal timestamps.
      Apply the count limit after choosing the requested log.
- [x] Extend base resolution in `src/revision.rs` for `HEAD@{N}`,
      `main@{N}`, and `refs/heads/main@{N}`. Reuse existing peeling and
      `^` / `~` traversal after lookup. Update the grammar comment.
- [x] Reject empty, negative, overflowing, and unavailable indices with
      useful errors. Distinguish missing refs from missing history.
      Never silently substitute the current tip for an invalid selector.
- [x] Check reset's revision/path disambiguation. A failed selector must
      leave refs, logs, index, and working files unchanged.

## Verified behavior and limits

- An attached same-tip reset, including merge abort, records a HEAD entry
  and leaves the branch log unchanged. A detached same-tip reset records
  neither. Switching branches at the same tip still records the checkout.
- Renaming the checked-out branch records a deletion and recreation in
  HEAD. Display skips the deletion and preserves Git’s selector numbering.
- If the oldest record starts from a nonzero ID, the next older selector
  can recover that ID. A missing log displays no entries for an existing
  branch. An unborn HEAD or missing branch produces an error.
- Commands that do not require a configured identity use
  `mini-git <mini-git@localhost>` when the committer identity is missing.
  Commits still require an identity.
- Updates validate and rewrite each affected log under a lock. The cost
  grows with log size. Each file is replaced atomically, but a crash
  between replacements can leave multiple files out of sync.

## Acceptance checks

- [x] Automate the walkthrough in `tests/reflog.rs`. Compare IDs, staged
      content, working files, and both logs after each operation.
- [x] Verify HEAD and branch numbering diverge after checkout. Test
      detached commits, nested branches, rename, deletion and recreation.
- [x] Exercise fast-forward, clean merge, conflict followed by continue
      or abort, all whole-reset modes, and commands that leave tips alone.
- [x] Read Git-written logs with mini-git and mini-git-written logs with
      Git. Compare selectors, action messages, and ordering. Run
      `git fsck --strict` on the resulting repositories.
- [x] Test invalid selectors, corrupt logs, locked destinations and failed
      commands. Check for partial changes and leftover lock files.
- [x] Document recovery examples and compatibility limits in the README
      during implementation.

| Check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 204 passed, 0 failed |

## Deferred scope

Date selectors, implicit `@{N}`, previous-checkout syntax, remote and tag
logs, expiration, pruning, manual log editing, and garbage collection.
