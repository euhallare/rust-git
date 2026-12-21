# rust-git

[![CI](https://github.com/euhallare/rust-git/actions/workflows/ci.yml/badge.svg)](https://github.com/euhallare/rust-git/actions/workflows/ci.yml)

A small Git implementation in Rust that reads and writes **real Git repositories**. Objects, trees, commits, refs and the index file are byte-compatible with the `git` CLI, and the test suite proves it by running both tools on the same input and comparing results.

Built as a learning project: no Git libraries, only `sha1`, `flate2` and `hex` for primitives.

## Commands

| Command | What it does |
|---|---|
| `init [path]` | Create `.git/` (objects, refs, HEAD, config) |
| `hash-object [-w] <file>` | Hash a file as a blob, optionally storing it |
| `cat-file (-p\|-t\|-s) <id>` | Print an object's content, type or size |
| `add <path>...` | Stage files, directories or deletions (writes the v2 index) |
| `write-tree` | Write the index as nested tree objects |
| `ls-tree [-r] [--name-only] <id>` | List a tree |
| `status` | Short-format status: staged, unstaged and untracked (also `-s`, `--porcelain`) |
| `diff [--cached] [-U<n>] [path...]` | Unified diff (Myers) of index vs working tree, or HEAD vs index |
| `commit -m <msg>` | Commit the index and advance the branch |
| `log` | Walk history (date-ordered graph walk, handles merges) |
| `checkout [-b] <branch\|commit-id>` | Switch snapshots; refuses to overwrite local changes |

## How it is verified

Every feature is tested differentially against the real `git` binary:

- **Same ids:** blob, tree and commit ids from mini-git equal git's for the same input (including empty files, NUL bytes, Unicode names, symlinks, executables).
- **Real git accepts our data:** repositories we create pass `git fsck --strict`, and `git log`/`git status` work on them.
- **We accept git's data:** we read objects, trees and indexes written by git (including its index extensions).
- **Output parity:** `log`, `ls-tree`, `status` and `diff` output is byte-identical to git's (`diff` is compared with `git diff --no-indent-heuristic`, including thousands of randomized edits; `MINI_GIT_FUZZ_ROUNDS=5000 cargo test --release --test diff` runs it harder).
- **Failure paths:** corrupt objects, bad ids, empty messages, missing identity and unsafe checkouts are all covered.

```bash
cargo test    # needs a `git` binary on PATH
```

## Architecture

```
cli.rs ──► lib.rs (dispatch)
              │
   ┌──────────┼───────────────┬──────────────┐
   ▼          ▼               ▼              ▼
worktree.rs  index.rs      checkout.rs    history.rs
(files→index) (v2 format,   (diff two      (commit graph
              index→trees)   snapshots)     walk)
   └──────────┴───────┬───────┴──────────────┘
                      ▼
                   repo.rs  (objects, refs, HEAD, atomic writes)
                      │
        ┌─────────────┼─────────────┐
        ▼             ▼             ▼
    object.rs      tree.rs      commit.rs
 (ids, zlib,     (binary      (text format,
  SHA-1)          entries)     message cleanup)
```

`status.rs` (three-way comparison) and `ignore.rs` (`.gitignore` patterns) sit beside `worktree.rs`. `diff.rs` is a pure line-diff library (Myers with Git's pre- and post-processing) and `patch.rs` turns repository state into `git diff` output. `date.rs`, `config.rs` and `identity.rs` are small leaf modules (timestamps, config reading, author resolution).

## Interesting details

- Object id = SHA-1 of `"<kind> <size>\0" + content`, stored zlib-compressed at `objects/ab/cdef...`.
- Tree entries sort directories **as if their name ended in `/`**, but the index sorts by plain path bytes. Both orders are implemented and tested.
- Refs, `HEAD` and the index are written via lock file + rename, so readers never see partial data.
- `diff` ports the structure of Git's xdiff: trim common ends, discard unmatched lines, linear-space Myers (middle snake), then slide each change group to a canonical spot. On a 200,000-line file with 2,000 edits it takes about the same time as `git diff` and prints identical bytes.
- Checkout validates every affected path **before** touching the disk.
- Errors are typed (`thiserror`), library code has no `unwrap`/`expect`, and file names are handled as raw bytes, not `String`.

## Limitations

Loose objects only (no packfiles), `.gitignore` without POSIX classes or the global ignore file, `status` without rename detection or the long format, `diff` without Git's indent heuristic, rename detection or the speed heuristics for huge edit scripts, no `merge`/`branch`, no remotes, index v2 only, full 40-character ids only, UTC default timezone. Unix only.