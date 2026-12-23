# Milestone 9 – Three-way merge

**Branch** `feat/3waymerge`

**Status** Implemented and verified locally.

## Goal

Run `mini-git merge <target>` on two diverged tips with one best common
ancestor. A clean merge should produce the same tree and two-parent commit
as Git for the supported cases. A conflict should leave HEAD unchanged and
let the user inspect, resolve, stage, and commit the result.

## Files changed

| File | Action | Responsibility |
| --- | --- | --- |
| `src/merge.rs` | Modify | Select the base, coordinate the merge, report conflicts, and manage pending merge state. |
| `src/merge/three_way.rs` | Create | Compare base, ours, and theirs by path, including modes and missing entries. |
| `src/merge/content.rs` | Create | Combine line edits and mark conflicting text regions. |
| `src/diff.rs` | Modify | Share line classification and edit placement with the merge implementation. |
| `src/checkout.rs` | Modify | Guard checkout and share snapshot loading and safe worktree updates without switching HEAD. |
| `src/index.rs` | Modify | Read and write conflict stages in index v2 and block unresolved tree writes. |
| `src/worktree.rs` | Modify | Resolve staged files and deletions through `add`. |
| `src/status.rs` | Modify | Print unmerged status codes and avoid duplicate untracked entries. |
| `src/patch.rs` | Modify | Identify unmerged paths explicitly in diff output. |
| `src/lib.rs` | Modify | Complete pending merges with `commit -m`. |
| `src/error.rs` | Modify | Distinguish conflicts, unsafe operations, and unsupported histories. |
| `tests/branches.rs` | Modify | Replace the divergence rejection test with a successful merge regression test. |
| `tests/three_way_merge.rs` | Create | Compare clean merges, conflicts, resolutions, and failure paths with Git. |
| `README.md` | Modify | Document supported cases, conflict resolution, tests, and remaining limits. |

The implementation reuses `history::merge_bases`, binary detection, and the
existing commit, object, and ref writers. No dependencies or CLI flags were added.

The one addition to the file plan was `src/diff.rs`. In a stress test with
repeated lines, using Myers alone produced different output from Git for
32 of 500 files. The merge now uses histogram alignment with a Myers fallback.
It shares line classification and edit placement with the existing diff
command, which still uses Myers. Three batches of 500 repeated-line cases
then matched Git on conflict decisions and worktree bytes.

## Implementation checklist

### 1. Plan the merge

- [x] Preserve up-to-date, unborn branch, fast-forward, and `--no-ff` behavior.
- [x] For diverged tips, load the base, HEAD (ours), and target (theirs).
      Reject unrelated histories and multiple best bases before applying changes.
- [x] Keep identical entries once. When one side matches the base, take
      the other side, including deletions. Compare content and executable mode
      separately where possible.
- [x] Combine independent edits to one text file. Test identical, adjacent,
      overlapping, and end-of-file edits, including missing final newlines.
- [x] Detect add/add, modify/delete, binary, and symlink conflicts.
      Keep binary data and symlink targets free of text markers.

### 2. Apply safely

- [x] Validate affected paths, parent directories, and local changes before
      applying the plan. Protect untracked files and unrelated working edits.
      Refuse pre-existing staged changes on diverged merges.
- [x] Reject unsupported file/directory collisions, incompatible file types,
      and submodule changes before mutating the index, worktree, or refs.
- [x] On a clean merge, write the result and create a commit with parents
      ordered HEAD then target, even if the tree equals HEAD. Honor `-m`.
- [x] On conflict, return a failing exit status, keep HEAD in place, stage
      clean paths, and write conflict markers for conflicting text regions.

### 3. Resolve conflicts

- [x] Store available stage 1 (base), 2 (ours), and 3 (theirs) entries.
      Record `.git/MERGE_HEAD` and `.git/MERGE_MSG` for the pending merge.
- [x] Show conflict codes such as `UU`, `AA`, `UD`, and `DU` in short status.
      Ensure diff identifies unmerged paths without presenting them as deletions.
- [x] Prevent another merge or checkout from discarding pending work.
      Block `write-tree` and `commit` while unresolved entries remain.
- [x] Let `add` replace a path's conflict stages with stage 0 or record
      a deletion. Preserve other paths' unresolved stages.
- [x] After resolution, let `commit -m` create both parents and clear
      pending state only after a successful update. Test retry after failure.

## Verification

- [x] Run mini-git and Git on identical temporary repositories with fixed
      identities, dates, and messages. Compare commit IDs, parent order,
      tree IDs, `git ls-files --stage`, worktree bytes, modes, and symlinks.
- [x] Compare conflict markers, `git ls-files -u`, and porcelain status.
      Resolve by editing and by deleting. Verify that Git can read mini-git's
      conflicted index and that mini-git can resolve Git's conflict entries.
- [x] Check that refused merges preserve HEAD, index bytes, working files,
      and existing merge state. Run `git fsck --strict` on completed merges.
- [x] Run the repository's CI checks and record results below.

| Check | Result |
| --- | --- |
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 158 passed, 0 failed |

## Scope boundaries

This first version uses path-based comparisons. Rename detection, recursive
merging of multiple bases, octopus merges, combined diff formatting, and
dedicated `merge --abort` and `merge --continue` commands are deferred.
The completion path is `add` followed by `commit -m`.
