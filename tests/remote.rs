//! Local transport fixtures use real Git as a reader, writer and reference.
#[allow(dead_code)]
mod common;
use common::{MINI, command, git, run};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
use tempfile::{TempDir, tempdir};

fn mini(r: &Path, args: &[&str]) -> Vec<u8> {
    run(r, MINI, args)
}
fn reject(r: &Path, args: &[&str]) -> String {
    let out = command(r, MINI).args(args).output().unwrap();
    assert!(
        !out.status.success() && out.status.code() != Some(101),
        "{args:?} {out:?}"
    );
    String::from_utf8(out.stderr).unwrap()
}
fn commit(r: &Path, text: &str) {
    fs::write(r.join("notes"), text).unwrap();
    git(r, &["add", "notes"]);
    git(r, &["commit", "-m", text]);
}
fn rev(r: &Path, name: &str) -> Vec<u8> {
    git(r, &["rev-parse", name])
}
fn fsck(r: &Path) {
    git(r, &["fsck", "--strict"]);
}
fn fixture() -> TempDir {
    let tmp = tempdir().unwrap();
    let r = tmp.path();
    git(r, &["init", "-b", "trunk", "seed"]);
    let seed = r.join("seed");
    fs::write(seed.join("run"), "echo hello\n").unwrap();
    fs::set_permissions(seed.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("run", seed.join("link")).unwrap();
    git(&seed, &["add", "."]);
    commit(&seed, "base");
    git(&seed, &["tag", "-a", "v1", "-m", "release"]);
    git(&seed, &["branch", "topic/x"]);
    commit(&seed, "next");
    git(r, &["clone", "--bare", "seed", "origin.git"]);
    let bare = r.join("origin.git");
    git(&bare, &["repack", "-ad"]);
    git(&bare, &["pack-refs", "--all"]);
    tmp
}

#[test]
fn clone_matches_git_with_packs_tags_and_nested_branches() {
    let tmp = fixture();
    let r = tmp.path();
    git(r, &["clone", "origin.git", "control"]);
    let a = r.join("ours");
    let b = r.join("control");
    fs::create_dir(&a).unwrap();
    mini(r, &["clone", "origin.git", "ours"]);
    for args in [
        &["show-ref", "--head", "--dereference"][..],
        &["ls-files", "--stage"],
        &["status", "--porcelain"],
        &["symbolic-ref", "HEAD"],
        &["symbolic-ref", "refs/remotes/origin/HEAD"],
        &["rev-parse", "@{upstream}"],
    ] {
        assert_eq!(git(&a, args), git(&b, args), "{args:?}");
    }
    for key in [
        "remote.origin.url",
        "remote.origin.fetch",
        "branch.trunk.remote",
        "branch.trunk.merge",
    ] {
        assert_eq!(git(&a, &["config", key]), git(&b, &["config", key]));
    }
    for name in [
        "origin",
        "origin/trunk",
        "origin/topic/x",
        "origin/HEAD",
        "v1",
    ] {
        assert_eq!(mini(&a, &["rev-parse", name]), rev(&b, name));
    }
    assert_eq!(fs::read_link(a.join("link")).unwrap(), Path::new("run"));
    assert_ne!(
        fs::metadata(a.join("run")).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(mini(&a, &["status"]).is_empty());
    fsck(&a);
}

#[test]
fn fetch_preserves_local_work_and_handles_rewritten_tips() {
    let tmp = fixture();
    let r = tmp.path();
    mini(r, &["clone", "seed", "client"]);
    git(r, &["clone", "seed", "control"]);
    let seed = r.join("seed");
    let client = r.join("client");
    let control = r.join("control");
    fs::write(client.join("notes"), "staged").unwrap();
    git(&client, &["add", "notes"]);
    fs::write(client.join("notes"), "dirty").unwrap();
    fs::write(client.join("extra"), "mine").unwrap();
    let state = || {
        [
            ".git/HEAD",
            ".git/index",
            ".git/refs/heads/trunk",
            "notes",
            "extra",
        ]
        .map(|p| fs::read(client.join(p)).unwrap())
    };
    let before = state();
    commit(&seed, "third");
    git(&seed, &["branch", "new"]);
    for i in 0..3 {
        if i == 2 {
            git(&seed, &["reset", "--hard", "HEAD~2"]);
        }
        mini(&client, &["fetch", "origin"]);
        assert_eq!(state(), before);
        git(&control, &["fetch", "origin"]);
        assert_eq!(git(&client, &["show-ref"]), git(&control, &["show-ref"]));
        assert_eq!(
            mini(&client, &["rev-parse", "FETCH_HEAD"]),
            rev(&seed, "HEAD")
        );
        assert_eq!(
            fs::read(client.join(".git/FETCH_HEAD")).unwrap(),
            fs::read(control.join(".git/FETCH_HEAD")).unwrap()
        );
    }
    fsck(&client);
}

#[test]
fn push_and_fetch_between_clones_reject_stale_push() {
    let tmp = fixture();
    let r = tmp.path();
    for name in ["alice", "bob"] {
        mini(r, &["clone", "origin.git", name]);
    }
    let alice = r.join("alice");
    let bob = r.join("bob");
    let bare = r.join("origin.git");
    let push = ["push", "origin", "trunk"];
    commit(&alice, "alice");
    mini(&alice, &push);
    mini(&alice, &push);
    let winner = rev(&alice, "HEAD");
    assert_eq!(rev(&alice, "origin/trunk"), winner);
    assert_eq!(rev(&bare, "trunk"), winner);
    let old = rev(&bob, "HEAD");
    commit(&bob, "bob");
    assert!(reject(&bob, &push).contains("non-fast-forward"));
    assert_eq!(rev(&bare, "trunk"), winner);
    assert_eq!(rev(&bob, "origin/trunk"), old);
    mini(&bob, &["fetch", "origin"]);
    assert_eq!(rev(&bob, "origin/trunk"), winner);
    assert_eq!(fs::read(bob.join("notes")).unwrap(), b"bob");
    mini(&bob, &["branch", "save/bob"]);
    mini(&bob, &["push", "origin", "save/bob"]);
    assert_eq!(rev(&bare, "save/bob"), rev(&bob, "HEAD"));
    for path in [&bare, &alice, &bob] {
        fsck(path);
    }
}

#[test]
fn packed_branch_removal_respects_loose_overrides_and_peeled_tags() {
    let tmp = fixture();
    let seed = tmp.path().join("seed");
    git(&seed, &["branch", "obsolete"]);
    git(&seed, &["pack-refs", "--all"]);
    git(&seed, &["branch", "-f", "topic/x", "trunk"]);
    assert_eq!(mini(&seed, &["branch"]), git(&seed, &["branch"]));
    mini(&seed, &["branch", "-m", "topic/x", "feature"]);
    assert_eq!(rev(&seed, "feature"), rev(&seed, "trunk"));
    mini(&seed, &["branch", "-d", "obsolete"]);
    for name in ["obsolete", "topic/x"] {
        reject(&seed, &["rev-parse", name]);
        assert!(
            !command(&seed, "git")
                .args(["show-ref", "--verify", &format!("refs/heads/{name}")])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert_eq!(rev(&seed, "v1^{}"), rev(&seed, "trunk~1"));
    mini(&seed, &["repack", "-a"]);
    fsck(&seed);
}

#[test]
fn empty_detached_and_non_bare_destinations() {
    let tmp = tempdir().unwrap();
    let r = tmp.path();
    git(r, &["init", "-b", "primary", "seed"]);
    mini(r, &["clone", "seed", "empty"]);
    let empty = r.join("empty");
    assert_eq!(
        git(&empty, &["symbolic-ref", "HEAD"]),
        b"refs/heads/primary\n"
    );
    commit(&empty, "first");
    reject(&empty, &["push", "origin", "primary"]);
    git(&empty, &["branch", "other"]);
    mini(&empty, &["push", "origin", "other"]);
    let seed = r.join("seed");
    assert_eq!(rev(&seed, "other"), rev(&empty, "HEAD"));
    git(&seed, &["checkout", "--detach", "other"]);
    commit(&seed, "detached");
    mini(r, &["clone", "seed", "detached"]);
    let detached = r.join("detached");
    assert_eq!(rev(&detached, "HEAD"), rev(&seed, "HEAD"));
    assert_eq!(git(&detached, &["branch", "--show-current"]), b"");
    assert!(mini(&detached, &["status"]).is_empty());
    fsck(&detached);
}

#[test]
fn failed_clone_cleans_only_its_own_files() {
    let tmp = fixture();
    let r = tmp.path();
    let out = r.join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("mine"), "keep").unwrap();
    reject(r, &["clone", "seed", "out"]);
    assert_eq!(fs::read(out.join("mine")).unwrap(), b"keep");
    fs::remove_file(out.join("mine")).unwrap();
    for src in [
        "https://example.invalid/repo",
        "seed/.git/objects",
        "missing",
    ] {
        reject(r, &["clone", src, "missing-target"]);
        assert!(!r.join("missing-target").exists());
    }
    let packed = r.join("origin.git/packed-refs");
    fs::write(
        packed,
        format!("{} refs/heads/../../escape\n", "a".repeat(40)),
    )
    .unwrap();
    reject(r, &["clone", "origin.git", "out"]);
    assert_eq!(fs::read_dir(out).unwrap().count(), 0);
    assert!(!r.join("escape").exists());
    symlink("seed", r.join("alias")).unwrap();
    reject(r, &["clone", "seed", "alias"]);
}

#[test]
fn missing_dependency_leaves_refs_and_fetch_head_intact() {
    let tmp = fixture();
    let r = tmp.path();
    let seed = r.join("seed");
    mini(r, &["clone", "seed", "client"]);
    let client = r.join("client");
    mini(&client, &["fetch", "origin"]);
    let old = rev(&client, "origin/trunk");
    let log = client.join(".git/FETCH_HEAD");
    let before = fs::read(&log).unwrap();
    commit(&seed, "lost");
    let blob = String::from_utf8(rev(&seed, "HEAD:notes")).unwrap();
    let id = blob.trim();
    let path = seed.join(".git/objects").join(&id[..2]).join(&id[2..]);
    let data = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    reject(&client, &["fetch", "origin"]);
    assert_eq!(rev(&client, "origin/trunk"), old);
    assert_eq!(fs::read(&log).unwrap(), before);
    reject(r, &["clone", "seed", "broken"]);
    assert!(!r.join("broken").exists());
    fs::write(&path, data).unwrap();
    mini(&client, &["fetch", "origin"]);
    assert_eq!(rev(&client, "origin/trunk"), rev(&seed, "HEAD"));
    fsck(&client);
}

#[test]
fn locks_block_ref_publication_and_tracking_failure_is_distinct() {
    let tmp = fixture();
    let r = tmp.path();
    mini(r, &["clone", "origin.git", "client"]);
    let c = r.join("client");
    let bare = r.join("origin.git");
    let old = rev(&bare, "trunk");
    commit(&c, "local");
    let remote_lock = bare.join("refs/heads/trunk.lock");
    fs::write(&remote_lock, "busy").unwrap();
    let push = ["push", "origin", "trunk"];
    reject(&c, &push);
    assert_eq!(old, rev(&bare, "trunk"));
    fs::remove_file(remote_lock).unwrap();
    let lock = c.join(".git/refs/remotes/origin/trunk.lock");
    fs::write(&lock, "busy").unwrap();
    assert!(reject(&c, &push).contains("push succeeded"));
    assert_eq!(rev(&c, "HEAD"), rev(&bare, "trunk"));
    assert_eq!(old, rev(&c, "origin/trunk"));
    git(&bare, &["branch", "aaa"]);
    reject(&c, &["fetch", "origin"]);
    assert!(!c.join(".git/FETCH_HEAD").exists());
    assert!(!c.join(".git/refs/remotes/origin/aaa").exists());
    fs::remove_file(lock).unwrap();
    mini(&c, &["fetch", "origin"]);
    assert_eq!(rev(&c, "origin/aaa"), rev(&bare, "aaa"));
    fsck(&bare);
    fsck(&c);
}

#[test]
fn unsafe_ref_targets_are_rejected() {
    let tmp = fixture();
    let r = tmp.path();
    let client = r.join("client");
    mini(r, &["clone", "origin.git", "client"]);
    let bare = r.join("origin.git");
    let external = r.join("outside");
    fs::create_dir(&external).unwrap();
    symlink(&external, bare.join("refs/heads/unsafe")).unwrap();
    git(&client, &["branch", "unsafe/topic"]);
    reject(&client, &["push", "origin", "unsafe/topic"]);
    assert_eq!(fs::read_dir(&external).unwrap().count(), 0);
    fs::remove_file(bare.join("refs/heads/unsafe")).unwrap();
    let before = rev(&client, "trunk");
    git(
        &client,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/heads/*",
        ],
    );
    reject(&client, &["fetch", "origin"]);
    assert_eq!(before, rev(&client, "trunk"));
}

#[test]
fn custom_remote_maps_branches_and_preserves_packed_name_boundaries() {
    let tmp = fixture();
    let r = tmp.path();
    let bare = r.join("origin.git");
    let client = r.join("local");
    git(r, &["init", "-b", "main", "local"]);
    git(&client, &["remote", "add", "upstream", "../origin.git"]);
    git(
        &client,
        &[
            "config",
            "remote.upstream.fetch",
            "+refs/heads/*:refs/remotes/upstream/team/*",
        ],
    );
    mini(&client, &["fetch", "upstream"]);
    assert_eq!(rev(&client, "upstream/team/trunk"), rev(&bare, "trunk"));
    git(&client, &["branch", "topic", "upstream/team/trunk"]);
    reject(&client, &["push", "upstream", "topic"]);
    assert!(!bare.join("refs/heads/topic").is_file());
    assert_eq!(rev(&bare, "topic/x"), rev(&client, "upstream/team/topic/x"));
    fsck(&bare);
}

#[test]
fn fetch_and_fast_forward_match_git_with_a_bare_remote() {
    let tmp = fixture();
    let r = tmp.path();
    mini(r, &["clone", "origin.git", "alice"]);
    mini(r, &["clone", "origin.git", "bob"]);
    git(r, &["clone", "origin.git", "control"]);
    let alice = r.join("alice");
    let bob = r.join("bob");
    let control = r.join("control");
    commit(&alice, "published");
    mini(&alice, &["push", "origin", "trunk"]);
    mini(&bob, &["fetch", "origin"]);
    git(&control, &["fetch", "origin"]);
    assert_eq!(
        fs::read(bob.join(".git/FETCH_HEAD")).unwrap(),
        fs::read(control.join(".git/FETCH_HEAD")).unwrap()
    );
    mini(&bob, &["merge", "origin/trunk"]);
    git(&control, &["merge", "--ff-only", "origin/trunk"]);
    for args in [
        &["show-ref", "--head"][..],
        &["ls-files", "--stage"],
        &["status", "--porcelain"],
    ] {
        assert_eq!(git(&bob, args), git(&control, args));
    }
    assert_eq!(fs::read(bob.join("notes")).unwrap(), b"published");
    fsck(&bob);
}
