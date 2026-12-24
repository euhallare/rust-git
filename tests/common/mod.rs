//! Shared disposable fixtures for commands that edit the index or worktree.
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use tempfile::{TempDir, tempdir};

pub const MINI: &str = env!("CARGO_BIN_EXE_mini-git");

pub fn command(root: &Path, bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    // Background maintenance can remove objects/maintenance.lock while
    // copy() is taking a snapshot of the fixture for comparison.
    if bin == "git" {
        cmd.args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
    }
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

pub fn run(root: &Path, bin: &str, args: &[&str]) -> Vec<u8> {
    let out = command(root, bin).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    out.stdout
}

pub fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    run(root, "git", args)
}

pub fn copy(root: &Path) -> TempDir {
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

pub fn compare(a: &Path, b: &Path) {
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

pub fn compare_command(root: &Path, args: &[&str]) {
    let other = copy(root);
    git(other.path(), args);
    run(root, MINI, args);
    compare(root, other.path());
}

pub fn refused(root: &Path, args: &[&str]) {
    let before = copy(root);
    let out = command(root, MINI).args(args).output().unwrap();
    assert!(
        !out.status.success() && out.status.code().is_some(),
        "{args:?}: {out:?}"
    );
    same_files(root, before.path(), true);
}

pub fn repo() -> TempDir {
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
