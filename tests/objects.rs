//! Differential tests: every behavior is checked against the real `git` CLI.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const TEST_CONTENT_ID: &str = "d670460b4b4aece5915caf5c68d12f560a9fe3e4";
const EMPTY_BLOB_ID: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

fn mini_git(args: &[&str], cwd: &Path) -> Output {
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

fn stdout_trimmed(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn new_repo() -> TempDir {
    let tmp = tempdir().unwrap();
    assert!(mini_git(&["init"], tmp.path()).status.success());
    tmp
}

/// Inputs chosen to hit edge cases: empty, no newline, NUL bytes, non-ASCII, large.
fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let big: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    vec![
        ("empty", Vec::new()),
        ("text", b"hello world\n".to_vec()),
        ("no_newline", b"no trailing newline".to_vec()),
        ("binary_nul", vec![0, 1, 2, 0, 255, 254, 0]),
        ("unicode", "héllo → 世界\n".as_bytes().to_vec()),
        ("big", big),
    ]
}

#[test]
fn known_vectors() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("empty"), b"").unwrap();
    fs::write(tmp.path().join("t"), b"test content\n").unwrap();

    let empty = mini_git(&["hash-object", "empty"], tmp.path());
    let t = mini_git(&["hash-object", "t"], tmp.path());
    assert_eq!(stdout_trimmed(&empty), EMPTY_BLOB_ID);
    assert_eq!(stdout_trimmed(&t), TEST_CONTENT_ID);
}

#[test]
fn hash_matches_real_git_for_many_inputs() {
    let tmp = tempdir().unwrap();
    for (name, content) in samples() {
        fs::write(tmp.path().join(name), &content).unwrap();
        let ours = mini_git(&["hash-object", name], tmp.path());
        let theirs = git(&["hash-object", name], tmp.path());
        assert!(ours.status.success(), "{name}: {}", stderr(&ours));
        assert_eq!(
            stdout_trimmed(&ours),
            stdout_trimmed(&theirs),
            "sample {name}"
        );
    }
}

#[test]
fn objects_we_write_are_readable_by_real_git() {
    let repo = new_repo();
    for (name, content) in samples() {
        fs::write(repo.path().join(name), &content).unwrap();

        let written = mini_git(&["hash-object", "-w", name], repo.path());
        assert!(written.status.success(), "{name}: {}", stderr(&written));
        let id = stdout_trimmed(&written);

        let body = git(&["cat-file", "-p", &id], repo.path());
        assert!(body.status.success(), "{name}: {}", stderr(&body));
        assert_eq!(
            body.stdout, content,
            "git read back different bytes for {name}"
        );

        let kind = git(&["cat-file", "-t", &id], repo.path());
        assert_eq!(stdout_trimmed(&kind), "blob");
    }

    let fsck = git(&["fsck", "--strict"], repo.path());
    assert!(fsck.status.success(), "fsck failed: {}", stderr(&fsck));
}

#[test]
fn we_can_read_objects_written_by_real_git() {
    let repo = new_repo();
    for (name, content) in samples() {
        fs::write(repo.path().join(name), &content).unwrap();

        let written = git(&["hash-object", "-w", name], repo.path());
        assert!(written.status.success(), "{name}: {}", stderr(&written));
        let id = stdout_trimmed(&written);

        let ours = mini_git(&["cat-file", "-p", &id], repo.path());
        assert!(ours.status.success(), "{name}: {}", stderr(&ours));
        assert_eq!(
            ours.stdout, content,
            "we read back different bytes for {name}"
        );
    }
}

#[test]
fn object_lands_at_expected_path_and_is_read_only() {
    let repo = new_repo();
    fs::write(repo.path().join("t"), b"test content\n").unwrap();
    mini_git(&["hash-object", "-w", "t"], repo.path());

    let path = repo
        .path()
        .join(".git/objects/d6/70460b4b4aece5915caf5c68d12f560a9fe3e4");
    assert!(path.is_file(), "loose object not at {}", path.display());
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
}

#[test]
fn writing_the_same_content_twice_is_idempotent() {
    let repo = new_repo();
    fs::write(repo.path().join("t"), b"test content\n").unwrap();

    let first = mini_git(&["hash-object", "-w", "t"], repo.path());
    let second = mini_git(&["hash-object", "-w", "t"], repo.path());
    assert!(second.status.success(), "{}", stderr(&second));
    assert_eq!(stdout_trimmed(&first), stdout_trimmed(&second));
}

#[test]
fn cat_file_reports_missing_object() {
    let repo = new_repo();
    let out = mini_git(&["cat-file", "-p", &"0".repeat(40)], repo.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("not found"),
        "stderr: {}",
        stderr(&out)
    );
}

#[test]
fn cat_file_rejects_malformed_id() {
    let repo = new_repo();
    let out = mini_git(&["cat-file", "-p", "not-a-hash"], repo.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("invalid object id"),
        "stderr: {}",
        stderr(&out)
    );
}

#[test]
fn cat_file_detects_corruption() {
    let repo = new_repo();
    fs::write(repo.path().join("t"), b"test content\n").unwrap();
    mini_git(&["hash-object", "-w", "t"], repo.path());

    // Objects are read-only, so replace the file instead of writing in place.
    let path = repo
        .path()
        .join(".git/objects/d6/70460b4b4aece5915caf5c68d12f560a9fe3e4");
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"this is not zlib data").unwrap();

    let out = mini_git(&["cat-file", "-p", TEST_CONTENT_ID], repo.path());
    assert!(!out.status.success());
    assert!(stderr(&out).contains("corrupt"), "stderr: {}", stderr(&out));
}

#[test]
fn writing_outside_a_repository_fails() {
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("t"), b"x").unwrap();
    let out = mini_git(&["hash-object", "-w", "t"], tmp.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("not a git repository"),
        "stderr: {}",
        stderr(&out)
    );
}

#[test]
fn cat_file_type_and_size_match_git() {
    let repo = new_repo();
    fs::write(repo.path().join("t"), b"test content\n").unwrap();
    let blob = stdout_trimmed(&mini_git(&["hash-object", "-w", "t"], repo.path()));

    // A tree and a commit (made by real git) cover the other readable kinds.
    let add = git(&["add", "t"], repo.path());
    assert!(add.status.success(), "{}", stderr(&add));
    let tree = stdout_trimmed(&git(&["write-tree"], repo.path()));
    let commit = Command::new("git")
        .args(["commit-tree", &tree, "-m", "x"])
        .current_dir(repo.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@x.y")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@x.y")
        .output()
        .unwrap();
    let commit = stdout_trimmed(&commit);

    for id in [&blob, &tree, &commit] {
        for flag in ["-t", "-s"] {
            let ours = mini_git(&["cat-file", flag, id], repo.path());
            let theirs = git(&["cat-file", flag, id], repo.path());
            assert!(ours.status.success(), "{flag} {id}: {}", stderr(&ours));
            assert_eq!(ours.stdout, theirs.stdout, "cat-file {flag} {id}");
        }
    }
}

#[test]
fn cat_file_requires_exactly_one_mode() {
    let repo = new_repo();
    let id = "0".repeat(40);
    assert!(!mini_git(&["cat-file", &id], repo.path()).status.success());
    assert!(
        !mini_git(&["cat-file", "-p", "-t", &id], repo.path())
            .status
            .success()
    );
}
