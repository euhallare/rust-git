//! Differential tests for `add`, index-based `commit`, and `checkout`,
//! checked against the real `git` CLI.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const DATE: &str = "1700000000 +0000";
const LATER: &str = "1700003600 +0000";

/// Fixed identity and clock so commit ids are reproducible.
fn with_identity<'a>(cmd: &'a mut Command, date: &str) -> &'a mut Command {
    cmd.env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_NAME", "Grace Hopper")
        .env("GIT_COMMITTER_EMAIL", "grace@example.com")
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
}

fn mini_git_at(args: &[&str], cwd: &Path, date: &str) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mini-git"));
    cmd.args(args).current_dir(cwd);
    with_identity(&mut cmd, date).output().unwrap()
}

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    mini_git_at(args, cwd, DATE)
}

fn git_at(args: &[&str], cwd: &Path, date: &str) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    with_identity(&mut cmd, date).output().unwrap()
}

fn git(args: &[&str], cwd: &Path) -> Output {
    git_at(args, cwd, DATE)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Asserts success and returns trimmed stdout.
fn ok_stdout(out: &Output) -> String {
    assert!(out.status.success(), "command failed: {}", stderr(out));
    stdout(out).trim().to_owned()
}

/// A repository created by mini-git.
fn new_repo() -> TempDir {
    let tmp = tempdir().unwrap();
    ok_stdout(&mini_git(&["init"], tmp.path()));
    tmp
}

/// A repository created by real git.
fn git_repo() -> TempDir {
    let tmp = tempdir().unwrap();
    ok_stdout(&git(&["init", "-b", "main"], tmp.path()));
    tmp
}

fn put(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Nesting, a space in a name, an executable and a symlink.
fn fixture(root: &Path) {
    put(root, "README.md", b"# demo\n");
    put(root, "a.txt", b"dot\n");
    put(root, "src/main.rs", b"fn main() {}\n");
    put(root, "src/util/mod.rs", b"// util\n");
    put(root, "with space.txt", b"spaced\n");
    put(root, "bin/run.sh", b"#!/bin/sh\necho hi\n");
    fs::set_permissions(root.join("bin/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("README.md", root.join("link")).unwrap();
}

/// Stages everything and commits with mini-git; returns the new HEAD id.
fn commit_all(root: &Path, message: &str, date: &str) -> String {
    ok_stdout(&mini_git_at(&["add", "."], root, date));
    ok_stdout(&mini_git_at(&["commit", "-m", message], root, date));
    ok_stdout(&git_at(&["rev-parse", "HEAD"], root, date))
}

/// Paths in the index, as real git reads them.
fn ls_files(root: &Path) -> Vec<String> {
    ok_stdout(&git(&["ls-files"], root))
        .lines()
        .map(str::to_owned)
        .collect()
}

fn assert_status_clean(root: &Path) {
    let status = git(&["status", "--porcelain"], root);
    assert!(status.status.success(), "{}", stderr(&status));
    assert!(
        stdout(&status).is_empty(),
        "working tree not clean:\n{}",
        stdout(&status)
    );
}

#[test]
fn add_produces_the_same_index_as_git() {
    let ours = new_repo();
    let theirs = git_repo();
    fixture(ours.path());
    fixture(theirs.path());

    ok_stdout(&mini_git(&["add", "."], ours.path()));
    ok_stdout(&git(&["add", "-A"], theirs.path()));

    let our_entries = ok_stdout(&git(&["ls-files", "--stage"], ours.path()));
    let their_entries = ok_stdout(&git(&["ls-files", "--stage"], theirs.path()));
    assert_eq!(our_entries, their_entries);

    // Ours first: real git rewrites the index when it writes a tree.
    let tree = ok_stdout(&mini_git(&["write-tree"], ours.path()));
    assert_eq!(tree, ok_stdout(&git(&["write-tree"], theirs.path())));
    assert_eq!(tree, ok_stdout(&git(&["write-tree"], ours.path())));

    // Unborn HEAD: everything shows as "A " (staged), nothing modified or untracked.
    let status = git(&["status", "--porcelain"], ours.path());
    assert!(!stdout(&status).is_empty());
    for line in stdout(&status).lines() {
        assert!(line.starts_with("A "), "unexpected status line: {line:?}");
    }

    let fsck = git(&["fsck", "--strict"], ours.path());
    assert!(fsck.status.success(), "fsck failed: {}", stderr(&fsck));
}

#[test]
fn we_read_and_extend_an_index_written_by_git() {
    let repo = new_repo();
    let root = repo.path();
    fixture(root);
    ok_stdout(&git(&["add", "-A"], root));
    // write-tree makes git store its tree-cache extension in the index.
    let expected = ok_stdout(&git(&["write-tree"], root));
    assert_eq!(ok_stdout(&mini_git(&["write-tree"], root)), expected);

    put(root, "new.txt", b"new\n");
    ok_stdout(&mini_git(&["add", "new.txt"], root));

    let files = ls_files(root);
    assert_eq!(files.len(), 8);
    assert!(files.iter().any(|f| f == "new.txt"));
    assert!(files.iter().any(|f| f == "README.md"));
    assert!(git(&["status", "--porcelain"], root).status.success());
}

#[test]
fn add_accepts_files_directories_and_relative_paths() {
    let repo = new_repo();
    let root = repo.path();
    fixture(root);

    ok_stdout(&mini_git(&["add", "src"], root));
    assert_eq!(ls_files(root), ["src/main.rs", "src/util/mod.rs"]);

    ok_stdout(&mini_git(&["add", "../README.md"], &root.join("src")));
    assert_eq!(
        ls_files(root),
        ["README.md", "src/main.rs", "src/util/mod.rs"]
    );
}

#[test]
fn add_stages_deletions_and_file_directory_swaps() {
    let repo = new_repo();
    let root = repo.path();
    fixture(root);
    ok_stdout(&mini_git(&["add", "."], root));

    fs::remove_file(root.join("a.txt")).unwrap();
    ok_stdout(&mini_git(&["add", "a.txt"], root));
    assert!(!ls_files(root).iter().any(|f| f == "a.txt"));

    fs::remove_dir_all(root.join("src")).unwrap();
    ok_stdout(&mini_git(&["add", "."], root));
    assert!(!ls_files(root).iter().any(|f| f.starts_with("src/")));

    fs::remove_file(root.join("with space.txt")).unwrap();
    put(root, "with space.txt/inner.txt", b"now a directory\n");
    ok_stdout(&mini_git(&["add", "."], root));
    let files = ls_files(root);
    assert!(files.iter().any(|f| f == "with space.txt/inner.txt"));
    assert!(!files.iter().any(|f| f == "with space.txt"));

    // Git can turn this index into a tree, so it is internally consistent.
    ok_stdout(&git(&["write-tree"], root));
}

#[test]
fn add_rejects_bad_paths_without_touching_the_index() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"x\n");

    for (arg, expected) in [
        ("missing.txt", "did not match"),
        ("..", "outside the repository"),
        (".git", "outside the repository"),
    ] {
        let out = mini_git(&["add", arg], root);
        assert!(!out.status.success(), "{arg} was accepted");
        assert!(stderr(&out).contains(expected), "{arg}: {}", stderr(&out));
    }
    assert!(!root.join(".git/index").exists());
}

#[test]
fn commit_takes_only_what_was_staged_and_matches_git() {
    let ours = new_repo();
    let theirs = git_repo();
    for root in [ours.path(), theirs.path()] {
        put(root, "a.txt", b"one\n");
        put(root, "b.txt", b"two\n");
    }

    ok_stdout(&mini_git(&["add", "a.txt"], ours.path()));
    ok_stdout(&mini_git(&["commit", "-m", "only a"], ours.path()));
    ok_stdout(&git(&["add", "a.txt"], theirs.path()));
    ok_stdout(&git(&["commit", "-q", "-m", "only a"], theirs.path()));

    let head = ok_stdout(&git(&["rev-parse", "HEAD"], ours.path()));
    assert_eq!(head, ok_stdout(&git(&["rev-parse", "HEAD"], theirs.path())));
    assert_eq!(
        ok_stdout(&git(&["ls-tree", "-r", "--name-only", "HEAD"], ours.path())),
        "a.txt"
    );
    assert_eq!(
        stdout(&git(&["status", "--porcelain"], ours.path())),
        "?? b.txt\n"
    );

    // Second round: stage b.txt, but leave a fresh edit to a.txt unstaged.
    for root in [ours.path(), theirs.path()] {
        put(root, "a.txt", b"three\n");
    }
    ok_stdout(&mini_git(&["add", "b.txt"], ours.path()));
    ok_stdout(&mini_git(&["commit", "-m", "add b"], ours.path()));
    ok_stdout(&git(&["add", "b.txt"], theirs.path()));
    ok_stdout(&git(&["commit", "-q", "-m", "add b"], theirs.path()));

    assert_eq!(
        ok_stdout(&git(&["rev-parse", "HEAD"], ours.path())),
        ok_stdout(&git(&["rev-parse", "HEAD"], theirs.path()))
    );
    assert_eq!(
        stdout(&git(&["status", "--porcelain"], ours.path())),
        " M a.txt\n"
    );
}

#[test]
fn checkout_restores_an_older_snapshot_exactly() {
    let repo = new_repo();
    let root = repo.path();
    fixture(root);
    let first = commit_all(root, "one", DATE);

    put(root, "README.md", b"# changed\n");
    fs::remove_file(root.join("a.txt")).unwrap();
    fs::remove_dir_all(root.join("src/util")).unwrap();
    put(root, "extra/new.txt", b"new\n");
    fs::set_permissions(root.join("bin/run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    let second = commit_all(root, "two", LATER);
    assert_ne!(first, second);

    let out = mini_git(&["checkout", &first], root);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("HEAD is now at"), "{}", stdout(&out));

    assert_eq!(fs::read(root.join("README.md")).unwrap(), b"# demo\n");
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"dot\n");
    assert!(root.join("src/util/mod.rs").is_file());
    assert!(
        !root.join("extra").exists(),
        "empty directory was left behind"
    );
    let mode = fs::metadata(root.join("bin/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "executable bit was not restored");
    assert_eq!(
        fs::read_link(root.join("link")).unwrap(),
        Path::new("README.md")
    );

    assert_eq!(ok_stdout(&git(&["rev-parse", "HEAD"], root)), first);
    assert!(
        !git(&["symbolic-ref", "-q", "HEAD"], root).status.success(),
        "HEAD should be detached"
    );
    assert_status_clean(root);
    let fsck = git(&["fsck", "--strict"], root);
    assert!(fsck.status.success(), "fsck failed: {}", stderr(&fsck));
}

#[test]
fn checkout_moves_between_branches() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"one\n");
    commit_all(root, "one", DATE);

    let out = mini_git(&["checkout", "-b", "feature"], root);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Switched to a new branch 'feature'"));
    assert_eq!(
        ok_stdout(&git(&["symbolic-ref", "HEAD"], root)),
        "refs/heads/feature"
    );

    put(root, "a.txt", b"two\n");
    put(root, "b.txt", b"extra\n");
    let feature_tip = commit_all(root, "two", LATER);
    assert_ne!(ok_stdout(&git(&["rev-parse", "main"], root)), feature_tip);

    let back = mini_git(&["checkout", "main"], root);
    assert!(back.status.success(), "{}", stderr(&back));
    assert!(stdout(&back).contains("Switched to branch 'main'"));
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"one\n");
    assert!(!root.join("b.txt").exists());
    assert_eq!(
        ok_stdout(&git(&["symbolic-ref", "HEAD"], root)),
        "refs/heads/main"
    );
    assert_status_clean(root);

    ok_stdout(&mini_git(&["checkout", "feature"], root));
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"two\n");
    assert!(root.join("b.txt").is_file());
    assert_eq!(ok_stdout(&git(&["rev-parse", "HEAD"], root)), feature_tip);
    assert_status_clean(root);
}

#[test]
fn checkout_refuses_to_overwrite_local_changes() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"one\n");
    let first = commit_all(root, "one", DATE);
    put(root, "a.txt", b"two\n");
    let second = commit_all(root, "two", LATER);

    fs::write(root.join("a.txt"), b"local edit\n").unwrap();
    let out = mini_git(&["checkout", &first], root);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("overwritten"), "{}", stderr(&out));
    assert!(stderr(&out).contains("a.txt"), "{}", stderr(&out));

    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"local edit\n");
    assert_eq!(ok_stdout(&git(&["rev-parse", "HEAD"], root)), second);
}

#[test]
fn checkout_refuses_to_clobber_untracked_files() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"one\n");
    put(root, "b.txt", b"tracked\n");
    let first = commit_all(root, "one", DATE);
    fs::remove_file(root.join("b.txt")).unwrap();
    commit_all(root, "drop b", LATER);

    put(root, "b.txt", b"my untracked notes\n");
    let out = mini_git(&["checkout", &first], root);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("b.txt"), "{}", stderr(&out));
    assert_eq!(
        fs::read(root.join("b.txt")).unwrap(),
        b"my untracked notes\n"
    );
}

#[test]
fn checkout_rejects_unknown_targets_and_bad_branch_names() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"one\n");
    commit_all(root, "one", DATE);

    let unknown = mini_git(&["checkout", "nope"], root);
    assert!(!unknown.status.success());
    assert!(stderr(&unknown).contains("unknown branch or commit"));

    let bad_name = mini_git(&["checkout", "-b", "bad name"], root);
    assert!(!bad_name.status.success());
    assert!(stderr(&bad_name).contains("invalid branch name"));

    let exists = mini_git(&["checkout", "-b", "main"], root);
    assert!(!exists.status.success());
    assert!(stderr(&exists).contains("already exists"));
}

#[test]
fn checkout_works_on_a_repository_created_by_real_git() {
    let repo = git_repo();
    let root = repo.path();
    put(root, "a.txt", b"one\n");
    ok_stdout(&git(&["add", "-A"], root));
    ok_stdout(&git(&["commit", "-q", "-m", "one"], root));
    let first = ok_stdout(&git(&["rev-parse", "HEAD"], root));

    put(root, "a.txt", b"two\n");
    put(root, "dir/b.txt", b"b\n");
    ok_stdout(&git(&["add", "-A"], root));
    ok_stdout(&git(&["commit", "-q", "-m", "two"], root));

    // Git's index here carries its tree-cache extension; we must cope with it.
    let out = mini_git(&["checkout", &first], root);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"one\n");
    assert!(!root.join("dir").exists());
    assert_eq!(ok_stdout(&git(&["rev-parse", "HEAD"], root)), first);
    assert_status_clean(root);

    let back = mini_git(&["checkout", "main"], root);
    assert!(back.status.success(), "{}", stderr(&back));
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"two\n");
    assert!(root.join("dir/b.txt").is_file());
    assert_eq!(
        ok_stdout(&git(&["symbolic-ref", "HEAD"], root)),
        "refs/heads/main"
    );
    assert_status_clean(root);
}

#[test]
fn checkout_swaps_a_file_and_a_directory_of_the_same_name() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "x", b"I am a file\n");
    put(root, "keep.txt", b"keep\n");
    let file_commit = commit_all(root, "x is a file", DATE);

    fs::remove_file(root.join("x")).unwrap();
    put(root, "x/inner.txt", b"I am inside a directory\n");
    commit_all(root, "x is a directory", LATER);

    // directory -> file
    let out = mini_git(&["checkout", &file_commit], root);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(root.join("x")).unwrap(), b"I am a file\n");
    assert_status_clean(root);

    // file -> directory
    let back = mini_git(&["checkout", "main"], root);
    assert!(back.status.success(), "{}", stderr(&back));
    assert!(root.join("x").is_dir());
    assert_eq!(
        fs::read(root.join("x/inner.txt")).unwrap(),
        b"I am inside a directory\n"
    );
    assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"keep\n");
    assert_status_clean(root);
    let fsck = git(&["fsck", "--strict"], root);
    assert!(fsck.status.success(), "fsck failed: {}", stderr(&fsck));
}

#[test]
fn checkout_keeps_untracked_files_next_to_restored_ones() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "d/tracked.txt", b"t\n");
    let with_dir = commit_all(root, "with dir", DATE);
    fs::remove_dir_all(root.join("d")).unwrap();
    put(root, "other.txt", b"o\n");
    commit_all(root, "without dir", LATER);

    // Restoring d/tracked.txt must not disturb an untracked sibling.
    put(root, "d/untracked.txt", b"mine\n");
    let out = mini_git(&["checkout", &with_dir], root);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read(root.join("d/tracked.txt")).unwrap(), b"t\n");
    assert_eq!(fs::read(root.join("d/untracked.txt")).unwrap(), b"mine\n");
}
