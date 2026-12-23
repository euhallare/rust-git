//! Removal must validate the entire selection before deleting tracked data.

mod common;
use common::*;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use tempfile::tempdir;

fn both_refuse(root: &Path, args: &[&str]) {
    let other = copy(root);
    let out = command(other.path(), "git").args(args).output().unwrap();
    assert!(
        !out.status.success() && !out.stderr.is_empty(),
        "{args:?}: {out:?}"
    );
    refused(root, args);
}

#[test]
fn ordinary_cached_and_missing_paths() {
    let dir = repo();
    let r = dir.path();
    compare_command(r, &["rm", "--cached", "exec"]);
    fs::remove_file(r.join("new")).unwrap();
    compare_command(r, &["rm", "new"]);
    compare_command(r, &["rm", "a", "a", "link"]);
    assert!(r.join("exec").exists());
    git(r, &["commit", "-m", "remove selected paths"]);
    git(r, &["fsck", "--strict"]);
}

#[test]
fn check_head_index_and_working_file_before_removing() {
    let base = repo();
    for (staged, local) in [(true, false), (false, true), (true, true)] {
        let dir = copy(base.path());
        let r = dir.path();
        if staged {
            fs::write(r.join("new"), "staged").unwrap();
            git(r, &["add", "new"]);
        }
        if local {
            fs::write(r.join("new"), "edited").unwrap();
        }
        both_refuse(r, &["rm", "a", "new"]);
        if staged && local {
            both_refuse(r, &["rm", "--cached", "a", "new"]);
            compare_command(copy(r).path(), &["rm", "--cached", "--force", "new"]);
        } else {
            compare_command(copy(r).path(), &["rm", "--cached", "new"]);
        }
        compare_command(r, &["rm", "-f", "new"]);
    }
}

#[test]
fn staged_additions_on_unborn_and_existing_branches() {
    for dir in [tempdir().unwrap(), repo()] {
        let r = dir.path();
        if !r.join(".git").exists() {
            run(r, MINI, &["init"]);
        }
        fs::write(r.join("added"), "content").unwrap();
        git(r, &["add", "added"]);
        both_refuse(r, &["rm", "added"]);
        compare_command(copy(r).path(), &["rm", "--cached", "added"]);
        fs::remove_file(r.join("added")).unwrap();
        compare_command(r, &["rm", "added"]);
    }
}

#[test]
fn directory_selection_requires_recursive_and_preserves_neighbors() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("submarine"), "neighbor").unwrap();
    fs::write(r.join(".gitignore"), "*.tmp\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "neighbors"]);
    fs::write(r.join("sub/keep"), "untracked").unwrap();
    fs::write(r.join("sub/ignored.tmp"), "ignored").unwrap();
    both_refuse(r, &["rm", "a", "sub"]);
    both_refuse(r, &["rm", "--cached", "sub"]);
    both_refuse(r, &["rm", "-f", "sub"]);
    compare_command(copy(r).path(), &["rm", "--cached", "-r", "sub"]);
    let other = copy(r);
    let args = ["rm", "-r", "sub/", "sub/edit"];
    assert_eq!(run(r, MINI, &args), git(other.path(), &args));
    compare(r, other.path());
    for name in ["submarine", "sub/keep", "sub/ignored.tmp"] {
        assert!(r.join(name).exists());
    }
}

#[test]
fn subdirectory_raw_names_dashes_and_spaces() {
    let dir = repo();
    let r = dir.path();
    let raw = OsStr::from_bytes(b"raw-\xfe");
    for name in [raw, OsStr::new("-file"), OsStr::new("two words")] {
        fs::write(r.join("sub").join(name), "tracked").unwrap();
    }
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "names"]);
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), "git")] {
        let out = command(&root.join("sub"), bin)
            .args(["rm", "--", "-file", "two words"])
            .arg(raw)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    compare(r, other.path());
    compare_command(r, &["rm", "-r", "."]);
}

#[test]
fn rm_resolves_deletion_without_ending_merge() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "-b", "feature"]);
    fs::write(r.join("a"), "feature").unwrap();
    git(r, &["commit", "-am", "feature"]);
    git(r, &["checkout", "main"]);
    fs::write(r.join("a"), "main").unwrap();
    git(r, &["commit", "-am", "main"]);
    assert_eq!(
        command(r, MINI)
            .args(["merge", "feature"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(1)
    );
    compare_command(copy(r).path(), &["rm", "--cached", "a"]);
    compare_command(r, &["rm", "a"]);
    assert!(r.join(".git/MERGE_HEAD").exists());
    run(r, MINI, &["merge", "--continue"]);
    assert!(git(r, &["ls-files", "a"]).is_empty());
    git(r, &["fsck", "--strict"]);
}

#[test]
fn bad_path_lock_and_symlink_refusals_are_atomic_even_with_force() {
    let dir = repo();
    let r = dir.path();
    for args in [
        &["rm"][..],
        &["rm", "-f", "a", "missing"],
        &["rm", "-f", "a/"],
        &["rm", "--cached", "a", ".git/index"],
        &["rm", "-rf", "../outside"],
        &["rm", "-rf", "--", ""],
    ] {
        refused(r, args);
    }
    let lock = r.join(".git/index.lock");
    fs::write(&lock, "held").unwrap();
    refused(r, &["rm", "-f", "a", "new"]);
    fs::remove_file(lock).unwrap();
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("edit"), "outside").unwrap();
    fs::rename(r.join("sub"), r.join("previous")).unwrap();
    symlink(outside.path(), r.join("sub")).unwrap();
    refused(r, &["rm", "-rf", "a", "sub"]);
    assert_eq!(fs::read(outside.path().join("edit")).unwrap(), b"outside");
}

#[test]
fn removing_a_tracked_symlink_leaves_its_target_alone() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "--detach"]);
    compare_command(r, &["rm", "link"]);
    assert_eq!(fs::read(r.join("new")).unwrap(), b"second");
}
