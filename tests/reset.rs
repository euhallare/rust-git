//! Compare reset states in disposable repositories. Never call reset in the
//! source checkout or inherit credentials, Git overrides, or user config.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use tempfile::tempdir;

mod common;
use common::*;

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
            compare_command(r, &["reset", mode, rev]);
            assert_eq!(run(r, MINI, &["rev-parse", "ORIG_HEAD"]), before);
            if mode == "--hard" {
                assert_eq!(
                    fs::metadata(r.join("exec")).unwrap().permissions().mode() & 0o100 != 0,
                    rev == "HEAD~1"
                );
            }
        }
    }
    compare_command(dir.path(), &["reset"]);
}

#[test]
fn branch_target_detached_head_and_orig_head_round_trip() {
    let dir = repo();
    let r = dir.path();
    compare_command(r, &["reset", "--soft", "old"]);
    compare_command(r, &["reset", "--hard", "ORIG_HEAD"]);
    git(r, &["checkout", "--detach"]);
    compare_command(r, &["reset", "--hard", "old"]);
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
        compare_command(r, args);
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
    compare_command(r, &["reset", "--", "old"]);
    compare_command(copy(r).path(), &["reset", "old", "--"]);
    compare_command(r, &["reset", "HEAD", "a"]);
    compare_command(r, &["reset", "HEAD~1", "--", "sub", "added"]);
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
    compare_command(r, &["reset", "--hard", "HEAD~1"]);
    compare_command(r, &["reset", "--hard", "ORIG_HEAD"]);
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
