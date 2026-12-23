//! Compare reset states in disposable repositories. Never call reset in the
//! source checkout or inherit credentials, Git overrides, or user config.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use tempfile::{TempDir, tempdir};

const MINI: &str = env!("CARGO_BIN_EXE_mini-git");

fn command(root: &Path, bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    for role in ["AUTHOR", "COMMITTER"] {
        for (key, value) in [
            ("NAME", "Test"),
            ("EMAIL", "test@example.org"),
            ("DATE", "1700000000 +0000"),
        ] {
            cmd.env(format!("GIT_{role}_{key}"), value);
        }
    }
    cmd
}

fn run(root: &Path, bin: &str, args: &[&str]) -> Vec<u8> {
    let out = command(root, bin).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    out.stdout
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    run(root, "git", args)
}

fn copy(root: &Path) -> TempDir {
    let dst = tempdir().unwrap();
    assert!(
        Command::new("cp")
            .arg("-a")
            .arg(root.join("."))
            .arg(dst.path())
            .status()
            .unwrap()
            .success()
    );
    dst
}

fn same_files(a: &Path, b: &Path, include_git: bool) {
    let mut diff = Command::new("diff");
    diff.args(["-r", "--no-dereference"]);
    if !include_git {
        diff.args(["-x", ".git"]);
    }
    let out = diff.arg(a).arg(b).output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

fn compare(a: &Path, b: &Path) {
    for file in [
        "HEAD",
        "ORIG_HEAD",
        "refs/heads/main",
        "MERGE_HEAD",
        "MERGE_MSG",
    ] {
        let read = |r: &Path| fs::read(r.join(".git").join(file)).ok();
        assert_eq!(read(a), read(b), "{file}");
    }
    for args in [&["ls-files", "--stage"], &["status", "--porcelain"]] {
        assert_eq!(git(a, args), git(b, args), "{args:?}");
    }
    same_files(a, b, false);
    git(a, &["fsck", "--strict"]);
}

fn compare_reset(root: &Path, args: &[&str]) {
    let other = copy(root);
    git(other.path(), args);
    run(root, MINI, args);
    compare(root, other.path());
}

fn refused(root: &Path, args: &[&str]) {
    let before = copy(root);
    let out = command(root, MINI).args(args).output().unwrap();
    assert!(
        !out.status.success() && out.status.code().is_some(),
        "{args:?}: {out:?}"
    );
    same_files(root, before.path(), true);
}

fn repo() -> TempDir {
    let dir = tempdir().unwrap();
    let r = dir.path();
    run(r, MINI, &["init"]);
    fs::create_dir(r.join("sub")).unwrap();
    for file in ["a", "sub/edit", "sub/delete", "exec"] {
        fs::write(r.join(file), "base\n").unwrap();
    }
    fs::set_permissions(r.join("exec"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("a", r.join("link")).unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "first"]);
    git(r, &["branch", "old"]);
    fs::write(r.join("a"), "second").unwrap();
    fs::write(r.join("new"), "second").unwrap();
    fs::remove_file(r.join("link")).unwrap();
    symlink("new", r.join("link")).unwrap();
    fs::set_permissions(r.join("exec"), fs::Permissions::from_mode(0o644)).unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "second"]);
    dir
}

fn dirty(r: &Path) {
    fs::write(r.join("a"), "staged").unwrap();
    fs::write(r.join("added"), "staged").unwrap();
    fs::write(r.join("sub/edit"), "staged").unwrap();
    fs::remove_file(r.join("sub/delete")).unwrap();
    git(r, &["add", "."]);
    fs::write(r.join("sub/edit"), "unstaged").unwrap();
    fs::remove_file(r.join("new")).unwrap();
    fs::write(r.join("untracked"), "mine").unwrap();
}

#[test]
fn reset_modes_compare_index_worktree_and_original_tip() {
    let dir = repo();
    dirty(dir.path());
    for mode in ["--soft", "--mixed", "--hard"] {
        for rev in ["HEAD", "HEAD~1"] {
            let case = copy(dir.path());
            let r = case.path();
            let before = git(r, &["rev-parse", "HEAD"]);
            compare_reset(r, &["reset", mode, rev]);
            assert_eq!(run(r, MINI, &["rev-parse", "ORIG_HEAD"]), before);
            if mode == "--hard" {
                assert_eq!(
                    fs::metadata(r.join("exec")).unwrap().permissions().mode() & 0o100 != 0,
                    rev == "HEAD~1"
                );
            }
        }
    }
    compare_reset(dir.path(), &["reset"]);
}

#[test]
fn branch_target_detached_head_and_orig_head_round_trip() {
    let dir = repo();
    let r = dir.path();
    compare_reset(r, &["reset", "--soft", "old"]);
    compare_reset(r, &["reset", "--hard", "ORIG_HEAD"]);
    git(r, &["checkout", "--detach"]);
    compare_reset(r, &["reset", "--hard", "old"]);
}

#[test]
fn unborn_default_reset_and_explicit_missing_revision() {
    for args in [
        &["reset"][..],
        &["reset", "--soft"],
        &["reset", "--hard"],
        &["reset", "--", "f"],
    ] {
        let dir = tempdir().unwrap();
        let r = dir.path();
        run(r, MINI, &["init"]);
        fs::write(r.join("f"), "new").unwrap();
        git(r, &["add", "."]);
        refused(r, &["reset", "HEAD"]);
        compare_reset(r, args);
    }
}

#[test]
fn path_resets_are_selective_and_accept_raw_names() {
    let dir = repo();
    let r = dir.path();
    dirty(r);
    fs::write(r.join("old"), "ambiguous").unwrap();
    git(r, &["add", "old"]);
    refused(r, &["reset", "old"]);
    compare_reset(r, &["reset", "--", "old"]);
    compare_reset(copy(r).path(), &["reset", "old", "--"]);
    compare_reset(r, &["reset", "HEAD", "a"]);
    compare_reset(r, &["reset", "HEAD~1", "--", "sub", "added"]);
    let raw = OsStr::from_bytes(b"bad-\xff");
    fs::write(r.join("sub").join(raw), "new").unwrap();
    git(r, &["add", "."]);
    let other = copy(r);
    for (bin, root) in [(MINI, r), ("git", other.path())] {
        let out = command(&root.join("sub"), bin)
            .args(["reset", "--", "edit"])
            .arg(raw)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    compare(r, other.path());
}

#[test]
fn file_directory_transitions_and_untracked_obstructions() {
    let dir = repo();
    let r = dir.path();
    fs::remove_file(r.join("a")).unwrap();
    fs::create_dir(r.join("a")).unwrap();
    fs::write(r.join("a/file"), "child").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "directory"]);
    fs::write(r.join("a/other"), "local").unwrap();
    refused(r, &["reset", "--hard", "HEAD~1"]);
    fs::remove_file(r.join("a/other")).unwrap();
    compare_reset(r, &["reset", "--hard", "HEAD~1"]);
    compare_reset(r, &["reset", "--hard", "ORIG_HEAD"]);
}

#[test]
fn preflight_protects_files_locks_and_external_symlinks() {
    let dir = repo();
    let r = dir.path();
    dirty(r);
    for args in [
        &["reset", "missing"][..],
        &["reset", "--hard", "--mixed"],
        &["reset", "--soft", "HEAD", "a"],
        &["reset", "--hard", "--", "a"],
        &["reset", "--", "../outside"],
        &["reset", "--", ".git/index"],
        &["reset", "bad~é"],
        &["reset", "HEAD~50"],
    ] {
        refused(r, args);
    }
    for name in ["index.lock", "ORIG_HEAD.lock", "refs/heads/main.lock"] {
        let lock = r.join(".git").join(name);
        fs::write(&lock, "held").unwrap();
        refused(r, &["reset", "--hard", "HEAD~1"]);
        fs::remove_file(lock).unwrap();
    }
    let external = tempdir().unwrap();
    fs::write(external.path().join("edit"), "outside").unwrap();
    fs::rename(r.join("sub"), r.join("saved")).unwrap();
    symlink(external.path(), r.join("sub")).unwrap();
    refused(r, &["reset", "--hard", "HEAD~1"]);
    assert_eq!(fs::read(external.path().join("edit")).unwrap(), b"outside");
}

#[test]
fn missing_blob_and_untracked_file_block_hard_reset_before_any_writes() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "unstaged").unwrap();
    git(r, &["rm", "--cached", "new"]);
    fs::write(r.join("new"), "untracked").unwrap();
    refused(r, &["reset", "--hard"]);
    git(r, &["add", "new"]);
    let oid = String::from_utf8(git(r, &["rev-parse", "HEAD:sub/edit"])).unwrap();
    let oid = oid.trim();
    fs::remove_file(r.join(".git/objects").join(&oid[..2]).join(&oid[2..])).unwrap();
    refused(r, &["reset", "--hard"]);
}
