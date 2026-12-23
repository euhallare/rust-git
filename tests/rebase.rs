//! Rebase only in disposable repositories with synthetic identities and editors.
mod common;
use common::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
use tempfile::{TempDir, tempdir};

fn change(r: &Path, file: &str, text: &str) {
    fs::write(r.join(file), text).unwrap();
    git(r, &["add", file]);
    let out = command(r, "git")
        .env("GIT_AUTHOR_NAME", "Original")
        .env("GIT_AUTHOR_DATE", "1600000000 +0530")
        .args(["commit", "-m", text])
        .output()
        .unwrap();
    assert!(out.status.success());
}
fn fixture(conflict: bool) -> TempDir {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "-b", "topic"]);
    change(r, "one", "first topic");
    change(r, if conflict { "a" } else { "two" }, "second topic");
    change(r, "three", "third topic");
    git(r, &["checkout", "main"]);
    change(r, "a", "upstream");
    git(r, &["checkout", "topic"]);
    dir
}
fn invoke(r: &Path, bin: &str, args: &[&str], success: bool) {
    let out = command(r, bin)
        .env("GIT_EDITOR", "true")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.success(), success, "{args:?} {out:?}");
}
fn completed(r: &Path, g: &Path) {
    compare(r, g);
    for rev in ["topic", "HEAD", "main", "ORIG_HEAD"] {
        let args = ["rev-parse", rev];
        assert_eq!(git(r, &args), git(g, &args), "{rev}");
    }
    for name in ["MINI_REBASE", "REBASE_HEAD", "MINI_REBASE_BUSY.lock"] {
        assert!(!r.join(".git").join(name).exists());
    }
}
#[test]
fn linear_replay_matches_git() {
    let dir = fixture(false);
    let r = dir.path();
    let other = copy(r);
    git(other.path(), &["rebase", "main"]);
    run(r, MINI, &["rebase", "main"]);
    completed(r, other.path());
    for name in ["logs/HEAD", "logs/refs/heads/topic"] {
        let path = Path::new(".git").join(name);
        assert_eq!(
            fs::read_to_string(r.join(&path)).unwrap(),
            fs::read_to_string(other.path().join(path)).unwrap()
        );
    }
    compare_command(r, &["rebase", "main"]);
}
#[test]
fn fast_forward_and_noop() {
    let dir = repo();
    let r = dir.path();
    compare_command(r, &["rebase", "old"]);
    git(r, &["checkout", "old"]);
    compare_command(r, &["rebase", "main"]);
    assert_eq!(
        git(r, &["rev-parse", "old"]),
        git(r, &["rev-parse", "main"])
    );
}

#[test]
fn recovery_after_one_clean_pick() {
    for mode in ["--abort", "--skip", "--continue"] {
        let dir = fixture(true);
        let r = dir.path();
        let other = copy(r);
        let orig = git(r, &["rev-parse", "topic"]);
        for (root, bin) in [(r, MINI), (other.path(), "git")] {
            invoke(root, bin, &["rebase", "main"], false);
            assert_eq!(git(root, &["rev-parse", "topic"]), orig);
        }
        for args in [
            &["ls-files", "--stage"],
            &["rev-parse", "REBASE_HEAD"],
            &["rev-parse", "HEAD"],
        ] {
            assert_eq!(git(r, args), git(other.path(), args));
        }
        assert_eq!(
            fs::read(r.join("a")).unwrap(),
            fs::read(other.path().join("a")).unwrap()
        );
        refused(r, &["rebase", "--continue"]);
        for (root, bin) in [(r, MINI), (other.path(), "git")] {
            if mode == "--continue" {
                fs::write(root.join("a"), "resolved").unwrap();
                run(root, bin, &["add", "a"]);
            }
            invoke(root, bin, &["rebase", mode], true);
        }
        completed(r, other.path());
    }
}

fn editor(dir: &Path, script: &str) -> std::path::PathBuf {
    let path = dir.join("editor");
    fs::write(&path, format!("#!/bin/sh\nset -e\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}
fn interactive(r: &Path, bin: &str, script: &str, ok: bool) {
    let dir = tempdir().unwrap();
    let out = command(r, bin)
        .env("GIT_SEQUENCE_EDITOR", editor(dir.path(), script))
        .env("GIT_EDITOR", "true")
        .args(["rebase", "-i", "main"])
        .output()
        .unwrap();
    assert_eq!(out.status.success(), ok, "{out:?}");
}
#[test]
fn interactive_plans_match_git() {
    for script in [
        r#"sed -i '1h;1d;2G' "$1""#,
        r#"sed -i '2s/^pick/squash/' "$1""#,
        r#"sed -i '2s/^pick/drop/' "$1""#,
        r#"sed -i '1h;1d;2G;3s/^pick/drop/' "$1"
sed -i '2s/^pick/squash/' "$1""#,
        r#"sed -i 's/^pick/drop/' "$1""#,
    ] {
        let dir = fixture(false);
        let other = copy(dir.path());
        interactive(dir.path(), MINI, script, true);
        interactive(other.path(), "git", script, true);
        completed(dir.path(), other.path());
    }
}
#[test]
fn invalid_todo_and_cancelled_editor_leave_checkout_intact() {
    let dir = fixture(false);
    let r = dir.path();
    let before = copy(r);
    for script in [
        "exit 1",
        r#": > "$1""#,
        r#"sed -i '1s/pick/squash/' "$1""#,
        r#"sed -i '1d' "$1""#,
        r#"sed -i '1p' "$1""#,
        r#"sed -i '1s/pick/exec/' "$1""#,
    ] {
        interactive(r, MINI, script, false);
        compare(r, before.path());
        assert!(!r.join(".git/MINI_REBASE").exists());
    }
}

#[test]
fn locks_and_dirty_files_block_start() {
    let dir = fixture(false);
    let r = dir.path();
    for file in [
        "index",
        "HEAD",
        "ORIG_HEAD",
        "logs/HEAD",
        "refs/heads/topic",
        "logs/refs/heads/topic",
        "MINI_REBASE",
    ] {
        let lock = r.join(format!(".git/{file}.lock"));
        fs::write(&lock, "busy").unwrap();
        refused(r, &["rebase", "main"]);
        fs::remove_file(lock).unwrap();
    }
    fs::write(r.join("one"), "dirty").unwrap();
    refused(r, &["rebase", "main"]);
    git(r, &["add", "one"]);
    refused(r, &["rebase", "main"]);
}

#[test]
fn protect_pending_state_and_external_branch_updates() {
    let dir = fixture(true);
    let r = dir.path();
    invoke(r, MINI, &["rebase", "main"], false);
    for args in [
        &["reset", "--hard"][..],
        &["merge", "main"],
        &["checkout", "main"],
        &["commit", "-m", "bad"],
        &["rebase", "main"],
        &["stash"],
        &["cherry-pick", "main"],
    ] {
        refused(r, args);
    }
    let state = r.join(".git/MINI_REBASE");
    let bytes = fs::read(&state).unwrap();
    fs::write(&state, "invalid").unwrap();
    refused(r, &["rebase", "--abort"]);
    fs::remove_file(&state).unwrap();
    symlink("HEAD", &state).unwrap();
    refused(r, &["rebase", "--skip"]);
    fs::remove_file(&state).unwrap();
    fs::write(&state, bytes).unwrap();
    git(r, &["branch", "-f", "topic", "main"]);
    refused(r, &["rebase", "--abort"]);
    refused(r, &["rebase", "--skip"]);
}

#[test]
fn conflict_during_squash_survives_editor_failure() {
    let dir = fixture(true);
    let r = dir.path();
    let other = copy(r);
    let script = r#"sed -i '2s/^pick/squash/' "$1""#;
    for (root, bin) in [(r, MINI), (other.path(), "git")] {
        interactive(root, bin, script, false);
        fs::write(root.join("a"), "combined").unwrap();
        run(root, bin, &["add", "a"]);
    }
    let failed = command(r, MINI)
        .env("GIT_EDITOR", "false")
        .args(["rebase", "--continue"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(r.join(".git/REBASE_HEAD").exists());
    for (root, bin) in [(r, MINI), (other.path(), "git")] {
        invoke(root, bin, &["rebase", "--continue"], true);
    }
    completed(r, other.path());
}

#[test]
fn repeated_conflicts_keep_the_original_branch_until_finish() {
    let dir = fixture(true);
    let r = dir.path();
    change(r, "a", "another edit");
    let old = git(r, &["rev-parse", "topic"]);
    invoke(r, MINI, &["rebase", "main"], false);
    fs::write(r.join("a"), "first resolution").unwrap();
    run(r, MINI, &["add", "a"]);
    invoke(r, MINI, &["rebase", "--continue"], false);
    assert_eq!(git(r, &["rev-parse", "topic"]), old);
    assert_eq!(run(r, MINI, &["rev-parse", "REBASE_HEAD"]), old);
    fs::write(r.join("a"), "second resolution").unwrap();
    run(r, MINI, &["add", "a"]);
    fs::write(r.join("a"), "later edit").unwrap();
    run(r, MINI, &["rebase", "--continue"]);
    assert_eq!(git(r, &["show", "HEAD:a"]), b"second resolution");
    assert_eq!(fs::read(r.join("a")).unwrap(), b"later edit");
}

#[test]
fn empty_commits_and_changes_already_upstream() {
    let dir = repo();
    let r = dir.path();
    git(r, &["checkout", "-b", "topic"]);
    change(r, "extra", "already present");
    git(r, &["commit", "--allow-empty", "-m", "keep empty"]);
    git(r, &["checkout", "main"]);
    fs::write(r.join("extra"), "already present").unwrap();
    git(r, &["add", "extra"]);
    git(r, &["commit", "-m", "upstream equivalent"]);
    git(r, &["checkout", "topic"]);
    let other = copy(r);
    git(other.path(), &["rebase", "main"]);
    run(r, MINI, &["rebase", "main"]);
    completed(r, other.path());
}

#[test]
fn untracked_files_symlinks_and_missing_objects_block_checkout() {
    let dir = fixture(false);
    let r = dir.path();
    git(r, &["checkout", "main"]);
    fs::create_dir(r.join("incoming")).unwrap();
    change(r, "incoming/new", "upstream addition");
    git(r, &["checkout", "topic"]);
    let outside = tempdir().unwrap();
    symlink(outside.path(), r.join("incoming")).unwrap();
    refused(r, &["rebase", "main"]);
    assert!(!outside.path().join("new").exists());
    fs::remove_file(r.join("incoming")).unwrap();
    fs::create_dir(r.join("incoming")).unwrap();
    fs::write(r.join("incoming/new"), "mine").unwrap();
    refused(r, &["rebase", "main"]);
    fs::remove_file(r.join("incoming/new")).unwrap();
    let blob = String::from_utf8(git(r, &["rev-parse", "topic:one"])).unwrap();
    fs::remove_file(
        r.join(".git/objects")
            .join(&blob[..2])
            .join(blob[2..].trim()),
    )
    .unwrap();
    refused(r, &["rebase", "main"]);
}

#[test]
fn failure_before_publishing_can_be_retried() {
    let dir = fixture(true);
    let r = dir.path();
    invoke(r, MINI, &["rebase", "main"], false);
    let old = git(r, &["rev-parse", "topic"]);
    fs::write(r.join("a"), "resolved").unwrap();
    run(r, MINI, &["add", "a"]);
    let lock = r.join(".git/refs/heads/topic.lock");
    fs::write(&lock, "busy").unwrap();
    invoke(r, MINI, &["rebase", "--continue"], false);
    let tip = git(r, &["rev-parse", "HEAD"]);
    assert_eq!(git(r, &["rev-parse", "topic"]), old);
    fs::remove_file(lock).unwrap();
    run(r, MINI, &["rebase", "--continue"]);
    assert_eq!(git(r, &["rev-parse", "topic"]), tip);
}

#[test]
fn resume_after_head_advanced_before_checkpoint() {
    use mini_git::object::{ObjectKind, hash_object};
    let dir = fixture(true);
    let r = dir.path();
    invoke(r, MINI, &["rebase", "main"], false);
    fs::write(r.join("a"), "resolved").unwrap();
    run(r, MINI, &["add", "a"]);
    let other = copy(r);
    run(other.path(), MINI, &["rebase", "--continue"]);

    // Model an interruption after publishing the resolution, before
    // advancing the cursor. The last pick must run exactly once.
    let resolved = String::from_utf8(git(other.path(), &["rev-parse", "topic~1"])).unwrap();
    let checkpoint = r.join(".git/MINI_REBASE");
    let text = fs::read_to_string(&checkpoint).unwrap();
    let body = text
        .split_once('\n')
        .unwrap()
        .1
        .replacen(&"0".repeat(40), resolved.trim(), 1);
    let sum = hash_object(ObjectKind::Blob, body.as_bytes());
    fs::write(checkpoint, format!("{sum}\n{body}")).unwrap();
    // Create the same commit object locally with the original author's fields.
    let out = command(r, "git")
        .env("GIT_AUTHOR_NAME", "Original")
        .env("GIT_AUTHOR_DATE", "1600000000 +0530")
        .args(["commit", "-m", "second topic"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(git(r, &["rev-parse", "HEAD"]), resolved.as_bytes());
    run(r, MINI, &["rebase", "--continue"]);
    completed(r, other.path());
}
