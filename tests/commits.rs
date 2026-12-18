//! Differential tests for `commit` and `log` against the real `git` CLI.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const DEFAULT_DATE: &str = "1700000000 +0000";

const IDENTITY_VARS: [&str; 6] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

/// Fixed identity and clock so commit ids are reproducible. Author and
/// committer differ on purpose, to catch the two being swapped.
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
    // `commit` and `write-tree` read the index now, so stage everything first.
    // This keeps the Milestone 3/4 tests meaningful without rewriting each one.
    if matches!(args.first(), Some(&"commit" | &"write-tree")) {
        run_mini_git_at(&["add", "."], cwd, date);
    }
    run_mini_git_at(args, cwd, date)
}

fn run_mini_git_at(args: &[&str], cwd: &Path, date: &str) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mini-git"));
    cmd.args(args).current_dir(cwd);
    with_identity(&mut cmd, date).output().unwrap()
}

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    mini_git_at(args, cwd, DEFAULT_DATE)
}

/// Our binary with every identity variable removed and an empty global config.
fn mini_git_without_identity(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mini-git"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    for var in IDENTITY_VARS {
        cmd.env_remove(var);
    }
    cmd.output().unwrap()
}

/// Real git with the same fixed identity, isolated from the machine's config.
fn git_at(args: &[&str], cwd: &Path, date: &str) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    with_identity(&mut cmd, date).output().unwrap()
}

fn git(args: &[&str], cwd: &Path) -> Output {
    git_at(args, cwd, DEFAULT_DATE)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Asserts success and returns trimmed stdout.
fn ok_stdout(out: &Output) -> String {
    assert!(out.status.success(), "command failed: {}", stderr(out));
    stdout(out).trim().to_owned()
}

fn new_repo() -> TempDir {
    let tmp = tempdir().unwrap();
    assert!(mini_git(&["init"], tmp.path()).status.success());
    tmp
}

/// Creates `rel` (and its parent directories) with `content`.
fn put(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Commits with ours in `ours` and with `git add -A && git commit` in `theirs`,
/// then returns both resulting HEAD ids.
fn commit_both(ours: &Path, theirs: &Path, msg: &[&str], date: &str) -> (String, String) {
    let mut args = vec!["commit"];
    args.extend_from_slice(msg);

    ok_stdout(&mini_git_at(&args, ours, date));
    ok_stdout(&git_at(&["add", "-A"], theirs, date));
    ok_stdout(&git_at(&args, theirs, date));

    (
        ok_stdout(&git_at(&["rev-parse", "HEAD"], ours, date)),
        ok_stdout(&git_at(&["rev-parse", "HEAD"], theirs, date)),
    )
}

#[test]
fn commit_ids_match_real_git() {
    let ours = new_repo();
    let theirs = tempdir().unwrap();
    ok_stdout(&git(&["init", "-b", "main"], theirs.path()));

    for root in [ours.path(), theirs.path()] {
        put(root, "README.md", b"# demo\n");
        put(root, "src/main.rs", b"fn main() {}\n");
    }
    let (a, b) = commit_both(
        ours.path(),
        theirs.path(),
        &["-m", "first commit"],
        "1700000000 +0000",
    );
    assert_eq!(a, b, "root commit differs from git's");

    // The branch file holds exactly "<40 hex>\n", like git's.
    let branch = fs::read_to_string(ours.path().join(".git/refs/heads/main")).unwrap();
    assert_eq!(branch, format!("{a}\n"));

    // A second commit exercises the parent line, a new timezone and a body.
    for root in [ours.path(), theirs.path()] {
        put(root, "src/lib.rs", b"pub fn f() {}\n");
        put(root, "README.md", b"# demo v2\n");
    }
    let (a, b) = commit_both(
        ours.path(),
        theirs.path(),
        &["-m", "second", "-m", "Body paragraph."],
        "1700003600 +0530",
    );
    assert_eq!(a, b, "child commit differs from git's");
}

#[test]
fn real_git_reads_our_history() {
    let repo = new_repo();
    put(repo.path(), "a.txt", b"one\n");
    ok_stdout(&mini_git_at(
        &["commit", "-m", "one"],
        repo.path(),
        "1700000000 +0000",
    ));
    put(repo.path(), "b.txt", b"two\n");
    ok_stdout(&mini_git_at(
        &["commit", "-m", "two", "-m", "more detail"],
        repo.path(),
        "1700003600 -0800",
    ));

    let fsck = git(&["fsck", "--strict"], repo.path());
    assert!(fsck.status.success(), "fsck failed: {}", stderr(&fsck));

    let head = ok_stdout(&git(&["rev-parse", "HEAD"], repo.path()));
    let listed = ok_stdout(&git(&["log", "--format=%H"], repo.path()));
    let ids: Vec<&str> = listed.lines().collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], head);

    let fields = ok_stdout(&git(
        &["log", "-1", "--format=%an|%ae|%cn|%ce|%at|%ct|%s"],
        repo.path(),
    ));
    assert_eq!(
        fields,
        "Ada Lovelace|ada@example.com|Grace Hopper|grace@example.com|1700003600|1700003600|two"
    );

    let ours = mini_git(&["cat-file", "-p", &head], repo.path());
    let theirs = git(&["cat-file", "-p", &head], repo.path());
    assert!(ours.status.success(), "{}", stderr(&ours));
    assert_eq!(
        ours.stdout, theirs.stdout,
        "cat-file -p differs on a commit"
    );
}

#[test]
fn log_matches_real_git() {
    let repo = new_repo();
    put(repo.path(), "a.txt", b"one\n");
    ok_stdout(&mini_git_at(
        &["commit", "-m", "first commit"],
        repo.path(),
        "1700000000 +0000",
    ));
    put(repo.path(), "b.txt", b"two\n");
    ok_stdout(&mini_git_at(
        &["commit", "-m", "Add b", "-m", "Longer body.\nSecond line."],
        repo.path(),
        "1700003600 -0800",
    ));
    put(repo.path(), "c.txt", b"three\n");
    ok_stdout(&mini_git_at(
        &["commit", "-m", "Third"],
        repo.path(),
        "1709999999 +0530",
    ));

    let ours = mini_git(&["log"], repo.path());
    let theirs = git(&["log"], repo.path());
    assert!(ours.status.success(), "{}", stderr(&ours));
    assert_eq!(stdout(&ours), stdout(&theirs));
    assert!(stdout(&ours).contains("Date:   Sat Mar 9 21:29:59 2024 +0530"));
}

#[test]
fn log_matches_real_git_for_merge_commits() {
    let repo = new_repo();
    put(repo.path(), "f", b"x\n");
    let tree = ok_stdout(&mini_git(&["write-tree"], repo.path()));

    // Build   A <- B <- M   and   A <- C <- M   with git plumbing.
    let commit_tree = |parents: &[&str], msg: &str, date: &str| -> String {
        let mut args = vec!["commit-tree", tree.as_str()];
        for parent in parents {
            args.push("-p");
            args.push(parent);
        }
        args.extend_from_slice(&["-m", msg]);
        ok_stdout(&git_at(&args, repo.path(), date))
    };
    let a = commit_tree(&[], "root", "1700000000 +0000");
    let b = commit_tree(&[&a], "left", "1700001000 +0000");
    let c = commit_tree(&[&a], "right", "1700002000 +0000");
    let m = commit_tree(&[&b, &c], "merge", "1700003000 +0000");
    ok_stdout(&git(&["update-ref", "refs/heads/main", &m], repo.path()));

    let ours = mini_git(&["log"], repo.path());
    let theirs = git(&["log"], repo.path());
    assert!(ours.status.success(), "{}", stderr(&ours));
    assert_eq!(stdout(&ours), stdout(&theirs));
    assert!(stdout(&ours).contains("Merge: "), "no Merge: line printed");
}

#[test]
fn nothing_to_commit_is_refused() {
    let repo = new_repo();

    let empty = mini_git(&["commit", "-m", "x"], repo.path());
    assert!(!empty.status.success());
    assert!(
        stderr(&empty).contains("nothing to commit"),
        "{}",
        stderr(&empty)
    );

    put(repo.path(), "a.txt", b"one\n");
    ok_stdout(&mini_git(&["commit", "-m", "first"], repo.path()));

    let again = mini_git(&["commit", "-m", "second"], repo.path());
    assert!(!again.status.success());
    assert!(
        stderr(&again).contains("nothing to commit"),
        "{}",
        stderr(&again)
    );
}

#[test]
fn empty_message_is_refused() {
    let repo = new_repo();
    put(repo.path(), "a.txt", b"one\n");

    let out = mini_git(&["commit", "-m", "  \n "], repo.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("empty commit message"),
        "{}",
        stderr(&out)
    );
    assert!(!repo.path().join(".git/refs/heads/main").exists());
}

#[test]
fn missing_identity_is_refused() {
    let repo = new_repo();
    put(repo.path(), "a.txt", b"one\n");

    let out = mini_git_without_identity(&["commit", "-m", "x"], repo.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("identity unknown"),
        "{}",
        stderr(&out)
    );
    assert!(!repo.path().join(".git/refs/heads/main").exists());
}

#[test]
fn identity_falls_back_to_repo_config() {
    let repo = new_repo();
    let config = repo.path().join(".git/config");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("[user]\n\tname = Cfg Name\n\temail = cfg@example.com\n");
    fs::write(&config, text).unwrap();

    put(repo.path(), "a.txt", b"one\n");
    ok_stdout(&mini_git(&["add", "."], repo.path()));
    ok_stdout(&mini_git_without_identity(
        &["commit", "-m", "x"],
        repo.path(),
    ));

    let fields = ok_stdout(&git(
        &["log", "-1", "--format=%an,%ae,%cn,%ce"],
        repo.path(),
    ));
    assert_eq!(fields, "Cfg Name,cfg@example.com,Cfg Name,cfg@example.com");
}

#[test]
fn detached_head_commit_moves_head_only() {
    let repo = new_repo();
    put(repo.path(), "a.txt", b"one\n");
    ok_stdout(&mini_git(&["commit", "-m", "first"], repo.path()));
    let first = ok_stdout(&git(&["rev-parse", "HEAD"], repo.path()));

    fs::write(repo.path().join(".git/HEAD"), format!("{first}\n")).unwrap();
    put(repo.path(), "b.txt", b"two\n");
    let out = mini_git_at(&["commit", "-m", "second"], repo.path(), "1700003600 +0000");
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("detached HEAD"), "{}", stdout(&out));

    let second = ok_stdout(&git(&["rev-parse", "HEAD"], repo.path()));
    assert_ne!(first, second);
    let head = fs::read_to_string(repo.path().join(".git/HEAD")).unwrap();
    assert_eq!(head, format!("{second}\n"));
    let branch = fs::read_to_string(repo.path().join(".git/refs/heads/main")).unwrap();
    assert_eq!(branch, format!("{first}\n"), "the branch must not move");
}

#[test]
fn log_requires_commits() {
    let repo = new_repo();
    let out = mini_git(&["log"], repo.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("does not have any commits"),
        "{}",
        stderr(&out)
    );
}
