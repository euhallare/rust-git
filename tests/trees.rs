//! Differential tests for `write-tree` and `ls-tree` against the real `git` CLI.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const EMPTY_TREE_ID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Every flag combination `ls-tree` supports so far.
const FLAG_SETS: [&[&str]; 4] = [&[], &["-r"], &["--name-only"], &["-r", "--name-only"]];

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    // `write-tree` reads the index now, so stage the working directory first.
    // This keeps these Milestone 3 tests meaningful without rewriting each one.
    if args.first() == Some(&"write-tree") {
        run_mini_git(&["add", "."], cwd);
    }
    run_mini_git(args, cwd)
}

fn run_mini_git(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mini-git"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

/// Real git, isolated from the machine's global/system config.
fn git(args: &[&str], cwd: &Path) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Asserts success and returns trimmed stdout.
fn ok_stdout(out: &Output) -> String {
    assert!(out.status.success(), "command failed: {}", stderr(out));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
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

/// A tree touching every feature: nesting, sorting traps, an executable,
/// a symlink, an empty file, spaces, and directories that must be ignored.
fn build_fixture(root: &Path) {
    put(root, "README.md", b"# demo\n");
    put(root, "a.txt", b"dot\n");
    put(root, "a-b", b"dash\n");
    put(root, "a/inner.txt", b"inside a\n");
    put(root, "src/main.rs", b"fn main() {}\n");
    put(root, "src/util/mod.rs", b"// util\n");
    put(root, "with space.txt", b"spaced\n");
    put(root, "empty.txt", b"");
    put(root, "bin/run.sh", b"#!/bin/sh\necho hi\n");
    fs::set_permissions(root.join("bin/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("README.md", root.join("link")).unwrap();
    fs::create_dir_all(root.join("empty_dir/nested_empty")).unwrap();
}

/// What real git computes: stage everything, then write the index as a tree.
fn git_write_tree(root: &Path) -> String {
    ok_stdout(&git(&["add", "-A"], root));
    ok_stdout(&git(&["write-tree"], root))
}

/// Our `ls-tree` and `cat-file -p` must match git's bytes for `id`.
fn assert_listings_match(root: &Path, id: &str) {
    for flags in FLAG_SETS {
        let mut args = vec!["ls-tree"];
        args.extend_from_slice(flags);
        args.push(id);

        let ours = mini_git(&args, root);
        let theirs = git(&args, root);
        assert!(ours.status.success(), "{args:?}: {}", stderr(&ours));
        assert_eq!(ours.stdout, theirs.stdout, "ls-tree mismatch for {args:?}");
    }

    let ours = mini_git(&["cat-file", "-p", id], root);
    let theirs = git(&["cat-file", "-p", id], root);
    assert!(ours.status.success(), "cat-file: {}", stderr(&ours));
    assert_eq!(ours.stdout, theirs.stdout, "cat-file -p mismatch");
}

#[test]
fn empty_repository_writes_the_empty_tree() {
    let repo = new_repo();
    let id = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    assert_eq!(id, EMPTY_TREE_ID);
}

#[test]
fn empty_directories_are_ignored() {
    let repo = new_repo();
    fs::create_dir_all(repo.path().join("x/y/z")).unwrap();
    let id = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    assert_eq!(id, EMPTY_TREE_ID);
}

#[test]
fn write_tree_matches_git_add_then_write_tree() {
    let repo = new_repo();
    build_fixture(repo.path());

    let ours = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    let theirs = git_write_tree(repo.path());
    assert_eq!(ours, theirs);
}

#[test]
fn real_git_accepts_our_trees() {
    let repo = new_repo();
    build_fixture(repo.path());
    let id = ok_stdout(&mini_git(&["write-tree"], repo.path()));

    assert_eq!(
        ok_stdout(&git(&["cat-file", "-t", &id], repo.path())),
        "tree"
    );

    // --strict validates tree ordering and modes, and every referenced blob.
    let fsck = git(&["fsck", "--strict"], repo.path());
    assert!(fsck.status.success(), "fsck failed: {}", stderr(&fsck));
}

#[test]
fn ls_tree_and_cat_file_match_git_on_our_trees() {
    let repo = new_repo();
    build_fixture(repo.path());
    let root = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    let src = ok_stdout(&git(&["rev-parse", &format!("{root}:src")], repo.path()));

    assert_listings_match(repo.path(), &root);
    assert_listings_match(repo.path(), &src);
}

#[test]
fn we_read_trees_written_by_git() {
    let repo = new_repo();
    build_fixture(repo.path());
    let id = git_write_tree(repo.path());

    assert_listings_match(repo.path(), &id);
}

#[test]
fn directory_sort_order_matches_git() {
    let repo = new_repo();
    put(repo.path(), "a/x", b"x\n");
    put(repo.path(), "a.txt", b"dot\n");
    put(repo.path(), "a-b", b"dash\n");
    put(repo.path(), "b", b"b\n");

    let ours = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    assert_eq!(ours, git_write_tree(repo.path()));

    // '-' < '.' < '/', so the directory "a" lands after "a.txt".
    let names = mini_git(&["ls-tree", "--name-only", &ours], repo.path());
    assert_eq!(String::from_utf8_lossy(&names.stdout), "a-b\na.txt\na\nb\n");
}

#[test]
fn unicode_and_spaces_hash_matches_git() {
    let repo = new_repo();
    put(repo.path(), "héllo wörld.txt", "bonjour\n".as_bytes());
    put(repo.path(), "日本語/ファイル.txt", "データ\n".as_bytes());

    let ours = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    assert_eq!(ours, git_write_tree(repo.path()));
}

#[test]
fn ls_tree_rejects_non_tree_objects() {
    let repo = new_repo();
    put(repo.path(), "t", b"test content\n");
    let blob = ok_stdout(&mini_git(&["hash-object", "-w", "t"], repo.path()));

    let out = mini_git(&["ls-tree", &blob], repo.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("not a tree"),
        "stderr: {}",
        stderr(&out)
    );
}

#[test]
fn write_tree_works_from_a_subdirectory() {
    let repo = new_repo();
    build_fixture(repo.path());

    let from_root = ok_stdout(&mini_git(&["write-tree"], repo.path()));
    let from_sub = ok_stdout(&mini_git(&["write-tree"], &repo.path().join("src")));
    assert_eq!(from_root, from_sub);
}
