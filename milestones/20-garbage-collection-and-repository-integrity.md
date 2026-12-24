# Milestone 20 — Garbage collection and repository integrity

[Roadmap](ROADMAP.md) · [Previous milestone](19-network-transport-and-remote-synchronization.md)

**Branch** `feat/garbage-collection-and-repository-integrity`

**Status** Implemented and verified locally.

## Goal

Detect corruption across loose and packed objects, compact reachable history
and reclaim space without losing staged work or recoverable commits. Build
on the pack reader, pack writer and object graph traversal from Milestones
17–19.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git fsck` | Check stored objects and connectivity. Report unreachable objects separately. Exit unsuccessfully for corruption or missing dependencies. |
| `mini-git gc --dry-run` | Show what would be packed, retained and removed without changing the repository. |
| `mini-git gc` | Verify the repository, repack protected objects and remove verified duplicates and eligible unreachable loose objects. |

Use a two-week grace period for unreachable loose objects. Keep recent
objects and all their dependencies, even when a dependency is older.
Leave existing `repack -a` behavior intact.

## Walkthrough

Run in a disposable directory with Git author and committer details set.

```sh
git init -b main demo
cd demo
echo first > notes
git add notes
git commit -m "Start notes"
echo second >> notes
git commit -am "Extend notes"
saved=$(git rev-parse HEAD)
git reset --hard HEAD~1
echo staged > draft
git add draft
echo recent | git hash-object -w --stdin
mini-git fsck
mini-git gc --dry-run
mini-git gc
git cat-file -p "$saved"
git show :draft
git fsck --full --strict
mini-git fsck
```

The reset commit should still be readable through the reflog, the index
should contain `staged`, and the recent unreferenced blob should survive.
Git may report a dangling blob. Neither integrity check should report
corruption.

## Implementation sequence

### 1. Inventory and verify storage

- [x] Enumerate loose objects and pack/index pairs. Verify each stored
      copy independently so a healthy duplicate cannot mask corruption.
- [x] Check IDs, object headers, pack checksums, offsets, CRCs and delta
      bases. Validate commit, tag and tree structure and dependency types.
- [x] Identify the affected path or object and the referring object when
      possible. Distinguish missing, corrupt and unreachable objects.

### 2. Identify protected objects

- [x] Walk detached HEAD, loose and packed refs, tags, remote-tracking
      branches, stashes and both sides of retained reflog entries.
- [x] Include every index stage, recovery refs and in-progress operation
      state. Skip gitlink targets stored in other repositories.
- [x] Preserve recent unreachable objects and their dependency graphs.
      Abort collection if any protection source cannot be read safely.

### 3. Plan and publish a verified pack

- [x] Share one collection plan between dry runs and real runs. Report
      counts and candidate paths in a stable order.
- [x] Require exclusive maintenance access. Refuse unsupported shared
      object stores and linked worktrees before modifying storage.
- [x] Write and verify replacement pack and index files before publication.
      Reopen the repository and verify protected objects independently
      of the copies selected for removal.

### 4. Remove redundant and expired data safely

- [x] Recheck roots and candidate metadata before deletion. Abort on
      concurrent changes. Never follow symlinks outside the object store.
- [x] Remove redundant loose copies and fully superseded pack pairs.
      Honor keep markers and retain packs containing unique objects.
- [x] Prune only unprotected loose objects older than the cutoff.
      Preserve existing data on verification failure and clean up
      temporary files after interrupted writes.

## Acceptance checks

- [x] Run the walkthrough and compare connectivity and recovery with
      Git in disposable loose, packed and mixed repositories.
- [x] Cover empty repositories, detached HEAD, annotated tags, stashes,
      conflicted indexes and commits reachable only through reflogs.
- [x] Set fixture timestamps around the cutoff. Verify that an old orphan
      is removed while a recent orphan and its older dependencies survive.
- [x] Inject missing blobs, damaged loose copies, broken refs, malformed
      reflogs and corrupt packs or indexes. Require actionable diagnostics
      and no deletion on failure.
- [x] Compare repository snapshots before and after dry runs. Exercise
      lock contention, interrupted publication and repeated collection.
- [x] Confirm Git can read the resulting packs with `git verify-pack` and
      `git fsck --full --strict`. Document usage and limits in the README.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 294 passed, 0 failed |

## Verified behavior and limits

- The walkthrough packed seven objects and retained one recent orphan.
  Git read the reset commit and the staged draft after collection.
  `git fsck --full --strict` reported only the expected dangling blob.
- The integration tests compare repository contents and file timestamps
  across previews and failed collections. They check Git recovery after
  resolving conflicts, mixed and kept packs, and loose objects aged 13,
  15 and 16 days. Git verifies the resulting packs and connectivity.
- Unit tests simulate changes to recovery metadata and candidate files,
  and a blocked index publication. The collector releases its temporary
  pack lock and leaves the original object readable.
- Run collection offline. The lock serializes mini-git collectors and
  metadata is rechecked before deletion. Other tools can still write
  during collection. Publication and removal are separate filesystem
  operations, so interruption can leave redundant files.
- Integrity checks stop at the first error. Pack construction and graph
  validation use memory proportional to the repository data. Shared
  object stores, linked worktrees, shallow repositories and external
  Git rebase or sequencer state are unsupported.

## Deferred scope

Automatic maintenance, reflog expiration, immediate pruning, cruft packs,
partial reclamation of mixed packs, multi-pack indexes, repository repair
and concurrent collection alongside external writers.
