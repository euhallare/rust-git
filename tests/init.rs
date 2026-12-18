//! Integration tests: run the real binary and compare against real `git`.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::tempdir;

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mini-git"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

#[test]
fn init_creates_expected_layout() {
    let tmp = tempdir().unwrap();
    assert!(mini_git(&["init"], tmp.path()).status.success());

    let git = tmp.path().join(".git");
    for dir in [
        "objects",
        "objects/info",
        "objects/pack",
        "refs/heads",
        "refs/tags",
    ] {
        assert!(git.join(dir).is_dir(), "missing directory: {dir}");
    }
    assert_eq!(
        fs::read_to_string(git.join("HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
}

#[test]
fn init_is_idempotent_and_never_clobbers_head() {
    let tmp = tempdir().unwrap();
    mini_git(&["init"], tmp.path());

    let head = tmp.path().join(".git/HEAD");
    fs::write(&head, "ref: refs/heads/dev\n").unwrap();

    let out = mini_git(&["init"], tmp.path());
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("Reinitialized existing"));
    assert_eq!(fs::read_to_string(&head).unwrap(), "ref: refs/heads/dev\n");
}

#[test]
fn init_creates_missing_target_directory() {
    let tmp = tempdir().unwrap();
    assert!(
        mini_git(&["init", "nested/project"], tmp.path())
            .status
            .success()
    );
    assert!(tmp.path().join("nested/project/.git/HEAD").is_file());
}

#[test]
fn real_git_accepts_our_repository() {
    let tmp = tempdir().unwrap();
    mini_git(&["init"], tmp.path());

    let git_dir = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(git_dir.status.success(), "git rejected our repo");
    assert_eq!(String::from_utf8_lossy(&git_dir.stdout).trim(), ".git");

    let head = Command::new("git")
        .args(["symbolic-ref", "HEAD"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        "refs/heads/main"
    );
}
