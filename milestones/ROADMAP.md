# Mini-git roadmap

Milestones 9–20 cover three-way merges, recovery, selective file operations,
reflogs, cherry-pick, revert, stash, rebase, rename detection,
packfiles, delta compression, local and SSH transfers, garbage collection
and repository integrity. All milestones on this roadmap are complete.

| # | Milestone | Status | Difficulty | What should work by the end |
|---|---|---|---|---|
| 9 | [Three-way merge](09-three-way-merge.md) | Complete | Hard | Merge diverged histories with one best base and resolve conflicts through `add` and `commit -m`. |
| 10 | [Reset and merge recovery](10-reset-and-merge-recovery.md) | Complete | Medium–hard | Abort or continue a merge, reset a branch, and unstage selected paths. |
| 11 | [Restore and remove files](11-restore-and-rm.md) | Complete | Medium | Use `restore` to recover files from the index or a tree and `rm` to stage removals, including `--cached`. |
| 12 | [Reflog and history recovery](12-reflog-and-history-recovery.md) | Complete | Medium | Record ref movements, display the reflog, and recover a previous tip with a selector such as `HEAD@{1}`. |
| 13 | [Cherry-pick and revert](13-cherry-pick-and-revert.md) | Complete | Hard | Apply a commit’s change or its inverse, resolve conflicts, and continue or abort the operation. |
| 14 | [Stash](14-stash.md) | Complete | Hard | Save staged and unstaged changes, list saved states, and apply, pop, or drop a stash. |
| 15 | [Rebase](15-rebase.md) | Complete | Very hard | Replay commits onto a new base, resume after conflicts, and support interactive reordering, squashing, and dropping. |
| 16 | [Rename detection](16-rename-detection.md) | Complete | Hard | Recognize exact and similar renames in status and diff, then use those matches in three-way merges. |
| 17 | [Packfiles and delta compression](17-packfiles-and-delta-compression.md) | Complete | Very hard | Locate packed objects, reconstruct delta chains, and produce packs that Git can read and verify. |
| 18 | [Local clone, fetch, and push](18-local-clone-fetch-and-push.md) | Complete | Very hard | Transfer objects between local repositories, update remote-tracking refs, and reject unsafe ref updates. |
| 19 | [Network transport and remote synchronization](19-network-transport-and-remote-synchronization.md) | Complete | Very hard | Clone, fetch and push over SSH using Git protocol v0. Verify incoming packs and confirm remote updates before refreshing tracking refs. |
| 20 | [Garbage collection and repository integrity](20-garbage-collection-and-repository-integrity.md) | Complete | Very hard | Check object connectivity, report corruption, repack reachable data, and protect recoverable objects during pruning. |

## How to track progress

Keep a separate implementation checklist in this directory for each upcoming
milestone. Link it from the table when planning starts. Mark it complete after
the supported behavior has been compared with Git in temporary repositories,
failure cases have been tested, and the repository’s CI checks pass.
