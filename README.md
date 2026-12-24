# rust-git

[![CI](https://github.com/euhallare/rust-git/actions/workflows/ci.yml/badge.svg)](https://github.com/euhallare/rust-git/actions/workflows/ci.yml)

A small Git implementation in Rust that reads and writes **real Git repositories**. Objects, trees, commits, refs and the index file are byte-compatible with the `git` CLI, and the test suite proves it by running both tools on the same input and comparing results.

Built as a learning project: no Git libraries, only `sha1`, `flate2` and `hex` for primitives.

## Commands

| Command | What it does |
|---|---|
| `init [path]` | Create `.git/` (objects, refs, HEAD, config) |
| `clone <source> <directory>` | Clone a local or SSH repository and configure `origin` and the default branch |
| `fetch [remote]` | Refresh tracking refs and `FETCH_HEAD` from a configured remote (default `origin`) |
| `push <remote> <branch>` | Create or fast-forward the same branch on a remote |
| `hash-object [-w] <file>` | Hash a file as a blob, optionally storing it |
| `fsck` | Verify stored objects and their dependencies, then list unreachable objects |
| `gc [--dry-run]` | Preview or perform offline repacking and pruning with a two-week grace period |
| `repack -a` | Pack objects reachable from HEAD and all refs, retaining existing object files |
| `cat-file (-p\|-t\|-s) <id>` | Print an object's content, type or size |
| `add <path>...` | Stage files, directories or deletions (writes the v2 index) |
| `restore [-s <source>] [-S] [-W] [--] <path>...` | Restore selected index entries or working files |
| `rm [-r] [-f] [--cached] [--] <path>...` | Stage tracked deletions and optionally keep working files |
| `write-tree` | Write the index as nested tree objects |
| `ls-tree [-r] [--name-only] <id>` | List a tree |
| `status` | Short-format status: staged, unstaged and untracked (also `-s`, `--porcelain`) |
| `diff [--cached] [-U<n>] [path...]` | Unified diff (Myers) of index vs working tree, or HEAD vs index |
| `commit -m <msg>` | Commit the index and advance the branch |
| `log [--oneline] [-n N] [rev]` | Walk history from any revision (date-ordered graph walk, handles merges) |
| `branch [-d\|-D\|-m] [name [start]]` | List, create, delete (with merged check) and rename branches |
| `reflog [show] [-n N] [ref]` | Show recent updates to HEAD or a local branch |
| `rev-parse [--short\|--abbrev-ref] <rev>...` | Resolve `HEAD@{1}`, `HEAD~2`, `main^2`, tags and abbreviated ids |
| `rebase [-i] <upstream>` | Replay the current branch onto a new base, optionally editing the plan |
| `rebase --continue` / `--skip` / `--abort` | Resume, discard the current step or restore the original checkout |
| `stash` / `stash push [-m message]` | Save staged and unstaged changes to tracked files, then restore HEAD’s files |
| `stash list` | List saved entries, newest first |
| `stash apply [--index] [entry]` | Restore saved work and keep the entry |
| `stash pop [--index] [entry]` | Restore saved work and remove the entry on success |
| `stash drop [entry]` | Remove one entry from the stack |
| `cherry-pick <rev>` | Apply one commit’s change and preserve its author |
| `revert <rev>` | Record the inverse change in a new commit |
| `cherry-pick --continue` / `cherry-pick --abort` | Finish or abandon a stopped cherry-pick |
| `revert --continue` / `revert --abort` | Finish or abandon a stopped revert |
| `merge-base [--all] <a> <b>` | Best common ancestor(s), including criss-cross histories |
| `merge [--no-ff] [-m msg] <rev>` | Fast-forward, force a merge commit, or three-way merge diverged histories |
| `merge --abort` / `merge --continue` | Abandon a conflicted merge or commit its resolution with the saved message |
| `reset [--soft\|--mixed\|--hard] [<rev>]` | Move the current tip and optionally restore the index and tracked files |
| `reset [<rev>] -- <path>...` | Restore selected index entries without moving HEAD or editing files |
| `checkout [-b] <branch\|commit-id>` | Switch snapshots; refuses to overwrite local changes |

## Clone, fetch, and push

Start with a local repository whose default branch is `main`. For a shared
destination you can create a bare repository with Git.

```sh
git clone --bare project shared.git
mini-git clone shared.git alice
mini-git clone shared.git bob
cd alice
echo "Review the changes" >> notes.txt
mini-git add notes.txt
mini-git commit -m "Add review note"
mini-git push origin main
cd ../bob
mini-git fetch origin
mini-git log --oneline origin/main
mini-git merge origin/main
```

Local clone accepts a bare or ordinary repository and an absent or empty
destination. It configures an absolute path for `origin`, copies tags,
creates tracking refs for source branches and checks out the default
branch. An empty source keeps its unborn branch name. A detached source
produces a detached checkout.

Fetch updates tracking refs, including rewritten tips, and records the
upstream branch first in `FETCH_HEAD`. Your branch, index and working files
stay in place until you choose to merge. Fetch uses the configured
`+refs/heads/*:refs/remotes/<remote>/*` mapping. It does not prune deleted
branches or fetch new tags.

Push accepts one local branch and rejects divergent updates. Local pushes
also reject updates to a checked-out branch in an ordinary repository. If the destination accepts
the push but the local tracking update fails, run `mini-git fetch origin`
to refresh it. Both commands use remote settings in the repository config.

Use trusted SHA-1 repositories. Local transfers support file-based refs,
read loose or packed objects and write missing objects as loose files.
Local pushes do not run server hooks or support linked worktree destinations.
Neither transport supports custom push URLs, force pushes or arbitrary refspecs.

### SSH remotes

Use `ssh://host/absolute/path` with an SSH host alias or hostname. Configure
the account, port and key in `~/.ssh/config`, and verify the host key before
cloning. For example, an alias for a Git server might look like this.

```sshconfig
Host team-git
    HostName git.example.org
    User git
    IdentityFile ~/.ssh/id_ed25519
```

```sh
mini-git clone ssh://team-git/srv/git/project.git project
cd project
mini-git fetch origin
mini-git push origin main
```

The system SSH client runs in batch mode with strict host key checking.
Use an agent for passphrase-protected keys. URLs with user information,
ports, query strings or percent escapes are unsupported. The repository
stores the URL as supplied. Keep credentials out of it. If SSH fails,
check authentication and the host key with your SSH client.

The server must support Git protocol v0 and provide `git-upload-pack` for
clone and fetch, and `git-receive-pack` with `report-status` for push.
Server hooks and permissions apply. If confirmation is lost, fetch and
inspect the tracking ref before retrying. Empty servers that omit the
unborn branch name default to `main` on the client.

Packs are handled in memory. Incoming packs are limited to 500,000 entries,
256 MiB on the wire and 256 MiB for inflated entries plus reconstructed
deltas. Thin packs, shallow clones and partial clones are unsupported.

## Packing objects

Run `mini-git repack -a` to write a self-contained pack and matching index
under `.git/objects/pack`. It includes objects reachable from HEAD and
loose and packed refs, including annotated tags. It keeps existing loose objects and
older packs, so a repack can increase disk usage. An empty repository
produces no pack.

```sh
mini-git repack -a
git verify-pack -v .git/objects/pack/*.idx
git fsck --strict
```

Object reads and abbreviated IDs work across loose files and multiple
SHA-1 version 2 packs with version 2 indexes. The reader follows offset
and reference deltas up to 128 levels within a pack. The writer compares
the previous 32 entries, reuses common prefixes and suffixes, and emits
an offset delta only when it saves space. It caps chains at 16 levels.

The reader caches complete packs in memory and the writer builds its
output in memory. Large repositories can require substantial RAM.
Thin packs are unsupported.

## Repository integrity and garbage collection

Run maintenance on an idle repository. Stop Git writers and background
maintenance first. The collection lock excludes other mini-git collectors,
but external writers do not share it.

```sh
mini-git fsck
mini-git gc --dry-run
mini-git gc
git fsck --full --strict
```

`fsck` checks every loose copy and every indexed pack entry, including
unreachable objects. It exits with an error on the first corrupt object,
invalid dependency or unreadable recovery source. A valid unreachable
object is informational and can still be recovered by ID.

`gc --dry-run` builds the same plan in memory and prints the proposed pack,
retained paths and removals without writing files. `gc` verifies the new
pack on disk before removing duplicate loose files or superseded packs.
It protects HEAD, refs, both ends of reflog entries, stashes, index stages,
cached trees, conflict recovery data and supported operation state.

Only unreachable loose objects older than 14 days are eligible for pruning.
Recent objects protect their older dependencies. Packs with unique
unreachable data or a keep marker are retained intact. Collection does
not expire reflogs, repair corruption or partially rewrite mixed packs.

Use ordinary or bare SHA-1 repositories with file-based refs. Maintenance
refuses linked worktrees, alternate object stores, shallow repositories,
multi-pack indexes and Git sequencer or rebase directories. Finish those
Git operations before running maintenance.

## Restoring and removing files

If you stage a file and then edit it again, these commands recover different
versions. Neither command moves HEAD or changes `ORIG_HEAD`.

| Command | Effect |
|---|---|
| `mini-git restore -- file` | Discard unstaged edits and recover the staged version. |
| `mini-git restore --staged -- file` | Unstage the file by restoring its HEAD entry. Keep working edits. |
| `mini-git restore -SW -- file` | Replace both the index entry and the working file with HEAD. |
| `mini-git restore --source=HEAD~1 -- file` | Copy an older version to the working tree only. |
| `mini-git rm -- file` | Remove the tracked file and stage its deletion. |
| `mini-git rm --cached -- file` | Stop tracking the file but keep it on disk. |
| `mini-git rm -r -- dir` | Remove tracked descendants, leaving untracked neighbors alone. |

`--source` (`-s`) accepts a commit, a tag pointing to a commit, or a tree ID.
`--staged` (`-S`) and `--worktree` (`-W`) can be combined. **Restore can
discard edits or delete tracked files that are absent from the source.**
Restoring to the working tree can also **overwrite an untracked file**
at the selected path or replace a regular file blocking a directory.
For example, restoring `config/settings.json` can replace a file named
`config` with a directory. With `--staged` alone, the conflicting file
entry is removed from the index and the file on disk stays intact.
Save any content you need before restoring. Mini-git still refuses to
follow parent symlinks or delete untracked children to replace a directory.

Ordinary `rm` protects modified files and staged changes. For a file still
on disk, `--cached` requires the staged version to match HEAD or the working
file. `--force` (`-f`) overrides content checks, including protection for a
version that exists only in the index. Directory removal still requires `-r`.

Both commands take literal paths relative to the current directory. Use
`--` before names starting with a dash. During a merge, plain `restore`
rejects an unmerged path. Use `restore --staged` to take its HEAD entry
or `rm` to resolve by deletion. The merge remains pending.

## Detecting renames

Stage both paths after moving a tracked file.

```sh
mv notes.txt guide.txt
mini-git add notes.txt guide.txt
mini-git status --porcelain
mini-git diff --cached
```

An exact move prints `R  notes.txt -> guide.txt` and a 100% similarity
patch. Later edits appear in the second status column. Before staging,
the new path is untracked and plain `diff` shows the deletion. Filtering
a cached diff to only one path shows just that deletion or addition.

Three-way merges carry edits across a move on either branch. Resolve
conflicting paths with `add` or `rm`, then use `merge --continue`, or
restore the original checkout with `merge --abort`.

Detection pairs identical blobs first, then compares regular files at
a 50% similarity threshold. If more than one million candidate pairs
remain, only exact matches are used. Ambiguous matches can differ from
Git. Copy detection and directory rename inference are unsupported.

## Merging diverged branches

Run `mini-git merge feature` from the branch you want to update. Commit any
staged work first. A three-way merge compares the common ancestor, HEAD
(ours), and the target (theirs). It combines independent edits, preserves
unrelated working changes, and creates a commit with HEAD as the first
parent and the target as the second.

If the merge exits with conflicts, HEAD stays put. Clean changes are staged.
For text conflicts, edit the regions between `<<<<<<< HEAD`, `=======`, and
`>>>>>>> feature`. For binary or symlink conflicts, choose the file or link
to keep. A modify/delete conflict leaves the modified version on disk.
To choose deletion, remove the file before staging its path.

```bash
mini-git status
# Resolve each conflicted path, then stage it, including deletions.
mini-git add path/to/file
mini-git merge --continue
```

Short status shows `UU` for both modified, `AA` for both added, `UD` for
deleted by them, and `DU` for deleted by us. `diff` identifies unmerged paths
without printing a combined patch. Use `git ls-files -u` to inspect the
available index stages (1 base, 2 ours, 3 theirs). The merge target and
message are recorded in `.git/MERGE_HEAD` and `.git/MERGE_MSG`. Use
`merge --continue` to commit the saved message without opening an editor,
or `commit -m "Merge feature"` to supply a new one. Both create a two-parent
commit, even if you keep the original HEAD tree.

Use `mini-git merge --abort` to abandon the merge. It restores conflicted
files and undoes clean merge changes while preserving unrelated unstaged
edits. Save any resolutions you want to keep first. If you edit a staged
resolution again, abort can refuse to overwrite it. Another merge or checkout
is blocked while the merge is pending.

## Rebasing a local branch

Start on a local branch with clean tracked files and index. To save its
current tip and replay its unique commits onto main, run

```sh
mini-git branch before-rebase
mini-git rebase main
```

Rebase can change commit IDs. Mini-git replays on detached HEAD and moves
the original branch at completion. It refuses to overwrite an externally
moved branch. The replay range must be linear and share a single merge
base with the upstream. Initially empty commits are kept. A pick whose
change is already present in the resulting tree is skipped.

If a conflict stops replay, use `mini-git status` to find the paths.
Resolve them with `mini-git add` or `mini-git rm`, then run
`mini-git rebase --continue`. Inspect the source with
`mini-git log -n 1 REBASE_HEAD`. Use `mini-git rebase --skip` to discard
the current step or `mini-git rebase --abort` to return to the original
branch and discard the replay. Use mini-git for recovery of its own rebases.

For interactive replay, run `GIT_EDITOR=vi mini-git rebase -i main`.
Reorder the lines, use `squash` to combine a commit with the preceding
retained commit, or use `drop` to omit it. Keep each ID exactly once.
An empty plan cancels. Explicitly dropping every commit moves the branch
to the upstream. Squash opens a second editor for the combined message.

Set `GIT_SEQUENCE_EDITOR` to override the todo editor. Message editing
uses `GIT_EDITOR`, then `VISUAL` or `EDITOR`. Each setting names one
executable that receives the file path. Use a wrapper script for arguments.

## Stashing work

Use `mini-git stash` to put tracked edits aside before switching branches.
To name the entry and later restore the original split between staged and
unstaged changes, run

```sh
mini-git stash push -m "draft parser"
mini-git stash list
mini-git stash pop --index
```

Apply, pop and drop default to the newest entry. To inspect older work
while keeping it saved, use `mini-git stash apply 'stash@{1}'` or
`mini-git stash apply 1`. Entry numbers change after a push or drop.
Plain apply and pop leave edits to existing files unstaged and stage
newly introduced files. If `--index` cannot restore the saved index,
save any local staged work first or retry without the flag.

If a pop conflicts, the entry stays on the stack. Inspect `mini-git status`,
resolve the conflicts with `add` or `rm`, and verify the result. There is
no continue step. Check `stash list` before dropping the saved entry.

Push requires an existing HEAD. Untracked and ignored files stay in place.
Apply and pop support ordinary two-parent Git stashes. Entries created
with an extra parent for untracked files require Git to restore them.
Finish any pending merge, cherry-pick or revert before pushing or applying.

## Cherry-pick and revert

Start with an existing HEAD and no staged changes. For example, if the tip
of `topic` fixes a bug, apply just that fix to the current branch with

```sh
mini-git cherry-pick topic
```

To undo the latest commit while keeping its history, run

```sh
mini-git revert HEAD
```

Both commands create a commit with the previous HEAD as its only parent.
Cherry-pick preserves the original author and date. Revert uses the current
author and names the reverted commit in the message. Both accept one root
or single-parent commit, including a revision like `'main@{1}'`. Merge
commits, ranges, multi-commit sequences and `--no-commit` are unsupported.

On a conflict, HEAD stays put and clean changes are staged. Inspect
`mini-git status`, edit the affected files and stage each resolution with
`mini-git add <file>` or `mini-git rm <file>`. Then use the matching
`--continue` command to commit the staged result with the saved message.
Use `mini-git commit -m "message"` to supply your own message instead.

Use the matching `--abort` command to discard the operation’s changes,
including staged resolutions. It preserves unrelated unstaged edits and
can refuse if you edit a staged resolution again. A path reset keeps the
operation pending. A successful whole reset ends it.

An empty cherry-pick stops for recovery. Use `mini-git cherry-pick --abort`
to leave it, or stage a change and continue. An empty revert exits without
starting a pending operation.

## Reset

| Command | Current tip | Index | Working files |
|---|---|---|---|
| `mini-git reset --soft HEAD~1` | Move back one commit | Keep | Keep |
| `mini-git reset HEAD~1` | Move back one commit | Restore from target | Keep |
| `mini-git reset --hard HEAD~1` | Move back one commit | Restore from target | Restore tracked files |
| `mini-git reset -- src/file.rs` | Keep | Unstage just this path | Keep |

The default is `--mixed` with target `HEAD`. Use `reset -- name` for a path
and `reset name --` for a revision when both exist. Directories include
their descendants. Paths are literal, without wildcard expansion by mini-git.

**Hard reset discards staged and unstaged changes to tracked files**, even
with no revision argument. Mini-git refuses to overwrite obstructing untracked
files or follow unsafe parent symlinks. Git can remove untracked obstructions.
A whole mixed or hard reset ends a pending merge. Mixed reset leaves the
working files, including any conflict markers, in place. A path reset leaves
the merge pending. Soft reset is blocked during a merge.

A whole reset or merge saves the previous tip as `ORIG_HEAD` when one
exists. Inspect it with `mini-git rev-parse ORIG_HEAD`. It records one commit,
does not preserve uncommitted edits, and can be replaced by the next operation.
Reset keeps the current branch checked out or preserves detached HEAD.

## Recover a previous tip

After an accidental reset, inspect the local HEAD log and save the desired
commit on a new branch. For example, if the reset was the latest update
and the previous entry shows the commit you want, run

```sh
mini-git reflog -n 5
mini-git rev-parse 'HEAD@{1}'
mini-git branch rescue 'HEAD@{1}'
```

Creating `rescue` leaves HEAD, the index and working files alone. Selector
numbers change with each update. Reflogs cannot recover discarded
uncommitted edits.

`HEAD@{0}` is the latest recorded HEAD value. Checkouts appear in the HEAD
log, while `mini-git reflog show main` lists updates to main. Use
`main@{1}` or `refs/heads/main@{1}` for its previous tip. Append parent
steps as usual, for example `mini-git log 'main@{1}~1'`.

Mini-git reads and writes loose Git reflogs under `.git/logs`. An existing
repository starts recording on the next update if it has no log. Numeric
selectors require recorded history. Date selectors, implicit `@{N}`,
reflog expiration and reflog pruning are unsupported.

## How it is verified

Every feature is tested differentially against the real `git` binary:

- **Same ids:** blob, tree and commit ids from mini-git equal git's for the same input (including empty files, NUL bytes, Unicode names, symlinks, executables).
- **Maintenance:** `cargo test --test maintenance` checks recovery, corruption and pruning in disposable repositories. Git verifies the resulting packs and object graphs.
- **Real git accepts our data:** repositories we create pass `git fsck --strict`, and `git log`/`git status` work on them.
- **We accept git's data:** we read objects, trees and indexes written by git (including its index extensions).
- **Output parity:** `log`, `ls-tree`, `status` and `diff` output is byte-identical to git's (`diff` is compared with `git diff --no-indent-heuristic`, including thousands of randomized edits; `MINI_GIT_FUZZ_ROUNDS=5000 cargo test --release --test diff` runs it harder).
- **Revisions, branches and merges:** `rev-parse` agrees with git on ~55 spellings (suffix chains, tags, nested branch names, ambiguous abbreviations); `merge` runs side by side with git on identical copies of a repository and must produce the same commit ids, index and work tree; merge bases and ancestry are checked against git on random commit graphs, including criss-crosses.
- **Three-way merges:** `cargo test --test three_way_merge` compares merged files, conflict markers, index stages, porcelain status, and resolved commits with Git. It also checks that refused merges preserve local work.
- **Rebase:** `cargo test --test rebase` compares linear and interactive histories with Git and exercises conflict recovery, failed editors, moved branches and interrupted checkpoints.
- **Cherry-pick and revert:** `cargo test --test replay` compares commit bytes, conflict stages, working files and reflogs with Git. Both tools can continue the other’s single-commit conflicts.
- **Stash:** `cargo test --test stash` compares stash commits, reflogs, selectors and restored files with Git. It also checks conflicts, lock failures and unsafe paths.
- **Reflogs:** `cargo test --test reflog` compares log bytes, displayed entries and recovery operations against Git. It also tests corrupt records and lock failures.
- **Reset and recovery:** `cargo test --test reset --test three_way_merge` compares refs, index stages, working files, and recovered merge commits with Git in temporary repositories.
- **Restore and removal:** `cargo test --test restore --test rm` checks file bytes, modes, symlink targets, index stages, conflict handling, and refusal cases against disposable Git repositories.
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

`remote.rs` shares checkout and tracking updates between local and SSH transfers. `remote/ssh.rs` runs SSH and `remote/protocol.rs` handles Git packets. `graph.rs` checks reachable objects for transfers and repacking. `refs.rs` resolves loose and packed refs, including symbolic remote defaults.

`maintenance.rs` plans collection and verifies replacement packs before deletion. `maintenance/roots.rs` finds recovery sources and `maintenance/storage.rs` checks stored copies and connectivity.

`pack.rs` validates packs and indexes. `pack/delta.rs` handles delta instructions, `pack/receive.rs` unpacks incoming data without an index and `pack/write.rs` builds packs for storage and transfer.

`status.rs` (three-way comparison) and `ignore.rs` (`.gitignore` patterns) sit beside `worktree.rs`. `revision.rs` parses revisions, `branch.rs` manages `refs/heads`, and `merge.rs` joins histories (`history.rs` supplies merge bases). `replay.rs` applies or reverses one commit using the same planner. `merge/three_way.rs` compares paths and modes. `merge/content.rs` aligns lines using histogram diff with a Myers fallback, then refines overlapping edits into conflict regions. `diff.rs` is a pure line-diff library (Myers with Git's pre- and post-processing) and `patch.rs` turns repository state into `git diff` output. `date.rs`, `config.rs` and `identity.rs` are small leaf modules (timestamps, config reading, author resolution).

## Interesting details

- Object id = SHA-1 of `"<kind> <size>\0" + content`, stored zlib-compressed at `objects/ab/cdef...`.
- Tree entries sort directories **as if their name ended in `/`**, but the index sorts by plain path bytes. Both orders are implemented and tested.
- Refs, `HEAD` and the index are written via lock file + rename, so readers never see partial data.
- `diff` ports the structure of Git's xdiff: trim common ends, discard unmatched lines, linear-space Myers (middle snake), then slide each change group to a canonical spot. On a 200,000-line file with 2,000 edits it takes about the same time as `git diff` and prints identical bytes.
- Checkout validates every affected path **before** touching the disk.
- Errors are typed (`thiserror`), library code has no `unwrap`/`expect`, and file names are handled as raw bytes, not `String`.

## Limitations

`.gitignore` without POSIX classes or the global ignore file, `status` without the long format, `diff` without Git's indent heuristic or the speed heuristics for huge edit scripts, no `^{type}` revision syntax, numeric reflog selectors only, local and SSH remotes only, index v2 only, UTC default timezone. Unix only.

Three-way merges require a single best common ancestor. They reject file/directory collisions, incompatible
concurrent type changes, and submodule changes. Octopus merges, custom merge
drivers, combined diffs, and autostash are unsupported.
