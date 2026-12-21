//! Differential tests for `status` and `.gitignore` handling against real `git`.
//!
//! Every scenario builds a repository with mini-git, then compares our
//! `status` with `git status --porcelain --no-renames` byte for byte. (Rename
//! detection is not implemented, so git's is switched off.)

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const DATE: &str = "1700000000 +0000";

/// Fixed identity, and no config or ignore files from the machine running us.
fn isolated(cmd: &mut Command) -> &mut Command {
    cmd.env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", DATE)
        .env("GIT_COMMITTER_NAME", "Grace Hopper")
        .env("GIT_COMMITTER_EMAIL", "grace@example.com")
        .env("GIT_COMMITTER_DATE", DATE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env("GIT_OPTIONAL_LOCKS", "0") // keep `git status` from rewriting the index
}

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mini-git"));
    cmd.args(args).current_dir(cwd);
    isolated(&mut cmd).output().unwrap()
}

fn git(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    isolated(&mut cmd).output().unwrap()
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

fn new_repo() -> TempDir {
    let tmp = tempdir().unwrap();
    ok_stdout(&mini_git(&["init"], tmp.path()));
    tmp
}

fn put(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) {
    ok_stdout(&mini_git(&["add", "."], root));
    ok_stdout(&mini_git(&["commit", "-m", message], root));
}

/// Our status and git's must be identical; returns it for extra assertions.
fn assert_same_status(root: &Path) -> String {
    let ours = mini_git(&["status"], root);
    let theirs = git(&["status", "--porcelain", "--no-renames"], root);
    assert!(ours.status.success(), "{}", stderr(&ours));
    assert!(theirs.status.success(), "{}", stderr(&theirs));
    assert_eq!(
        stdout(&ours),
        stdout(&theirs),
        "status differs\n--- ours ---\n{}--- git ---\n{}",
        stdout(&ours),
        stdout(&theirs)
    );
    stdout(&ours)
}

#[test]
fn clean_repository_prints_nothing() {
    let repo = new_repo();
    assert_eq!(assert_same_status(repo.path()), "");

    put(repo.path(), "a.txt", b"one\n");
    commit_all(repo.path(), "one");
    assert_eq!(assert_same_status(repo.path()), "");
}

#[test]
fn untracked_files_and_directories_on_an_unborn_branch() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"a\n");
    put(root, "dir/b.txt", b"b\n");
    put(root, "dir/deep/c.txt", b"c\n");
    fs::create_dir_all(root.join("empty/nested")).unwrap();

    let out = assert_same_status(root);
    // A wholly untracked directory is one entry; empty directories don't count.
    assert_eq!(out, "?? a.txt\n?? dir/\n");
}

#[test]
fn staged_unstaged_and_mixed_changes() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "keep.txt", b"keep\n");
    put(root, "edit.txt", b"v1\n");
    put(root, "gone.txt", b"bye\n");
    put(root, "unstage-delete.txt", b"x\n");
    put(root, "dir/inner.txt", b"i\n");
    commit_all(root, "base");

    put(root, "edit.txt", b"version two\n"); // " M"
    fs::remove_file(root.join("gone.txt")).unwrap(); // " D"
    put(root, "new.txt", b"new\n");
    ok_stdout(&mini_git(&["add", "new.txt"], root)); // "A "
    put(root, "dir/inner.txt", b"staged change\n");
    ok_stdout(&mini_git(&["add", "dir/inner.txt"], root)); // "M "
    put(root, "dir/inner.txt", b"and a later edit\n"); // "MM"
    fs::remove_file(root.join("unstage-delete.txt")).unwrap();
    ok_stdout(&mini_git(&["add", "unstage-delete.txt"], root)); // "D "
    put(root, "untracked.txt", b"u\n"); // "??"

    let out = assert_same_status(root);
    for expected in [
        " M edit.txt",
        " D gone.txt",
        "A  new.txt",
        "MM dir/inner.txt",
        "D  unstage-delete.txt",
        "?? untracked.txt",
    ] {
        assert!(
            out.lines().any(|l| l == expected),
            "missing {expected:?} in\n{out}"
        );
    }
}

#[test]
fn mode_and_type_changes() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "script.sh", b"#!/bin/sh\n");
    put(root, "target.txt", b"t\n");
    put(root, "was-file", b"content\n");
    commit_all(root, "base");

    fs::set_permissions(root.join("script.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(root.join("was-file")).unwrap();
    symlink("target.txt", root.join("was-file")).unwrap();

    let out = assert_same_status(root);
    assert!(out.contains(" M script.sh"), "{out}");
    assert!(out.contains(" T was-file"), "{out}");

    // Staged versions of the same changes.
    ok_stdout(&mini_git(&["add", "."], root));
    let out = assert_same_status(root);
    assert!(out.contains("M  script.sh"), "{out}");
    assert!(out.contains("T  was-file"), "{out}");
}

#[test]
fn a_directory_replacing_a_file_and_a_file_replacing_a_directory() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "x", b"file\n");
    put(root, "y/inner.txt", b"i\n");
    commit_all(root, "base");

    fs::remove_file(root.join("x")).unwrap();
    put(root, "x/new.txt", b"n\n");
    fs::remove_dir_all(root.join("y")).unwrap();
    put(root, "y", b"now a file\n");

    assert_same_status(root);
}

#[test]
fn paths_with_special_characters_are_quoted_like_git() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "with space.txt", b"1\n");
    put(root, "héllo.txt", b"2\n");
    put(root, "quote\"d.txt", b"3\n");
    put(root, "back\\slash.txt", b"4\n");
    put(root, "tab\there.txt", b"5\n");

    let out = assert_same_status(root);
    assert!(out.contains("\"with space.txt\""), "{out}");
    commit_all(root, "special");
    put(root, "with space.txt", b"changed\n");
    assert_same_status(root);
}

/// Creates one file per `paths` entry so ignore rules have something to chew on.
fn touch_all(root: &Path, paths: &[&str]) {
    for path in paths {
        put(root, path, b"x\n");
    }
}

#[test]
fn gitignore_pattern_matrix_matches_git() {
    let repo = new_repo();
    let root = repo.path();
    put(
        root,
        ".gitignore",
        b"# comment\n\
          *.log\n\
          !keep.log\n\
          /build\n\
          cache/\n\
          doc/*.tmp\n\
          **/deep-ignored\n\
          out/**\n\
          !out/keep.txt\n\
          mid/**/skip\n\
          [ab]file\n\
          ?.dat\n\
          \\#hash\n\
          \\!bang\n\
          trailing\\ \n\
          spaces   \n\
          /*.bak\n",
    );
    touch_all(
        root,
        &[
            "a.log",
            "keep.log",
            "sub/b.log",
            "sub/keep.log",
            "build/out.o",
            "src/build/out.o",
            "cache/x",
            "src/cache/x",
            "other/cache",
            "doc/a.tmp",
            "doc/a.txt",
            "other/doc/a.tmp",
            "deep-ignored",
            "x/y/deep-ignored/z",
            "out/drop.txt",
            "out/keep.txt",
            "mid/skip",
            "mid/a/b/skip",
            "mid/a/other",
            "afile",
            "cfile",
            "1.dat",
            "12.dat",
            "#hash",
            "!bang",
            "trailing ",
            "spaces",
            "top.bak",
            "sub/top.bak",
            "README.md",
        ],
    );
    assert_same_status(root);
}

#[test]
fn nested_gitignore_and_info_exclude_follow_precedence() {
    let repo = new_repo();
    let root = repo.path();
    put(root, ".gitignore", b"*.tmp\nroot-only/\n");
    put(root, "sub/.gitignore", b"!keep.tmp\n/local\n*.gen\n");
    put(
        root,
        ".git/info/exclude",
        b"secret.txt\n*.gen\n!sub/*.gen\n",
    );
    touch_all(
        root,
        &[
            "a.tmp",
            "sub/a.tmp",
            "sub/keep.tmp",
            "sub/local",
            "sub/deeper/local",
            "sub/x.gen",
            "x.gen",
            "secret.txt",
            "sub/secret.txt",
            "root-only/f",
            "sub/root-only/f",
            "plain.txt",
        ],
    );
    assert_same_status(root);
}

#[test]
fn ignored_directories_are_not_entered_and_untracked_dirs_collapse() {
    let repo = new_repo();
    let root = repo.path();
    put(root, ".gitignore", b"node_modules/\n*.o\n");
    put(root, "node_modules/pkg/index.js", b"js\n");
    put(root, "only-ignored/a.o", b"o\n");
    put(root, "mixed/a.o", b"o\n");
    put(root, "mixed/b.txt", b"b\n");
    put(root, "tracked/a.txt", b"a\n");
    commit_all(root, "base");

    put(root, "tracked/new.txt", b"n\n");
    put(root, "tracked/ignored.o", b"o\n");
    put(root, "tracked/sub/deep.txt", b"d\n");

    let out = assert_same_status(root);
    assert!(!out.contains("node_modules"), "{out}");
    assert!(!out.contains("only-ignored"), "{out}");
}

#[test]
fn tracked_files_stay_tracked_even_when_they_match_a_pattern() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "forced.log", b"v1\n");
    put(root, "build/keep.txt", b"k\n");
    commit_all(root, "base");

    put(root, ".gitignore", b"*.log\nbuild/\n");
    put(root, "forced.log", b"v2\n");
    put(root, "build/keep.txt", b"k2\n");
    put(root, "build/new.txt", b"hidden\n");
    put(root, "other.log", b"ignored\n");

    let out = assert_same_status(root);
    assert!(out.contains(" M forced.log"), "{out}");
    assert!(out.contains(" M build/keep.txt"), "{out}");
    assert!(!out.contains("other.log"), "{out}");
    assert!(!out.contains("new.txt"), "{out}");
}

#[test]
fn add_skips_ignored_files_like_git_add() {
    let ours = new_repo();
    let theirs = tempdir().unwrap();
    ok_stdout(&git(&["init", "-b", "main"], theirs.path()));

    for root in [ours.path(), theirs.path()] {
        put(root, ".gitignore", b"*.log\nbuild/\n/top-only\n!keep.log\n");
        touch_all(
            root,
            &[
                "a.log",
                "keep.log",
                "build/o",
                "src/build/o",
                "top-only",
                "src/top-only",
                "src/code.rs",
                "src/nested/.gitignore",
            ],
        );
        put(root, "src/nested/.gitignore", b"*.rs\n");
        put(root, "src/nested/skip.rs", b"x\n");
        put(root, "src/nested/keep.txt", b"x\n");
    }
    ok_stdout(&mini_git(&["add", "."], ours.path()));
    ok_stdout(&git(&["add", "-A"], theirs.path()));

    let list = |root: &Path| ok_stdout(&git(&["ls-files", "--stage"], root));
    assert_eq!(list(ours.path()), list(theirs.path()));

    // Adding a subdirectory must still honour the root file above it.
    let ours = new_repo();
    let theirs = tempdir().unwrap();
    ok_stdout(&git(&["init", "-b", "main"], theirs.path()));
    for root in [ours.path(), theirs.path()] {
        put(root, ".gitignore", b"*.log\n");
        touch_all(root, &["src/a.log", "src/b.txt"]);
    }
    ok_stdout(&mini_git(&["add", "src"], ours.path()));
    ok_stdout(&git(&["add", "src"], theirs.path()));
    assert_eq!(list(ours.path()), list(theirs.path()));
    let listed = ok_stdout(&git(&["ls-files"], ours.path()));
    assert_eq!(listed, "src/b.txt");
}

#[test]
fn add_refreshes_tracked_files_that_match_ignore_rules() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "build/keep.txt", b"v1\n");
    commit_all(root, "base");

    put(root, ".gitignore", b"build/\n");
    put(root, "build/keep.txt", b"v2\n");
    put(root, "build/new.txt", b"must stay out\n");
    ok_stdout(&mini_git(&["add", "."], root));

    let files = ok_stdout(&git(&["ls-files"], root));
    assert_eq!(files, ".gitignore\nbuild/keep.txt");
    let diff = git(&["diff", "--cached", "--name-only"], root);
    assert_eq!(ok_stdout(&diff), ".gitignore\nbuild/keep.txt");
}

#[test]
fn status_works_from_a_subdirectory_and_reports_root_relative_paths() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "src/a.rs", b"a\n");
    commit_all(root, "base");
    put(root, "src/a.rs", b"changed\n");
    put(root, "top.txt", b"t\n");

    let ours = mini_git(&["status"], &root.join("src"));
    let theirs = git(&["status", "--porcelain", "--no-renames"], root);
    assert_eq!(stdout(&ours), stdout(&theirs));
}

#[test]
fn status_agrees_with_git_on_a_repository_git_created() {
    let repo = tempdir().unwrap();
    let root = repo.path();
    ok_stdout(&git(&["init", "-b", "main"], root));
    put(root, ".gitignore", b"*.o\n");
    put(root, "a.txt", b"a\n");
    put(root, "dir/b.txt", b"b\n");
    ok_stdout(&git(&["add", "-A"], root));
    ok_stdout(&git(&["commit", "-q", "-m", "one"], root));

    put(root, "a.txt", b"edited\n");
    put(root, "junk.o", b"o\n");
    put(root, "new.txt", b"n\n");
    ok_stdout(&git(&["add", "new.txt"], root));
    fs::remove_file(root.join("dir/b.txt")).unwrap();

    assert_same_status(root);
}
