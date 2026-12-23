//! Differential tests of restore sources, destinations and safety checks.

mod common;
use common::*;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use tempfile::tempdir;

fn three_versions(root: &Path) {
    fs::write(root.join("a"), "staged").unwrap();
    git(root, &["add", "a"]);
    fs::write(root.join("a"), "working").unwrap();
}

#[test]
fn default_sources_and_destination_combinations() {
    let base = repo();
    three_versions(base.path());
    for args in [
        &["restore", "--", "a"][..],
        &["restore", "--worktree", "a"],
        &["restore", "--staged", "a"],
        &["restore", "--worktree", "--staged", "a"],
        &["restore", "-SW", "a"],
        &["restore", "--source=HEAD~1", "a"],
        &["restore", "-s", "old", "-S", "a"],
        &["restore", "-s", "old", "-WS", "a"],
    ] {
        let case = copy(base.path());
        compare_command(case.path(), args);
    }
    let other = copy(base.path());
    run(base.path(), MINI, &["restore", "-S", "a"]);
    run(other.path(), MINI, &["reset", "HEAD", "--", "a"]);
    compare(base.path(), other.path());
}

#[test]
fn tags_trees_modes_links_and_detached_head() {
    let base = repo();
    let r = base.path();
    git(r, &["tag", "-a", "release", "-m", "first", "old"]);
    git(r, &["checkout", "--detach"]);
    let tree = String::from_utf8(git(r, &["rev-parse", "old^{tree}"])).unwrap();
    for src in ["release", tree.trim()] {
        let case = copy(r);
        let root = case.path();
        compare_command(
            root,
            &["restore", "-s", src, "-SW", "--", "exec", "link", "new"],
        );
        assert_ne!(
            fs::metadata(root.join("exec"))
                .unwrap()
                .permissions()
                .mode()
                & 0o100,
            0
        );
        assert_eq!(fs::read_link(root.join("link")).unwrap(), Path::new("a"));
        assert!(!root.join("new").exists());
        git(root, &["commit", "-m", "restore earlier files"]);
        git(root, &["fsck", "--strict"]);
    }
}

#[test]
fn missing_staged_and_new_paths_follow_the_source() {
    let base = repo();
    let r = base.path();
    fs::remove_file(r.join("a")).unwrap();
    compare_command(r, &["restore", "a"]);
    git(r, &["rm", "a"]);
    refused(r, &["restore", "a"]);
    compare_command(r, &["restore", "--source", "HEAD", "a"]);
    compare_command(r, &["restore", "-S", "a"]);
    fs::write(r.join("added"), b"new\0bytes").unwrap();
    git(r, &["add", "added"]);
    for args in [
        &["restore", "-S", "added"][..],
        &["restore", "-SW", "added"],
        &["restore", "-s", "HEAD", "added"],
    ] {
        compare_command(copy(r).path(), args);
    }
}

#[test]
fn literal_paths_are_relative_deduplicated_and_byte_preserving() {
    let base = repo();
    let r = base.path();
    let raw = OsStr::from_bytes(b"name-\xff");
    for name in [raw, OsStr::new("two words"), OsStr::new("-dash")] {
        fs::write(r.join("sub").join(name), b"staged").unwrap();
    }
    fs::write(r.join("submarine"), "keep").unwrap();
    git(r, &["add", "."]);
    fs::write(r.join("submarine"), "edited").unwrap();
    fs::write(r.join("sub/edit"), "changed").unwrap();
    for name in [raw, OsStr::new("two words"), OsStr::new("-dash")] {
        fs::write(r.join("sub").join(name), b"working").unwrap();
    }
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), "git")] {
        let out = command(&root.join("sub"), bin)
            .args(["restore", "--", "-dash", "two words"])
            .arg(raw)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    compare(r, other.path());
    compare_command(r, &["restore", "sub/edit", "sub", "sub"]);
    assert_eq!(fs::read(r.join("submarine")).unwrap(), b"edited");
    compare_command(r, &["restore", "."]);
}

#[test]
fn unborn_branch_can_restore_from_index_only_by_default() {
    let base = tempdir().unwrap();
    let r = base.path();
    run(r, MINI, &["init"]);
    three_versions(r);
    refused(r, &["restore", "-S", "a"]);
    compare_command(r, &["restore", "a"]);
}

#[test]
fn restore_one_conflict_without_finishing_the_merge() {
    let base = repo();
    let r = base.path();
    git(r, &["checkout", "-b", "topic"]);
    for branch in ["topic", "main"] {
        git(r, &["checkout", branch]);
        for name in ["a", "new"] {
            fs::write(r.join(name), branch).unwrap();
        }
        git(r, &["commit", "-am", branch]);
    }
    assert_eq!(
        command(r, MINI)
            .args(["merge", "topic"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
    refused(r, &["restore", "a"]);
    compare_command(r, &["restore", "-S", "a"]);
    assert!(!git(r, &["ls-files", "-u", "new"]).is_empty());
    compare_command(r, &["restore", "-s", "topic", "-W", "new"]);
    compare_command(r, &["restore", "-SW", "new"]);
    assert!(r.join(".git/MERGE_HEAD").exists());
    run(r, MINI, &["merge", "--continue"]);
    git(r, &["fsck", "--strict"]);
}

#[test]
fn refusal_leaves_prior_files_and_index_unchanged() {
    let base = repo();
    let r = base.path();
    three_versions(r);
    for args in [
        &["restore"][..],
        &["restore", "a", "absent"],
        &["restore", "-SW", "a", ".git/index"],
        &["restore", "a", "../outside"],
        &["restore", "-s", "invalid", "a"],
        &["restore", "--", ""],
    ] {
        refused(r, args);
    }
    let lock = r.join(".git/index.lock");
    fs::write(&lock, b"held").unwrap();
    refused(r, &["restore", "-SW", "a"]);
    fs::remove_file(lock).unwrap();
    let oid = String::from_utf8(git(r, &["rev-parse", "HEAD:sub/edit"])).unwrap();
    let id = oid.trim();
    fs::remove_file(r.join(".git/objects").join(&id[..2]).join(&id[2..])).unwrap();
    refused(r, &["restore", "-SW", "a", "sub/edit"]);
}

#[test]
fn restore_replaces_an_untracked_file_only_in_the_requested_destinations() {
    let base = repo();
    let r = base.path();
    git(r, &["rm", "--cached", "new"]);
    fs::write(r.join("new"), "untracked").unwrap();
    fs::write(r.join("neighbor"), "keep").unwrap();
    // The shared worktree planner must still protect this path on hard reset.
    refused(r, &["reset", "--hard"]);
    for args in [
        &["restore", "--source=HEAD", "--", "new"][..],
        &["restore", "-S", "--", "new"],
        &["restore", "-SW", "--", "new"],
    ] {
        let case = copy(r);
        compare_command(case.path(), args);
        assert_eq!(fs::read(case.path().join("neighbor")).unwrap(), b"keep");
    }
}

#[test]
fn restore_an_older_file_over_an_untracked_replacement() {
    let base = repo();
    let r = base.path();
    git(r, &["rm", "new"]);
    git(r, &["commit", "-m", "remove new"]);
    fs::write(r.join("new"), "local replacement").unwrap();
    compare_command(r, &["restore", "--source=HEAD~1", "--", "new"]);
    assert_eq!(fs::read(r.join("new")).unwrap(), b"second");
    assert!(git(r, &["ls-files", "new"]).is_empty());
}

#[test]
fn restore_child_path_over_a_blocking_file() {
    let base = repo();
    let r = base.path();
    git(r, &["rm", "-r", "sub"]);
    fs::write(r.join("sub"), "staged file").unwrap();
    git(r, &["add", "sub"]);
    git(r, &["commit", "-m", "replace directory"]);
    fs::write(r.join("sub"), "local edits").unwrap();
    for indexed in [true, false] {
        if !indexed {
            git(r, &["rm", "--cached", "sub"]);
        }
        for flags in ["-S", "-W", "-SW"] {
            let case = copy(r);
            let root = case.path();
            compare_command(root, &["restore", flags, "-s", "HEAD~1", "--", "sub/edit"]);
            if flags == "-S" {
                assert_eq!(fs::read(root.join("sub")).unwrap(), b"local edits");
            } else {
                assert_eq!(fs::read(root.join("sub/edit")).unwrap(), b"base\n");
                assert!(!root.join("sub/delete").exists());
            }
        }
    }
}

#[test]
fn replacing_an_untracked_symlink_does_not_write_through_it() {
    let base = repo();
    let r = base.path();
    let external = tempdir().unwrap();
    let target = external.path().join("outside");
    fs::write(&target, "keep").unwrap();
    git(r, &["rm", "new"]);
    symlink(&target, r.join("new")).unwrap();
    compare_command(r, &["restore", "--source=HEAD", "--", "new"]);
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    assert_eq!(fs::read(r.join("new")).unwrap(), b"second");
}

#[test]
fn refuse_unsafe_parent_links_before_replacing_other_files() {
    let base = repo();
    let r = base.path();
    three_versions(r);
    git(r, &["rm", "--cached", "new"]);
    fs::write(r.join("new"), "untracked").unwrap();
    let external = tempdir().unwrap();
    fs::write(external.path().join("edit"), "outside").unwrap();
    fs::rename(r.join("sub"), r.join("original")).unwrap();
    symlink(external.path(), r.join("sub")).unwrap();
    refused(r, &["restore", "-SW", "a", "new", "sub/edit"]);
    refused(r, &["restore", "-S", "a", "sub/edit"]);
    assert_eq!(fs::read(external.path().join("edit")).unwrap(), b"outside");
}

#[test]
fn directory_to_file_restore_preserves_untracked_children() {
    let dir = repo();
    let r = dir.path();
    fs::remove_file(r.join("a")).unwrap();
    fs::create_dir(r.join("a")).unwrap();
    fs::write(r.join("a/item"), "tracked").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "file to directory"]);
    fs::write(r.join("a/keep"), "untracked").unwrap();
    refused(r, &["restore", "-s", "HEAD~1", "-SW", "a"]);
    fs::remove_file(r.join("a/keep")).unwrap();
    compare_command(r, &["restore", "-s", "HEAD~1", "-SW", "a"]);
    compare_command(copy(r).path(), &["restore", "-S", "a/item"]);
    compare_command(r, &["restore", "-SW", "a"]);
    assert_eq!(fs::read(r.join("a/item")).unwrap(), b"tracked");
}

#[test]
fn restore_staged_matches_path_reset_and_preserves_another_conflict() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "-b", "topic"]);
    for branch in ["topic", "main"] {
        git(r, &["checkout", branch]);
        for name in ["new", "sub/edit"] {
            fs::write(r.join(name), branch).unwrap();
        }
        git(r, &["commit", "-am", branch]);
    }
    assert_eq!(
        command(r, "git")
            .args(["merge", "topic"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
    let other = copy(r);
    run(r, MINI, &["restore", "--staged", "--", "sub"]);
    run(other.path(), MINI, &["reset", "HEAD", "--", "sub"]);
    compare(r, other.path());
    assert!(!git(r, &["ls-files", "-u", "new"]).is_empty());
}
