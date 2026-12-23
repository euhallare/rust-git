//! Compare two-parent stashes with Git in disposable repositories.
mod common;
use common::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use tempfile::tempdir;

fn stack(r: &Path) -> [Option<Vec<u8>>; 2] {
    ["refs/stash", "logs/refs/stash"].map(|p| fs::read(r.join(".git").join(p)).ok())
}

fn branch_state(r: &Path) -> [Option<Vec<u8>>; 5] {
    [
        "HEAD",
        "refs/heads/main",
        "ORIG_HEAD",
        "logs/HEAD",
        "logs/refs/heads/main",
    ]
    .map(|p| fs::read(r.join(".git").join(p)).ok())
}

fn check_stack(r: &Path, other: &Path) {
    assert_eq!(stack(r), stack(other));
    let list = run(r, MINI, &["stash", "list"]);
    assert_eq!(list, git(other, &["stash", "list"]));
    assert_eq!(list, git(r, &["stash", "list"]));
    for n in 0..list.iter().filter(|&&b| b == b'\n').count() {
        for suffix in ["", "^1", "^2", "^2^"] {
            let spec = format!("stash@{{{n}}}{suffix}");
            let args = ["rev-parse", &spec];
            assert_eq!(run(r, MINI, &args), git(other, &args));
        }
    }
    git(r, &["fsck", "--strict"]);
}

fn edits(r: &Path) {
    fs::write(r.join("a"), "staged version").unwrap();
    fs::write(r.join("added"), "added").unwrap();
    fs::remove_file(r.join("sub/delete")).unwrap();
    fs::set_permissions(r.join("exec"), fs::Permissions::from_mode(0o755)).unwrap();
    git(r, &["add", "."]);
    fs::write(r.join("a"), "working version").unwrap();
    fs::write(r.join("added"), "changed addition").unwrap();
    fs::remove_file(r.join("sub/edit")).unwrap();
    fs::remove_file(r.join("link")).unwrap();
    symlink("added", r.join("link")).unwrap();
    fs::write(r.join("new"), [0, 1, 2]).unwrap();
    fs::write(r.join("untracked"), "mine").unwrap();
    fs::create_dir_all(r.join(".git/info")).unwrap();
    fs::write(r.join(".git/info/exclude"), "ignored\n").unwrap();
    fs::write(r.join("ignored"), "ignored").unwrap();
}

#[test]
fn push_commits_and_round_trip_with_both_tools() {
    let dir = repo();
    let r = dir.path();
    edits(r);
    let other = copy(r);
    let before = branch_state(r);
    let args = ["stash", "push", "-m", "two edits"];
    assert_eq!(run(r, MINI, &args), git(other.path(), &args));
    assert_eq!(branch_state(r), before);
    check_stack(r, other.path());
    assert_eq!(git(r, &["status", "--porcelain"]), b"?? untracked\n");
    for name in ["untracked", "ignored"] {
        assert_eq!(
            fs::read(r.join(name)).unwrap(),
            fs::read(other.path().join(name)).unwrap()
        );
    }
    for args in [&["stash", "apply"][..], &["stash", "pop", "--index"]] {
        let git_created = copy(other.path());
        let mini_created = copy(r);
        run(git_created.path(), MINI, args);
        git(mini_created.path(), args);
        for query in [&["ls-files", "--stage"], &["status", "--porcelain"]] {
            assert_eq!(
                git(git_created.path(), query),
                git(mini_created.path(), query)
            );
        }
        for name in ["a", "added", "new", "untracked", "ignored"] {
            assert_eq!(
                fs::read(git_created.path().join(name)).unwrap(),
                fs::read(mini_created.path().join(name)).unwrap()
            );
        }
        assert_eq!(
            fs::read_link(git_created.path().join("link")).unwrap(),
            Path::new("added")
        );
        check_stack(git_created.path(), mini_created.path());
    }
}

#[test]
fn list_select_and_drop_middle_oldest_newest_last() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "--detach"]);
    let other = copy(r);
    for value in ["one", "two", "three", "four"] {
        for (root, bin) in [(r, MINI), (other.path(), "git")] {
            fs::write(root.join("a"), value).unwrap();
            run(root, bin, &["stash"]);
        }
    }
    check_stack(r, other.path());
    for entry in ["stash@{1}", "2", "0", "0"] {
        let args = ["stash", "drop", entry];
        run(r, MINI, &args);
        git(other.path(), &args);
        check_stack(r, other.path());
    }
    assert_eq!(stack(r), [None, None]);
}

#[test]
fn pop_selected_entry_despite_branch_named_stash() {
    let dir = repo();
    let r = dir.path();
    git(r, &["branch", "stash", "old"]);
    for text in ["first", "middle", "third"] {
        fs::write(r.join("a"), text).unwrap();
        run(r, MINI, &["stash", "push", "-m", text]);
    }
    run(r, MINI, &["stash", "pop", "stash@{1}"]);
    assert_eq!(fs::read(r.join("a")).unwrap(), b"middle");
    assert_eq!(
        run(r, MINI, &["stash", "list"]),
        b"stash@{0}: On main: third\nstash@{1}: On main: first\n"
    );
    assert_eq!(
        git(r, &["rev-parse", "refs/heads/stash"]),
        git(r, &["rev-parse", "old"])
    );
}

#[test]
fn moved_head_and_unrelated_local_edits() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "staged change").unwrap();
    git(r, &["add", "a"]);
    fs::write(r.join("a"), "working change").unwrap();
    git(r, &["stash"]);
    fs::write(r.join("new"), "later").unwrap();
    git(r, &["commit", "-am", "later"]);
    fs::write(r.join("exec"), "staged elsewhere").unwrap();
    git(r, &["add", "exec"]);
    fs::write(r.join("sub/edit"), "unstaged elsewhere").unwrap();
    compare_command(copy(r).path(), &["stash", "apply"]);
    refused(r, &["stash", "apply", "--index"]);
    git(r, &["reset", "--", "exec"]);
    let before = branch_state(r);
    let other = copy(r);
    let args = ["stash", "apply", "--index"];
    run(r, MINI, &args);
    git(other.path(), &args);
    assert_eq!(branch_state(r), before);
    for query in [
        &["ls-files", "--stage"],
        &["status", "--porcelain"],
        &["diff", "--binary"],
    ] {
        assert_eq!(git(r, query), git(other.path(), query));
    }
}

#[test]
fn conflict_keeps_entry_and_stages_clean_paths() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "saved\n").unwrap();
    fs::write(r.join("new"), "clean\n").unwrap();
    git(r, &["stash"]);
    fs::write(r.join("a"), "later\n").unwrap();
    git(r, &["commit", "-am", "moved"]);
    let before = stack(r);
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), "git")] {
        let out = command(root, bin).args(["stash", "pop"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(stack(root), before);
    }
    compare(r, other.path());
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        assert!(!r.join(".git").join(name).exists());
    }
    refused(r, &["stash"]);
    run(r, MINI, &["add", "a"]);
    run(r, MINI, &["stash", "drop"]);
}

#[test]
fn index_only_change_with_clean_working_tree() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "intermediate").unwrap();
    git(r, &["add", "a"]);
    fs::write(r.join("a"), "second").unwrap();
    run(r, MINI, &["stash"]);
    let before = branch_state(r);
    run(r, MINI, &["stash", "apply", "--index"]);
    assert_eq!(branch_state(r), before);
    assert_eq!(git(r, &["show", ":a"]), b"intermediate");
    assert_eq!(fs::read(r.join("a")).unwrap(), b"second");
    assert_eq!(git(r, &["status", "--porcelain"]), b"MM a\n");
}

#[test]
fn empty_stack_unborn_head_and_invalid_entries() {
    let unborn = tempdir().unwrap();
    run(unborn.path(), MINI, &["init"]);
    refused(unborn.path(), &["stash"]);
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("untracked"), "untouched").unwrap();
    assert_eq!(run(r, MINI, &["stash"]), b"No local changes to save\n");
    assert!(run(r, MINI, &["stash", "list"]).is_empty());
    for op in ["apply", "pop", "drop"] {
        refused(r, &["stash", op]);
    }
    fs::write(r.join("new"), "work").unwrap();
    run(r, MINI, &["stash"]);
    for spec in [
        "1",
        "stash@{1}",
        "stash@{}",
        "stash@{-1}",
        "HEAD",
        "stash@{0}~1",
        "18446744073709551616",
    ] {
        refused(r, &["stash", "pop", spec]);
    }
}

#[test]
fn locked_destinations_preserve_edits_and_stack() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "work").unwrap();
    for op in ["push", "pop"] {
        for target in ["index", "refs/stash", "logs/refs/stash"] {
            let lock = r.join(format!(".git/{target}.lock"));
            fs::write(&lock, "held").unwrap();
            refused(r, &["stash", op]);
            if op == "pop" && target != "index" {
                refused(r, &["stash", "drop"]);
            }
            fs::remove_file(lock).unwrap();
        }
        run(r, MINI, &["stash", op]);
    }
    assert_eq!(fs::read(r.join("a")).unwrap(), b"work");
}

#[test]
fn unsafe_parents_and_untracked_obstructions_block_pop() {
    let dir = repo();
    let r = dir.path();
    fs::create_dir(r.join("extra")).unwrap();
    fs::write(r.join("extra/file"), "saved").unwrap();
    git(r, &["add", "extra"]);
    run(r, MINI, &["stash"]);
    let outside = tempdir().unwrap();
    symlink(outside.path(), r.join("extra")).unwrap();
    refused(r, &["stash", "pop"]);
    assert!(!outside.path().join("file").exists());
    fs::remove_file(r.join("extra")).unwrap();
    fs::create_dir(r.join("extra")).unwrap();
    fs::write(r.join("extra/file"), "untracked").unwrap();
    refused(r, &["stash", "pop", "--index"]);
    fs::rename(r.join("sub"), r.join("original")).unwrap();
    symlink(outside.path(), r.join("sub")).unwrap();
    refused(r, &["stash", "push"]);
}

#[test]
fn unsupported_or_damaged_entries_are_retained() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("new"), "saved").unwrap();
    git(r, &["stash"]);
    fs::write(r.join("untracked"), "saved separately").unwrap();
    git(r, &["stash", "push", "-u"]);
    refused(r, &["stash", "pop"]);
    run(r, MINI, &["stash", "drop"]);
    let id = String::from_utf8(git(r, &["rev-parse", "refs/stash:new"])).unwrap();
    fs::remove_file(r.join(".git/objects").join(&id[..2]).join(id[2..].trim())).unwrap();
    refused(r, &["stash", "pop"]);
    fs::write(r.join(".git/logs/refs/stash"), "invalid\n").unwrap();
    refused(r, &["stash", "drop"]);
}

#[test]
fn staged_index_conflicts_and_dirty_destinations_keep_the_stash() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "saved").unwrap();
    git(r, &["add", "a"]);
    git(r, &["stash"]);
    fs::write(r.join("a"), "local edit").unwrap();
    refused(r, &["stash", "pop"]);
    git(r, &["commit", "-am", "later"]);
    refused(r, &["stash", "pop", "--index"]);
}

#[test]
fn pending_operations_block_stashing_after_resolution() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "stash").unwrap();
    git(r, &["stash"]);
    let head = git(r, &["rev-parse", "HEAD"]);
    for file in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        let marker = r.join(".git").join(file);
        fs::write(&marker, &head).unwrap();
        refused(r, &["stash"]);
        refused(r, &["stash", "pop"]);
        fs::remove_file(marker).unwrap();
    }
}

#[test]
fn missing_staged_addition_is_recoverable_after_plain_pop() {
    let dir = repo();
    let r = dir.path();
    git(
        r,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "first line\ncontinued\n\nbody",
        ],
    );
    fs::write(r.join("added"), "only staged copy").unwrap();
    git(r, &["add", "added"]);
    fs::remove_file(r.join("added")).unwrap();
    let other = copy(r);
    run(r, MINI, &["stash"]);
    git(other.path(), &["stash"]);
    check_stack(r, other.path());
    run(r, MINI, &["stash", "pop"]);
    assert_eq!(fs::read(r.join("added")).unwrap(), b"only staged copy");
    assert_eq!(git(r, &["status", "--porcelain"]), b"A  added\n");
}

#[test]
fn no_configured_identity_is_needed_for_recovery() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "draft").unwrap();
    let mut cmd = command(r, MINI);
    for role in ["AUTHOR", "COMMITTER"] {
        for key in ["NAME", "EMAIL"] {
            cmd.env_remove(format!("GIT_{role}_{key}"));
        }
    }
    let out = cmd.arg("stash").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    git(r, &["fsck", "--strict"]);
    git(r, &["stash", "pop"]);
    assert_eq!(fs::read(r.join("a")).unwrap(), b"draft");
}
