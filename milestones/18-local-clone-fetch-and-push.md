# Milestone 18 — Local clone, fetch, and push

[Roadmap](ROADMAP.md) · [Previous milestone](17-packfiles-and-delta-compression.md)

**Branch** `feat/local-clone-fetch-and-push`

**Status** Implemented and verified locally.

## Goal

Exchange commits between repositories on the same filesystem. Clone a
working copy, fetch remote branches without disturbing local work, and
push a branch only when the destination can safely accept the update.
Support source repositories with packed objects and packed refs.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git clone <source> <directory>` | Create a checkout, configure `origin`, and track the source’s default branch. |
| `mini-git fetch origin` | Transfer missing objects and refresh `refs/remotes/origin/*` and `FETCH_HEAD`. Preserve local branches, the index and working files. |
| `mini-git push origin <branch>` | Create or fast-forward the same branch at the destination. Update the corresponding tracking ref after success. |

Start with local filesystem paths, bare or ordinary source repositories,
and one named branch per push. Reject non-fast-forward pushes and updates
to the checked-out branch of a non-bare destination.

## Walkthrough

Run in a temporary directory with Git author and committer details set.

```sh
git init -b main seed
echo first > seed/notes.txt
git -C seed add notes.txt
git -C seed commit -m "Start notes"
git clone --bare seed origin.git
git -C origin.git repack -ad
git -C origin.git pack-refs --all

mini-git clone origin.git alice
mini-git clone origin.git bob
cd alice
echo second >> notes.txt
mini-git add notes.txt
mini-git commit -m "Extend notes"
mini-git push origin main

cd ../bob
mini-git fetch origin
mini-git rev-parse main
mini-git rev-parse origin/main
mini-git merge origin/main
git fsck --strict
```

After fetch, Bob’s `main` should still point to the first commit and
`origin/main` should match Alice’s new tip. The merge should fast-forward
and leave both lines in `notes.txt`.

## Implementation sequence

### 1. Open local repositories and resolve refs

- [x] Open bare and ordinary repositories by explicit path. Reject invalid
      sources and unsupported transports before creating a destination.
- [x] Read `packed-refs`, including peeled tag records. Prefer loose refs
      with the same name and list each ref once. Prevent deleted or renamed
      branches from reappearing through stale packed entries.
- [x] Resolve remote-tracking names such as `origin/main`. Read and write
      the remote URL, fetch mapping and branch upstream in Git config.

### 2. Transfer reachable objects

- [x] Reuse the pack reader and reachability walk from Milestone 17.
      Walk selected tips through commits, trees, blobs and annotated tags.
- [x] Verify incoming objects and their dependencies before publishing
      refs. Handle repeated transfers and objects already present locally.

### 3. Clone and check out the default branch

- [x] Accept a missing or empty destination. Refuse a nonempty directory
      and clean up only files created by the failed clone.
- [x] Set up `origin`, remote-tracking refs, local HEAD and upstream.
      Populate the index and working tree from the selected commit.
- [x] Cover empty sources, detached HEAD and default branches other than
      `main`. Preserve executable bits and symbolic links.

### 4. Fetch remote changes

- [x] Apply the configured branch mapping and record fetched tips in
      `FETCH_HEAD`. Handle new, unchanged and rewritten remote branches.
- [x] Protect local refs and uncommitted changes. Check locks and detect
      concurrent ref changes before publishing updates.

### 5. Push a branch safely

- [x] Resolve the local branch and inspect the destination tip. Allow
      branch creation, an unchanged tip or a fast-forward.
- [x] Refuse divergent histories and checked-out destination branches.
      Recheck the expected old tip under lock before updating the ref.
- [x] Refresh the sender’s tracking ref after the push succeeds. Report
      any local tracking failure distinctly from a rejected push.

## Acceptance checks

- [x] Compare disposable repositories with Git after clone, fetch and
      push. Check object IDs, refs, upstream config, index and working files.
- [x] Run the walkthrough and `git fsck --strict` in all repositories.
      Exercise loose, packed and mixed storage, including loose overrides.
- [x] Fetch with staged, unstaged and untracked files. Confirm that local
      HEAD, branches, index and working files retain their original state.
- [x] Have two clones push competing commits. Reject the stale push and
      verify the first writer’s commit is still reachable.
- [x] Cover missing objects, malformed refs, locked destinations, unsafe
      paths and interrupted transfers. Check that no published ref points
      to an incomplete object graph.
- [x] Document commands, supported repository layouts and limits in the README.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 273 passed, 0 failed |

## Verified behavior and limits

- The walkthrough passed with a packed bare source. Fetch advanced
  `origin/main` while Bob’s branch and file stayed at the first commit.
  The subsequent merge fast-forwarded. All four repositories passed
  `git fsck --strict`.
- The integration tests compare refs, upstream configuration, checkout
  state and `FETCH_HEAD` with Git. They cover competing pushes, a missing
  blob, lock failures, packed branch removal and unsafe paths. A unit
  test simulates a ref changing between observation and locking.
- Clone stages its checkout in a temporary directory. Transfers verify
  reachable objects and write missing objects as loose files. Failed
  transfers can leave unreachable objects. Ref locks are reserved before
  publication, but each rename is atomic individually. A crash during
  publication can leave only some refs updated.
- Clone includes tags. Fetch tracks branches only. Push supports one
  branch and refuses destinations with linked worktrees. Local filesystem
  transfers require trusted repositories and do not run server hooks.

## Deferred scope

Network protocols and authentication, thin packs, shallow and partial
clones, arbitrary refspecs, force pushes, remote branch deletion, pruning
and garbage collection.
