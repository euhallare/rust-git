//! Compare local ref updates in disposable repositories with fixed timestamps.
mod common;
use common::*;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn compare_log(r: &Path, other: &Path, name: &str) {
    let file = format!(".git/logs/{name}");
    assert_eq!(
        fs::read_to_string(r.join(&file)).unwrap(),
        fs::read_to_string(other.join(file)).unwrap(),
        "{name}"
    );
    let args = ["reflog", "show", name];
    assert_eq!(run(r, MINI, &args), git(other, &args));
}

#[test]
fn recover_a_tip_and_reset_by_selector() {
    let dir = repo();
    let r = dir.path();
    let other = copy(r);
    let tip = git(r, &["rev-parse", "HEAD"]);
    for args in [
        &["reset", "--soft", "HEAD~1"][..],
        &["branch", "rescue", "HEAD@{1}"],
        &["reset", "--soft", "HEAD@{1}"],
    ] {
        run(r, MINI, args);
        git(other.path(), args);
        compare(r, other.path());
        for name in ["HEAD", "refs/heads/main"] {
            compare_log(r, other.path(), name);
        }
        if args[0] == "branch" {
            assert_eq!(run(r, MINI, &["rev-parse", "rescue"]), tip);
            compare_log(r, other.path(), "refs/heads/rescue");
            assert!(!git(r, &["diff", "--cached"]).is_empty());
        }
    }
    assert_eq!(git(r, &["rev-parse", "HEAD"]), tip);
    for spec in ["HEAD@{0}", "HEAD@{1}", "main@{2}~1", "refs/heads/main@{2}^"] {
        let args = ["rev-parse", spec];
        assert_eq!(run(r, MINI, &args), git(r, &args));
    }
    assert_eq!(
        run(r, MINI, &["reflog", "-n", "2"]),
        git(r, &["reflog", "-n", "2"])
    );
    assert_eq!(
        run(r, MINI, &["reflog", "show", "-n", "1", "main"]),
        git(r, &["reflog", "show", "-n", "1", "main"])
    );
}

#[test]
fn branch_lifecycle_detached_commits_and_same_tip_events() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    run(r, MINI, &["init"]);
    refused(r, &["reflog"]);
    let other = copy(r);
    for args in [
        &["add", "a"][..],
        &["commit", "-m", "first"],
        &["checkout", "-b", "topic/x"],
        &["reset", "--mixed"],
        &["branch", "-m", "topic/y"],
        &["checkout", "main"],
        &["branch", "-d", "topic/y"],
        &["branch", "topic/y"],
        &["checkout", "HEAD~0"],
        &["add", "a"],
        &["commit", "-m", "detached"],
        &["checkout", "main"],
    ] {
        if args[0] == "add" {
            for root in [r, other.path()] {
                fs::write(
                    root.join("a"),
                    if root.join(".git/logs").exists() {
                        "two"
                    } else {
                        "one"
                    },
                )
                .unwrap();
            }
        }
        run(r, MINI, args);
        git(other.path(), args);
        if args[0] == "add" {
            continue;
        }
        compare_log(r, other.path(), "HEAD");
        compare_log(r, other.path(), "refs/heads/main");
        for name in ["refs/heads/topic/x", "refs/heads/topic/y"] {
            let path = format!(".git/logs/{name}");
            if other.path().join(&path).exists() {
                compare_log(r, other.path(), name);
            } else {
                assert!(!r.join(path).exists());
            }
        }
    }
    git(r, &["fsck", "--strict"]);
}

#[test]
fn merges_log_once_and_conflicts_wait_for_completion() {
    for mode in ["fast", "clean", "abort", "continue"] {
        let dir = repo();
        let r = dir.path();
        git(r, &["checkout", "old"]);
        if mode != "fast" {
            let file = if mode == "clean" { "unique" } else { "a" };
            fs::write(r.join(file), "diverged").unwrap();
            git(r, &["add", "."]);
            git(r, &["commit", "-m", "ours"]);
        }
        let other = copy(r);
        let before = git(r, &["reflog"]);
        for (root, bin) in [(r, MINI), (other.path(), "git")] {
            let out = command(root, bin)
                .args(["merge", "-m", "joined", "main"])
                .output()
                .unwrap();
            if matches!(mode, "abort" | "continue") {
                assert!(!out.status.success());
                assert_eq!(git(root, &["reflog"]), before);
                if mode == "abort" {
                    run(root, bin, &["merge", "--abort"]);
                } else {
                    fs::write(root.join("a"), "resolved").unwrap();
                    run(root, bin, &["add", "a"]);
                    let out = command(root, bin)
                        .env("GIT_EDITOR", "true")
                        .args(["merge", "--continue"])
                        .output()
                        .unwrap();
                    assert!(out.status.success(), "{out:?}");
                }
            } else {
                assert!(out.status.success(), "{out:?}");
            }
        }
        compare_log(r, other.path(), "HEAD");
        compare_log(r, other.path(), "refs/heads/old");
        compare(r, other.path());
    }
}

#[test]
fn lock_and_parse_failures_leave_state_unchanged() {
    let dir = repo();
    let r = dir.path();
    for spec in [
        "HEAD@{}",
        "HEAD@{-1}",
        "HEAD@{2}",
        "missing@{0}",
        "HEAD@{18446744073709551616}",
        "@{0}",
        "HEAD@{1}bad",
    ] {
        refused(r, &["reset", "--hard", spec]);
    }
    for (lock, args) in [
        ("refs/heads/main", &["reset", "--hard", "old"][..]),
        ("HEAD", &["checkout", "old"]),
        ("HEAD", &["checkout", "-b", "fresh"]),
        ("refs/heads/old", &["branch", "-d", "old"]),
        ("refs/heads/main", &["branch", "-m", "renamed"]),
    ] {
        let path = r.join(format!(".git/logs/{lock}.lock"));
        fs::write(&path, "busy").unwrap();
        refused(r, args);
        fs::remove_file(path).unwrap();
    }
    let log = r.join(".git/logs/HEAD");
    fs::write(&log, format!("{}bad\n", fs::read_to_string(&log).unwrap())).unwrap();
    refused(r, &["reset", "--hard", "old"]);
    let out = command(r, MINI).arg("reflog").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("logs/HEAD at line 3"));
}

#[test]
fn absent_logs_and_path_operations() {
    let dir = repo();
    let r = dir.path();
    fs::remove_dir_all(r.join(".git/logs")).unwrap();
    assert!(run(r, MINI, &["reflog"]).is_empty());
    refused(r, &["rev-parse", "HEAD@{0}"]);
    compare_command(r, &["reset", "--", "a"]);
    run(r, MINI, &["restore", "a"]);
    run(r, MINI, &["rm", "--cached", "a"]);
    run(r, MINI, &["add", "a"]);
    assert!(!r.join(".git/logs").exists());
    let tip = git(r, &["rev-parse", "HEAD"]);
    let out = command(r, MINI)
        .env_remove("GIT_COMMITTER_NAME")
        .env_remove("GIT_COMMITTER_EMAIL")
        .args(["reset", "--hard", "old"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(run(r, MINI, &["rev-parse", "HEAD@{1}"]), tip);
    git(r, &["fsck", "--strict"]);
}

#[test]
fn reset_modes_and_detached_noops_match_git() {
    for mode in ["--mixed", "--soft", "--hard"] {
        let dir = repo();
        let r = dir.path();
        let other = copy(r);
        for args in [
            &["reset", mode, "HEAD~1"][..],
            &["checkout", "HEAD~0"],
            &["reset", mode, "HEAD"],
            &["checkout", "HEAD~0"],
            &["reset", mode, "HEAD@{2}"],
        ] {
            run(r, MINI, args);
            git(other.path(), args);
            compare_log(r, other.path(), "HEAD");
            compare_log(r, other.path(), "refs/heads/main");
            compare(r, other.path());
        }
    }
}

#[test]
fn invalid_selector_requires_explicit_path_separator() {
    let dir = repo();
    let r = dir.path();
    let name = "HEAD@{99}";
    fs::write(r.join(name), "staged").unwrap();
    git(r, &["add", name]);
    refused(r, &["reset", name]);
    compare_command(r, &["reset", "--", name]);
}

#[test]
fn preserve_log_bytes_and_reject_symlink_parent() {
    let dir = repo();
    let r = dir.path();
    let path = r.join(".git/logs/HEAD");
    let mut old = fs::read(&path).unwrap();
    let i = old.len() - 2;
    old[i] = 0xff;
    fs::write(&path, &old).unwrap();
    run(r, MINI, &["reset", "--soft", "HEAD~1"]);
    assert!(fs::read(&path).unwrap().starts_with(&old));
    let outside = tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), r.join(".git/logs/refs/heads/escape")).unwrap();
    let out = command(r, MINI)
        .args(["branch", "escape/name"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!r.join(".git/refs/heads/escape/name").exists());
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}
