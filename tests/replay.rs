//! Compare single-commit cherry-pick and revert with Git in isolated repositories.
mod common;
use common::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use tempfile::{TempDir, tempdir};

fn commit(root: &Path, message: &str) {
    git(root, &["add", "."]);
    let out = command(root, "git")
        .env("GIT_AUTHOR_NAME", "Original author")
        .env("GIT_AUTHOR_EMAIL", "source@example.org")
        .env("GIT_AUTHOR_DATE", "1600000000 +0530")
        .args(["commit", "-m", message])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

fn check(root: &Path, other: &Path) {
    compare(root, other);
    for file in [
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "logs/HEAD",
        "logs/refs/heads/main",
        "refs/heads/topic",
    ] {
        let read = |r: &Path| fs::read_to_string(r.join(".git").join(file)).ok();
        assert_eq!(read(root), read(other), "{file}");
    }
    assert_eq!(
        git(root, &["cat-file", "commit", "HEAD"]),
        git(other, &["cat-file", "commit", "HEAD"])
    );
}

// Suppress editors and use the same author/committer environment for both tools.
fn pair(root: &Path, other: &Path, args: &[&str], success: bool) {
    for (r, bin) in [(root, MINI), (other, "git")] {
        let out = command(r, bin)
            .env("GIT_EDITOR", "true")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{bin} {args:?} {out:?}");
    }
    check(root, other);
}

#[test]
fn pick_only_the_requested_change_and_reverse_it() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "-b", "topic"]);
    fs::write(r.join("earlier"), "unrelated").unwrap();
    commit(r, "earlier");
    fs::remove_file(r.join("sub/delete")).unwrap();
    fs::write(r.join("added"), "added").unwrap();
    fs::set_permissions(r.join("exec"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(r.join("link")).unwrap();
    symlink("added", r.join("link")).unwrap();
    commit(r, "selected\n\nBody of change");
    git(r, &["checkout", "main"]);
    let tree = git(r, &["rev-parse", "HEAD^{tree}"]);
    fs::write(r.join("a"), "unstaged").unwrap();
    let other = copy(r);
    pair(r, other.path(), &["cherry-pick", "topic"], true);
    assert!(!r.join("earlier").exists());
    assert_eq!(fs::read(r.join("a")).unwrap(), b"unstaged");
    pair(r, other.path(), &["revert", "HEAD"], true);
    assert_eq!(tree, git(r, &["rev-parse", "HEAD^{tree}"]));
    assert_eq!(
        run(r, MINI, &["reflog", "-n", "2"]),
        git(r, &["reflog", "-n", "2"])
    );
}

#[test]
fn root_commit_detached_head_and_reflog_selector() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "--orphan", "topic"]);
    git(r, &["rm", "-rf", "."]);
    fs::write(r.join("root"), "initial").unwrap();
    commit(r, "new root");
    git(r, &["checkout", "--detach", "main"]);
    let other = copy(r);
    pair(r, other.path(), &["cherry-pick", "HEAD@{1}"], true);
    pair(r, other.path(), &["revert", "topic"], true);
    assert!(!r.join("root").exists());
}

#[test]
fn independent_edits_to_one_file_survive_both_operations() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "one\n2\n3\n4\nfive\n").unwrap();
    commit(r, "start");
    git(r, &["checkout", "-b", "topic"]);
    fs::write(r.join("a"), "ONE\n2\n3\n4\nfive\n").unwrap();
    commit(r, "capitalize first");
    git(r, &["checkout", "main"]);
    fs::write(r.join("a"), "one\n2\n3\n4\nFIVE\n").unwrap();
    commit(r, "capitalize last");
    let other = copy(r);
    pair(r, other.path(), &["cherry-pick", "topic"], true);
    pair(r, other.path(), &["revert", "topic"], true);
}

// Make the same incoming change in either direction. Include both a clean
// addition and text, binary, add/add and modify/delete conflicts.
fn conflict_fixture(op: &str) -> TempDir {
    let dir = repo();
    let r = dir.path();
    let version = |incoming: bool| {
        fs::write(r.join("a"), if incoming { "theirs\n" } else { "base\n" }).unwrap();
        fs::write(r.join("binary"), [0, u8::from(incoming)]).unwrap();
        if incoming {
            fs::write(r.join("both"), "incoming\n").unwrap();
            fs::write(r.join("clean"), "clean").unwrap();
            fs::remove_file(r.join("sub/delete")).unwrap();
        } else {
            for name in ["both", "clean"] {
                if r.join(name).exists() {
                    fs::remove_file(r.join(name)).unwrap();
                }
            }
            fs::write(r.join("sub/delete"), "base\n").unwrap();
        }
    };
    version(op == "revert");
    commit(r, "baseline");
    git(r, &["checkout", "-b", "topic"]);
    version(op == "cherry-pick");
    commit(r, "chosen\n\nDetails.");
    git(r, &["checkout", "main"]);
    if op == "revert" {
        git(r, &["merge", "--ff-only", "topic"]);
    }
    fs::write(r.join("a"), "ours\n").unwrap();
    fs::write(r.join("binary"), [0, 2]).unwrap();
    fs::write(r.join("both"), "ours\n").unwrap();
    fs::write(r.join("sub/delete"), "modified\n").unwrap();
    commit(r, "our work");
    fs::write(r.join("sub/edit"), "local unstaged edit").unwrap();
    fs::write(r.join("untracked"), "mine").unwrap();
    dir
}

#[test]
fn conflict_stages_markers_continue_and_manual_commit() {
    for op in ["cherry-pick", "revert"] {
        let dir = conflict_fixture(op);
        let r = dir.path();
        let other = copy(r);
        pair(r, other.path(), &[op, "topic"], false);
        refused(r, &[op, "--continue"]);
        for (root, bin) in [(r, MINI), (other.path(), "git")] {
            fs::write(root.join("a"), "resolved").unwrap();
            run(root, bin, &["add", "a", "binary", "both"]);
            run(root, bin, &["rm", "sub/delete"]);
            fs::write(root.join("a"), "edited after staging").unwrap();
        }
        check(r, other.path());
        pair(
            copy(r).path(),
            copy(other.path()).path(),
            &["commit", "-m", "manual"],
            true,
        );
        pair(r, other.path(), &[op, "--continue"], true);
        assert_eq!(fs::read(r.join("a")).unwrap(), b"edited after staging");
        assert!(!r.join(".git/AUTO_MERGE").exists());
    }
}

#[test]
fn abort_after_partial_resolution_preserves_unrelated_edits() {
    for op in ["cherry-pick", "revert"] {
        let dir = conflict_fixture(op);
        let r = dir.path();
        let other = copy(r);
        pair(r, other.path(), &[op, "topic"], false);
        for root in [r, other.path()] {
            fs::write(root.join("a"), "resolution").unwrap();
            git(root, &["add", "a"]);
        }
        pair(r, other.path(), &[op, "--abort"], true);
        assert_eq!(
            fs::read(r.join("sub/edit")).unwrap(),
            b"local unstaged edit"
        );
        assert_eq!(fs::read(r.join("untracked")).unwrap(), b"mine");
        assert!(!r.join("clean").exists());
    }
}

fn stop(root: &Path, bin: &str, op: &str) {
    let out = command(root, bin).args([op, "topic"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(root.join(".git/MERGE_MSG").exists());
}

#[test]
fn pending_state_blocks_overlapping_operations_even_after_staging() {
    for (op, wrong) in [("cherry-pick", "revert"), ("revert", "cherry-pick")] {
        let dir = conflict_fixture(op);
        let r = dir.path();
        stop(r, MINI, op);
        compare_command(r, &["reset", "--", "clean"]);
        run(r, MINI, &["add", "a", "both", "binary", "sub/delete"]);
        for args in [
            &[wrong, "--continue"][..],
            &[wrong, "--abort"],
            &["checkout", "old"],
            &["checkout", "-b", "new-branch"],
            &["merge", "old"],
            &["merge", "--abort"],
            &["merge", "--continue"],
            &[op, "HEAD"],
            &[wrong, "HEAD"],
        ] {
            refused(r, args);
        }
        for mode in ["--soft", "--hard", "--mixed"] {
            let case = copy(r);
            compare_command(case.path(), &["reset", mode]);
            for file in ["MERGE_MSG", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
                assert!(!case.path().join(".git").join(file).exists());
            }
        }
    }
}

#[test]
fn git_and_mini_can_finish_each_others_conflicts() {
    for op in ["cherry-pick", "revert"] {
        let dir = conflict_fixture(op);
        let r = dir.path();
        let other = copy(r);
        stop(r, "git", op);
        stop(other.path(), MINI, op);
        for root in [r, other.path()] {
            fs::write(root.join("a"), "resolved").unwrap();
            git(root, &["add", "a", "binary", "both", "sub/delete"]);
        }
        pair(r, other.path(), &[op, "--continue"], true);
        assert!(!r.join(".git/AUTO_MERGE").exists());
    }
}

#[test]
fn invalid_arguments_and_merge_commits_are_refused() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "old"]);
    git(r, &["merge", "--no-ff", "-m", "merge", "main"]);
    for op in ["cherry-pick", "revert"] {
        for args in [
            &[op][..],
            &[op, "--continue"],
            &[op, "--abort"],
            &[op, "--abort", "--continue"],
            &[op, "--continue", "main"],
            &[op, "--abort", "main"],
            &[op, "main", "main"],
            &[op, "not-found"],
            &[op, "HEAD"],
        ] {
            refused(r, args);
        }
    }
}

#[test]
fn empty_pick_can_be_aborted_and_empty_revert_does_not_move_head() {
    let dir = repo();
    let r = dir.path();
    let other = copy(r);
    pair(r, other.path(), &["cherry-pick", "HEAD"], false);
    refused(r, &["cherry-pick", "--continue"]);
    pair(r, other.path(), &["cherry-pick", "--abort"], true);
    run(r, MINI, &["revert", "HEAD"]);
    refused(r, &["revert", "main@{1}"]);
}

#[test]
fn refuse_dirty_paths_staged_work_and_unsafe_parents() {
    let dir = repo();
    let r = dir.path();
    fs::write(r.join("a"), "unstaged").unwrap();
    refused(r, &["revert", "HEAD"]);
    git(r, &["add", "a"]);
    refused(r, &["revert", "HEAD"]);
    git(r, &["reset", "--hard"]);
    git(r, &["checkout", "-b", "topic"]);
    fs::create_dir(r.join("dir")).unwrap();
    fs::write(r.join("dir/new"), "incoming").unwrap();
    commit(r, "new directory");
    git(r, &["checkout", "main"]);
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("new"), "private").unwrap();
    symlink(outside.path(), r.join("dir")).unwrap();
    refused(r, &["cherry-pick", "topic"]);
    assert_eq!(fs::read(outside.path().join("new")).unwrap(), b"private");
    fs::remove_file(r.join("dir")).unwrap();
    fs::create_dir(r.join("dir")).unwrap();
    fs::write(r.join("dir/new"), "untracked").unwrap();
    refused(r, &["cherry-pick", "topic"]);
}

#[test]
fn refused_locks_and_corrupt_state_leave_recovery_available() {
    let dir = conflict_fixture("cherry-pick");
    let r = dir.path();
    for file in [
        "index",
        "HEAD",
        "logs/HEAD",
        "refs/heads/main",
        "logs/refs/heads/main",
        "CHERRY_PICK_HEAD",
        "MERGE_MSG",
    ] {
        let lock = r.join(format!(".git/{file}.lock"));
        fs::write(&lock, "busy").unwrap();
        refused(r, &["cherry-pick", "topic"]);
        fs::remove_file(lock).unwrap();
    }
    stop(r, MINI, "cherry-pick");
    run(r, MINI, &["add", "a", "both", "binary", "sub/delete"]);
    let path = r.join(".git/CHERRY_PICK_HEAD");
    let original = fs::read(&path).unwrap();
    fs::write(&path, "malformed").unwrap();
    refused(r, &["cherry-pick", "--abort"]);
    refused(r, &["cherry-pick", "--continue"]);
    fs::write(path, original).unwrap();
    let lock = r.join(".git/MERGE_MSG.lock");
    fs::write(&lock, "busy").unwrap();
    refused(r, &["cherry-pick", "--continue"]);
    refused(r, &["cherry-pick", "--abort"]);
    fs::remove_file(lock).unwrap();
    run(r, MINI, &["cherry-pick", "--continue"]);
}

#[test]
fn missing_incoming_blob_leaves_worktree_and_index_untouched() {
    let dir = repo();
    let r = dir.path();
    let id = String::from_utf8(git(r, &["rev-parse", "main:new"])).unwrap();
    git(r, &["checkout", "old"]);
    fs::remove_file(r.join(".git/objects").join(&id[..2]).join(id[2..].trim())).unwrap();
    refused(r, &["cherry-pick", "main"]);
}

#[test]
fn verbatim_pick_and_reverting_a_revert() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "-b", "topic"]);
    fs::write(r.join("a"), "updated").unwrap();
    git(
        r,
        &[
            "commit",
            "-a",
            "--cleanup=verbatim",
            "-m",
            "title   \n\n\nbody    \n\n",
        ],
    );
    git(r, &["checkout", "main"]);
    let other = copy(r);
    pair(r, other.path(), &["cherry-pick", "topic"], true);
    pair(r, other.path(), &["revert", "HEAD"], true);
    pair(r, other.path(), &["revert", "HEAD"], true);
}

#[test]
fn missing_staged_resolution_blob_does_not_end_recovery() {
    for (op, marker) in [
        ("cherry-pick", "CHERRY_PICK_HEAD"),
        ("revert", "REVERT_HEAD"),
    ] {
        let dir = conflict_fixture(op);
        let r = dir.path();
        stop(r, MINI, op);
        assert_eq!(
            run(r, MINI, &["rev-parse", marker]),
            git(r, &["rev-parse", "topic"])
        );
        fs::write(r.join("a"), "custom resolution").unwrap();
        run(r, MINI, &["add", "a", "binary", "both", "sub/delete"]);
        let id = String::from_utf8(git(r, &["rev-parse", ":a"])).unwrap();
        let path = r.join(".git/objects").join(&id[..2]).join(id[2..].trim());
        fs::remove_file(path).unwrap();
        refused(r, &[op, "--continue"]);
        refused(r, &["commit", "-m", "manual"]);
        run(r, MINI, &["add", "a"]);
        run(r, MINI, &[op, "--continue"]);
    }
}

#[test]
fn abort_protects_post_resolution_edits_and_non_file_metadata() {
    let dir = conflict_fixture("revert");
    let r = dir.path();
    stop(r, MINI, "revert");
    fs::write(r.join("a"), "resolved").unwrap();
    run(r, MINI, &["add", "a"]);
    fs::write(r.join("a"), "post resolution edit").unwrap();
    refused(r, &["revert", "--abort"]);
    run(r, MINI, &["add", "a", "binary", "both", "sub/delete"]);
    let msg = r.join(".git/MERGE_MSG");
    let external = tempdir().unwrap();
    let file = external.path().join("msg");
    fs::write(&file, "unrelated").unwrap();
    fs::remove_file(&msg).unwrap();
    symlink(&file, &msg).unwrap();
    refused(r, &["revert", "--continue"]);
    refused(r, &["revert", "--abort"]);
    assert_eq!(fs::read(&file).unwrap(), b"unrelated");
}

#[test]
fn same_size_edit_is_visible_to_git_after_index_rewrite() {
    use mini_git::index::{Index, Stat};
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "old"]);
    // Reproduce an edit within one timestamp tick without relying on clock speed.
    let path = r.join(".git/index");
    let mut index = Index::parse(&fs::read(&path).unwrap()).unwrap();
    fs::write(r.join("sub/edit"), "local").unwrap();
    let meta = fs::metadata(r.join("sub/edit")).unwrap();
    let mut entry = index.get(b"sub/edit").unwrap().clone();
    entry.stat = Stat::from_metadata(&meta);
    index.insert(b"sub/edit".to_vec(), entry);
    fs::write(&path, index.encode().unwrap()).unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_modified(meta.modified().unwrap())
        .unwrap();
    run(r, MINI, &["cherry-pick", "main"]);
    assert_eq!(git(r, &["status", "--porcelain"]), b" M sub/edit\n");
}
