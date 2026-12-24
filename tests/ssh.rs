//! Substitute only the ssh executable. Git serves the actual v0 protocol.
#[allow(dead_code)]
mod common;
use common::{MINI, command, git};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use tempfile::{TempDir, tempdir};

fn script(file: &Path, body: &str) {
    fs::write(file, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture() -> TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    script(
        &root.join("ssh"),
        r#"
        test "$1" = -T
        test "$2" = -oBatchMode=yes
        test "$3" = -oStrictHostKeyChecking=yes
        test "$4" = --
        test "$5" = mg-test
        test "$#" = 6
        exec /bin/sh -c "$6"
    "#,
    );
    git(root, &["init", "-b", "trunk", "seed"]);
    let seed = root.join("seed");
    commit(&seed, "first");
    git(&seed, &["tag", "-a", "v1", "-m", "release"]);
    git(&seed, &["branch", "feature/test"]);
    commit(&seed, "second");
    git(root, &["clone", "--bare", "seed", "origin.git"]);
    git(&root.join("origin.git"), &["repack", "-ad"]);
    tmp
}

fn commit(dir: &Path, msg: &str) {
    fs::write(
        dir.join("notes"),
        format!("{}{msg}\n", "common text\n".repeat(500)),
    )
    .unwrap();
    git(dir, &["add", "notes"]);
    git(dir, &["commit", "-m", msg]);
}

fn url(root: &Path) -> String {
    format!("ssh://mg-test{}/origin.git", root.display())
}

fn client(root: &Path, dir: &str, args: &[&str]) -> Command {
    let mut cmd = command(&root.join(dir), MINI);
    cmd.env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .args(args);
    cmd
}

fn ok(root: &Path, dir: &str, args: &[&str]) {
    let out = client(root, dir, args).output().unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
}

fn reject(root: &Path, dir: &str, args: &[&str]) -> String {
    let out = client(root, dir, args).output().unwrap();
    assert!(
        !out.status.success() && out.status.code() != Some(101),
        "{args:?} {out:?}"
    );
    String::from_utf8(out.stderr).unwrap()
}

fn rev(dir: &Path, name: &str) -> Vec<u8> {
    git(dir, &["rev-parse", name])
}

#[test]
fn clone_and_fetch_match_git_and_preserve_local_work() {
    let tmp = fixture();
    let root = tmp.path();
    let a = root.join("alice");
    let b = root.join("control");
    let bare = root.join("origin.git");
    ok(root, "", &["clone", &url(root), "alice"]);
    git(root, &["clone", "origin.git", "control"]);
    for args in [
        &["show-ref", "--head", "--dereference"][..],
        &["ls-files", "--stage"],
        &["symbolic-ref", "HEAD"],
        &["rev-parse", "@{upstream}"],
    ] {
        assert_eq!(git(&a, args), git(&b, args));
    }
    assert_eq!(
        git(&a, &["remote", "get-url", "origin"]),
        format!("{}\n", url(root)).as_bytes()
    );
    fs::write(a.join("notes"), "staged").unwrap();
    git(&a, &["add", "notes"]);
    fs::write(a.join("notes"), "unstaged").unwrap();
    fs::write(a.join("extra"), "untracked").unwrap();
    let state = || {
        [
            ".git/HEAD",
            ".git/refs/heads/trunk",
            ".git/index",
            "notes",
            "extra",
        ]
        .map(|file| fs::read(a.join(file)).unwrap())
    };
    let original = state();
    commit(&b, "third");
    git(&b, &["push", "origin", "trunk"]);
    for _ in 0..2 {
        ok(root, "alice", &["fetch"]);
        assert_eq!(rev(&a, "origin/trunk"), rev(&bare, "trunk"));
        assert_eq!(rev(&a, "FETCH_HEAD"), rev(&bare, "trunk"));
    }
    git(&bare, &["update-ref", "refs/heads/trunk", "trunk~2"]);
    ok(root, "alice", &["fetch", "origin"]);
    assert_eq!(rev(&a, "origin/trunk"), rev(&bare, "trunk"));
    assert_eq!(state(), original);
    git(&a, &["fsck", "--strict"]);
}

#[test]
fn pushes_check_old_tip_hook_status_and_tracking() {
    let tmp = fixture();
    let root = tmp.path();
    let bare = root.join("origin.git");
    let a = root.join("alice");
    let b = root.join("bob");
    let push = ["push", "origin", "trunk"];
    for who in ["alice", "bob"] {
        ok(root, "", &["clone", &url(root), who]);
        commit(&root.join(who), who);
    }
    ok(root, "alice", &push);
    ok(root, "alice", &push);
    assert_eq!(rev(&a, "origin/trunk"), rev(&bare, "trunk"));
    assert!(reject(root, "bob", &push).contains("fetch first"));
    ok(root, "bob", &["fetch"]);
    assert!(reject(root, "bob", &push).contains("non-fast-forward"));
    assert_eq!(rev(&b, "origin/trunk"), rev(&a, "HEAD"));
    git(&a, &["branch", "new"]);
    ok(root, "alice", &["push", "origin", "new"]);
    assert_eq!(rev(&bare, "new"), rev(&a, "HEAD"));
    commit(&a, "reject me");
    script(&bare.join("hooks/pre-receive"), "echo PRIVATE >&2; exit 1");
    let error = reject(root, "alice", &push);
    assert!(
        error.contains("rejected") && !error.contains("PRIVATE"),
        "{error}"
    );
    assert_eq!(rev(&bare, "trunk"), rev(&a, "HEAD^"));
    assert_eq!(rev(&a, "origin/trunk"), rev(&bare, "trunk"));
    git(&bare, &["fsck", "--strict"]);
}

#[test]
fn empty_repository_accepts_initial_push() {
    let tmp = fixture();
    let root = tmp.path();
    git(root, &["init", "--bare", "-b", "main", "empty.git"]);
    let url = format!("ssh://mg-test{}/empty.git", root.display());
    ok(root, "", &["clone", &url, "alice"]);
    let a = root.join("alice");
    commit(&a, "initial");
    ok(root, "alice", &["push", "origin", "main"]);
    assert_eq!(rev(&root.join("empty.git"), "HEAD"), rev(&a, "HEAD"));
}

#[test]
fn unsafe_urls_are_rejected_before_ssh_and_paths_are_quoted() {
    let tmp = fixture();
    let root = tmp.path();
    let path = root.join("a 'quoted' ; folder.git");
    fs::rename(root.join("origin.git"), &path).unwrap();
    ok(
        root,
        "",
        &[
            "clone",
            &format!("ssh://mg-test{}", path.display()),
            "quoted",
        ],
    );
    script(&root.join("ssh"), "touch invoked; exit 1");
    for url in [
        "ssh://user:PRIVATE@host/repo",
        "ssh://user@host/repo",
        "ssh://-oProxyCommand=x/repo",
        "ssh://mg-test/path\nline",
        "ssh://mg-test/repo?token=PRIVATE",
        "ssh://mg-test",
    ] {
        assert!(!reject(root, "", &["clone", url, "bad"]).contains("PRIVATE"));
        assert!(!root.join("bad").exists());
        assert!(!root.join("invoked").exists());
    }
}

fn packet(s: &str) -> String {
    format!("{:04x}{s}\n", s.len() + 5)
}

#[test]
fn malformed_responses_never_publish_a_ref() {
    let tmp = fixture();
    let root = tmp.path();
    ok(root, "", &["clone", &url(root), "alice"]);
    let a = root.join("alice");
    let original = rev(&a, "origin/trunk");
    let fetch = a.join(".git/FETCH_HEAD");
    fs::write(&fetch, "old").unwrap();
    let id = "1".repeat(40);
    let tip = format!("{id} refs/heads/trunk");
    for bad in [
        "0003".to_owned(),
        "ffff".to_owned(),
        "0009abc".to_owned(),
        packet("ERR PRIVATE"),
        packet(&format!("{tip}\0object-format=sha256")).replace('\0', "\\000"),
        packet(&format!("{id} refs/heads/../bad")),
    ] {
        script(&root.join("ssh"), &format!("printf '{bad}0000'"));
        assert!(!reject(root, "alice", &["fetch"]).contains("PRIVATE"));
        assert_eq!(rev(&a, "origin/trunk"), original);
        assert_eq!(fs::read(&fetch).unwrap(), b"old");
    }
    script(
        &root.join("ssh"),
        &format!(
            "printf '{}0000'\ncat >/dev/null\nprintf '0008NAK\\nPACK1234567890123456789012345678'",
            packet(&tip)
        ),
    );
    assert!(reject(root, "alice", &["fetch"]).contains("checksum"));
    assert_eq!(rev(&a, "origin/trunk"), original);
    assert_eq!(fs::read(&fetch).unwrap(), b"old");
    reject(root, "", &["clone", &url(root), "incomplete"]);
    assert!(!root.join("incomplete").exists());
}

#[test]
fn missing_confirmation_leaves_tracking_untouched() {
    let tmp = fixture();
    let root = tmp.path();
    ok(root, "", &["clone", &url(root), "alice"]);
    let a = root.join("alice");
    let old = rev(&a, "HEAD");
    commit(&a, "pending");
    let tip = String::from_utf8(old.clone()).unwrap();
    let ad =
        packet(&format!("{} refs/heads/trunk\0report-status", tip.trim())).replace('\0', "\\000");
    for status in [
        String::new(),
        packet("unpack ok"),
        format!(
            "{}{}0000",
            packet("unpack ok"),
            packet("ok refs/heads/wrong")
        ),
    ] {
        script(
            &root.join("ssh"),
            &format!("printf '{ad}0000'\ncat >/dev/null\nprintf '{status}'"),
        );
        let err = reject(root, "alice", &["push", "origin", "trunk"]);
        assert!(err.contains("outcome unknown"), "{err}");
        assert_eq!(rev(&a, "origin/trunk"), old);
    }
}
