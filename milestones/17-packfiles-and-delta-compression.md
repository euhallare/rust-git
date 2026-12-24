# Milestone 17 — Packfiles and delta compression

[Roadmap](ROADMAP.md) · [Previous milestone](16-rename-detection.md)

**Branch** `feat/packfiles-and-delta-compression`

**Status** Implemented and verified locally.

## Goal

Read objects after Git packs a repository, including objects stored as
deltas against earlier versions. Write self-contained packs and matching
indexes that Git can verify and use. Preserve object IDs and keep existing
loose objects available.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git cat-file -p <id>` | Reconstruct and print a loose or packed object. |
| `mini-git rev-parse <prefix>` | Resolve unique prefixes across loose objects and all packs. Count duplicate IDs once. |
| `mini-git log --oneline` | Walk history even when commits and trees live in different packs. |
| `mini-git repack -a` | Write a pack and index for objects reachable from HEAD and loose refs. Keep existing packs and loose objects. |

The writer supports SHA-1 repositories, version 2 packs and
version 2 indexes. An empty repository needs no output files.

## Walkthrough

Use a temporary repository with two commits that edit the same file.

```sh
git init -b main
seq 1 1000 > numbers.txt
git add numbers.txt
git commit -m "Record numbers"
echo 1001 >> numbers.txt
git commit -am "Extend the list"

mini-git repack -a
git verify-pack -v .git/objects/pack/*.idx
git fsck --strict

git repack -ad
git prune-packed
mini-git log --oneline
mini-git cat-file -p "$(git rev-parse HEAD:numbers.txt)"
mini-git status --porcelain
```

Expect Git to accept the generated pack and index. After Git removes
redundant loose copies, both commits should appear in the log, the final
line should be `1001` and status should be clean.

## Implementation sequence

### 1. Establish reference fixtures

- [x] Generate packs with Git in temporary repositories. Include whole
      objects, offset deltas, reference deltas and multi-level chains.
- [x] Use `git verify-pack -v` to confirm the fixtures exercise the intended
      cases. Save object types, sizes and raw contents for comparison.

### 2. Find packed objects

- [x] Discover matching `.idx` and `.pack` files in `.git/objects/pack`.
      Validate signatures, versions, counts, checksums and table bounds.
- [x] Search the fan-out table and sorted IDs. Decode ordinary offsets
      and references into the large-offset table.
- [x] Share lookup across repository reads and revision resolution.
      Cover duplicate and ambiguous IDs across storage locations.

### 3. Reconstruct delta chains

- [x] Decode entry headers and inflate each zlib stream. Distinguish the
      size of a delta program from the size of its reconstructed object.
- [x] Resolve `OFS_DELTA` by backward distance and `REF_DELTA` by base ID.
      Apply copy and insert instructions from the base outward.
- [x] Check source and result sizes, instruction bounds, arithmetic and
      chain depth. Reject cycles and missing bases. Verify the final ID
      using the inherited object type and reconstructed bytes.

### 4. Write packs and indexes

- [x] Walk reachable objects once per ID. Start with whole entries, then
      compare similar objects of the same type within a bounded window.
- [x] Emit offset deltas when they reduce compressed size. Limit chain
      depth and keep each base in the same pack.
- [x] Record offsets and entry CRCs, write the pack trailer and build the
      sorted index with both checksums.
- [x] Validate generated output before publishing the pack and then its
      index. Clean up failed writes and handle repeated runs safely.

## Acceptance checks

- [x] Compare object bytes, types and sizes with Git in packed-only and
      mixed repositories. Exercise history, checkout, status and diff.
- [x] Verify generated packs with `git verify-pack -v` and `git index-pack
      --strict`. Confirm a fixture with similar blobs produces a delta.
- [x] Copy only the generated pack and index into a fresh repository,
      restore the fixture refs and run `git fsck --strict`. Compare all
      reachable object IDs and contents with the original repository.
- [x] Cover empty repositories, binary data, duplicate IDs, ambiguous
      prefixes, large offsets and objects spread across several packs.
- [x] Reject truncated streams, invalid offsets, corrupt checksums and
      malformed deltas. Verify failed writes preserve existing objects,
      refs, index and working files.
- [x] Document usage and supported formats in the README.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 261 passed, 0 failed |

## Verified behavior and limits

- Git accepted the generated pack with `verify-pack -v` and
  `index-pack --strict --verify`. A fresh repository using only the
  generated pair and restored refs passed `git fsck --strict`.
- Tests compare Git and mini-git after pruning loose copies, including
  binary content, annotated tags, both delta formats and mixed storage.
  Synthetic fixtures exercise mixed chains, malformed instructions and
  the 64-bit offset table without allocating a multi-gigabyte pack.
- The walkthrough finished with line 1001 and a clean working tree.
- The reader caches full packs in memory and limits chains to 128 deltas.
  The writer uses a 32-entry window and a depth limit of 16. It validates
  the output in memory before publishing the pack and then the index.
  An interruption between renames can leave a pack without an index.
- Reachability uses HEAD and loose refs. Packed refs remain unsupported.

## Deferred scope

Thin packs, multi-pack indexes, reachability bitmaps, SHA-256 repositories,
network transfer, pruning and garbage collection.
