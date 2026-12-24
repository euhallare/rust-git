# Milestone 19 — Network transport and remote synchronization

[Roadmap](ROADMAP.md) · [Previous milestone](18-local-clone-fetch-and-push.md)

**Branch** `feat/network-transport-and-remote-synchronization`

**Status** Implemented and verified locally.

## Goal

Extend clone, fetch and push to Git servers over SSH. Use the system SSH
client for authentication and host verification. Reuse Milestone 18’s
checkout, tracking and ref safety rules, and Milestone 17’s pack support.

## Command behavior

| Command | Expected behavior |
|---|---|
| `mini-git clone ssh://host/path/repo.git <directory>` | Discover the default branch, download and verify objects, configure `origin` and check out the branch. |
| `mini-git fetch origin` | Negotiate missing objects, refresh tracking refs and write `FETCH_HEAD`. Preserve local branches, the index and working files. |
| `mini-git push origin <branch>` | Create or fast-forward one remote branch. Refresh its tracking ref after the server confirms success. |

Start with absolute paths and SSH host aliases. Keep usernames, keys and
other credentials in SSH configuration or an agent. Reject URLs containing
userinfo. Continue to support local paths.

## Walkthrough

Use a disposable SSH host configured as `mg-test` with a verified host key,
Git installed and an empty bare repository at `/srv/git/demo.git` whose
HEAD names `main`. Run in a temporary directory with Git identity configured.

```sh
git init -b main seed
echo first > seed/notes.txt
git -C seed add notes.txt
git -C seed commit -m "Start notes"
git -C seed push ssh://mg-test/srv/git/demo.git main

mini-git clone ssh://mg-test/srv/git/demo.git alice
mini-git clone ssh://mg-test/srv/git/demo.git bob
cd alice
echo second >> notes.txt
mini-git add notes.txt
mini-git commit -m "Extend notes"
mini-git push origin main

cd ../bob
mini-git fetch origin
mini-git rev-parse main
mini-git rev-parse origin/main
git ls-remote origin refs/heads/main
mini-git merge origin/main
git fsck --strict
```

After fetch, Bob’s `main` should still name the first commit. His
`origin/main` should match the tip reported by Git. The merge should
fast-forward and leave both lines in `notes.txt`.

## Implementation sequence

### 1. Open an SSH session

- [x] Select the transport before resolving filesystem paths. Validate
      hosts and paths before creating a clone destination or starting SSH.
- [x] Invoke SSH directly with a fixed Git service and safely quoted
      repository path. Reject option injection and control characters.
- [x] Preserve host verification, redact sensitive diagnostics and reap
      the child process on success, protocol failure or disconnect.

### 2. Discover refs and capabilities

- [x] Implement bounded Git protocol v0 packet reads and writes, including
      flush packets, partial reads, malformed lengths and unexpected EOF.
- [x] Parse advertised refs, capabilities and symbolic HEAD. Handle empty
      repositories, peeled tags and default branches other than `main`.
- [x] Request only supported capabilities. Reject incompatible object
      formats and unsupported protocol responses before updating refs.

### 3. Clone and fetch through git-upload-pack

- [x] Select wanted tips, advertise available commits and handle negotiation
      replies. Skip the pack transfer when all required objects are present.
- [x] Request self-contained packs. Verify checksums, deltas and reachable
      dependencies before publishing refs or installing a checkout.
- [x] Apply the configured fetch mapping and preserve local work. Clean up
      failed clones without removing pre-existing files.

### 4. Push through git-receive-pack

- [x] Compare the advertised tip with local history. Reject divergence
      and ask the user to fetch when the remote tip is unknown locally.
- [x] Send the expected old ID, new ID and branch name with a pack of
      required objects. Handle branch creation and unchanged tips.
- [x] Require unpack and per-ref status reports. Distinguish rejection,
      lost confirmation and local tracking failures. Leave tracking refs
      untouched when the remote outcome is unknown.

## Acceptance checks

- [x] Compare clone, fetch and push with Git using disposable repositories.
      Check refs, upstream configuration, object IDs and checkout contents.
- [x] Use a local SSH test double that runs Git’s real server commands so
      CI needs no network, private keys or running SSH daemon.
- [x] Run the SSH walkthrough and check repository integrity with Git.
- [x] Cover repeated fetches, rewritten branches, dirty worktrees, competing
      pushes, server hook rejection and disconnects before confirmation.
- [x] Reject corrupt packs and truncated packets without publishing refs
      to incomplete objects. Check that credentials never reach config,
      logs or error messages.
- [x] Run local transport regression tests and document SSH setup,
      supported URL syntax and limitations in the README.

| CI check | Result |
|---|---|
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --all-targets` | 282 passed, 0 failed |

## Verified behavior and limits

- The walkthrough used OpenSSH with a temporary host key, client key and
  SSH server on loopback. Git served the bare repository. Bob’s fetch
  advanced only the tracking branch, the merge fast-forwarded and all
  four repositories passed `git fsck --strict`.
- The offline tests run Git’s upload and receive services behind an SSH
  stand-in. They cover annotated tags, non-default branches, an empty
  repository, rewritten tips, dirty worktrees, competing pushes, server
  hook rejection, malformed responses and lost confirmation.
- The client requires a known host key and non-interactive authentication.
  Configure the user and port through SSH. Protocol v0 may omit the name
  of an unborn branch, in which case clone uses `main`.
- Incoming packs are processed in memory with a 500,000-entry limit and
  separate 256 MiB limits for wire bytes and expanded data, including
  delta instructions. A failed fetch can leave unreachable loose objects.
  Ref publication retains Milestone 18’s per-ref atomicity.

## Deferred scope

HTTP(S), the native Git daemon transport, protocol v2, built-in credential
storage, thin packs, shallow and partial clones, force pushes, remote branch
deletion, pruning and garbage collection.
