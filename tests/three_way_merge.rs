//! Run the same diverged histories through Git and mini-git with fixed metadata.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};
use tempfile::{TempDir, tempdir};

const MINI: &str = env!("CARGO_BIN_EXE_mini-git");
const GIT: &str = "git";

fn run(root: &Path, bin: &str, args: &[&str], success: bool) -> Output {
    let mut cmd = Command::new(bin);
    // Keep background maintenance from racing copy() in .git/objects.
    if bin == GIT {
        cmd.args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
    }
    let out = cmd
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("GIT_EDITOR", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Grace")
        .env("GIT_COMMITTER_EMAIL", "grace@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .output()
        .unwrap();
    assert_eq!(out.status.success(), success, "{bin} {args:?}: {out:?}");
    out
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    run(root, GIT, args, true).stdout
}

fn mini(root: &Path, args: &[&str]) -> Vec<u8> {
    run(root, MINI, args, true).stdout
}

fn put(root: &Path, path: &str, data: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn commit(root: &Path, msg: &str) {
    git(root, &["add", "."]);
    git(root, &["commit", "--allow-empty", "-m", msg]);
}

fn diverge(
    base: impl FnOnce(&Path),
    ours: impl FnOnce(&Path),
    theirs: impl FnOnce(&Path),
) -> TempDir {
    let repo = tempdir().unwrap();
    let root = repo.path();
    mini(root, &["init"]);
    base(root);
    commit(root, "base");
    git(root, &["checkout", "-b", "feature"]);
    theirs(root);
    commit(root, "theirs");
    git(root, &["checkout", "main"]);
    ours(root);
    commit(root, "ours");
    repo
}

fn copy(repo: &Path) -> TempDir {
    let dir = tempdir().unwrap();
    assert!(
        Command::new("cp")
            .arg("-a")
            .arg(repo.join("."))
            .arg(dir.path())
            .status()
            .unwrap()
            .success()
    );
    dir
}

fn compare(a: &Path, b: &Path) {
    for args in [
        &["rev-parse", "HEAD"][..],
        &["ls-files", "--stage"],
        &["ls-files", "-u"],
        &["status", "--porcelain"],
    ] {
        assert_eq!(git(a, args), git(b, args), "{args:?}");
    }
    assert_eq!(mini(a, &["status"]), git(b, &["status", "--porcelain"]));
    let diff = Command::new("diff")
        .args(["-r", "--no-dereference", "-x", ".git"])
        .arg(a)
        .arg(b)
        .output()
        .unwrap();
    assert!(diff.status.success(), "{diff:?}");
}

fn completed(a: &Path, b: &Path) {
    compare(a, b);
    assert_eq!(
        git(a, &["rev-parse", "HEAD^1", "HEAD^2", "HEAD^{tree}"]),
        git(b, &["rev-parse", "HEAD^1", "HEAD^2", "HEAD^{tree}"])
    );
    git(a, &["fsck", "--strict"]);
    for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "AUTO_MERGE"] {
        assert!(!a.join(".git").join(name).exists());
    }
}

#[test]
fn combines_text_mode_and_path_changes_preserving_local_work() {
    let repo = diverge(
        |r| {
            put(r, "file", b"first\nkeep\nlast");
            put(r, "script", b"echo base\n");
            put(r, "remove", b"gone");
            put(r, "local", b"base");
        },
        |r| {
            put(r, "file", b"new\nfirst\nkeep\nlast");
            put(r, "same", b"same");
            fs::set_permissions(r.join("script"), fs::Permissions::from_mode(0o755)).unwrap();
        },
        |r| {
            put(r, "file", b"first\nkeep\nchanged");
            put(r, "same", b"same");
            put(r, "script", b"echo changed\n");
            put(r, "dir/new", b"new");
            fs::remove_file(r.join("remove")).unwrap();
            symlink("script", r.join("link")).unwrap();
        },
    );
    let r = repo.path();
    put(r, "local", b"unstaged");
    put(r, "untracked", b"mine");
    let other = copy(r);
    let args = ["merge", "--no-ff", "-m", "custom", "feature"];
    mini(r, &args);
    git(other.path(), &args);
    completed(r, other.path());
    assert_eq!(
        fs::read(r.join("file")).unwrap(),
        b"new\nfirst\nkeep\nchanged"
    );
    assert_ne!(
        fs::metadata(r.join("script")).unwrap().permissions().mode() & 0o100,
        0
    );
}

#[test]
fn identical_edits_still_create_a_merge_commit() {
    let edit = |r: &Path| put(r, "f", b"same");
    let repo = diverge(|r| put(r, "f", b"base"), edit, edit);
    let r = repo.path();
    let other = copy(r);
    mini(r, &["merge", "feature"]);
    git(other.path(), &["merge", "feature"]);
    completed(r, other.path());
}

fn conflicts() -> TempDir {
    diverge(
        |r| {
            put(r, "dir/text", b"top\nbase\ntail");
            put(r, "bin", b"\0base");
            put(r, "ud", b"ud base");
            put(r, "du", b"du base");
            symlink("base", r.join("link")).unwrap();
        },
        |r| {
            put(r, "dir/text", b"top\nours\ntail");
            put(r, "bin", b"\0ours");
            put(r, "aa", b"common\nleft");
            put(r, "ud", b"modified on main");
            fs::remove_file(r.join("du")).unwrap();
            fs::remove_file(r.join("link")).unwrap();
            symlink("ours", r.join("link")).unwrap();
        },
        |r| {
            put(r, "dir/text", b"top\ntheirs\ntail");
            put(r, "bin", b"\0theirs");
            put(r, "aa", b"common\nright");
            put(r, "du", b"modified on feature");
            put(r, "clean", b"staged\n");
            fs::remove_file(r.join("ud")).unwrap();
            fs::remove_file(r.join("link")).unwrap();
            symlink("theirs", r.join("link")).unwrap();
        },
    )
}

#[test]
fn conflict_stages_markers_and_resolutions_match_git() {
    let repo = conflicts();
    let r = repo.path();
    let other = copy(r);
    let g = other.path();
    let before = git(r, &["rev-parse", "HEAD"]);
    for (root, bin) in [(r, MINI), (g, GIT)] {
        run(root, bin, &["merge", "feature"], false);
        assert_eq!(git(root, &["rev-parse", "HEAD"]), before);
    }
    compare(r, g);
    for path in [".git/MERGE_HEAD", ".git/MERGE_MSG"] {
        assert_eq!(
            fs::read(r.join(path)).unwrap(),
            fs::read(g.join(path)).unwrap()
        );
    }
    assert_eq!(
        mini(r, &["diff", "--cached"]),
        git(g, &["diff", "--cached"])
    );
    assert_eq!(mini(r, &["diff", "dir"]), b"* Unmerged path dir/text\n");
    for args in [
        &["write-tree"][..],
        &["commit", "-m", "too soon"],
        &["merge", "feature"],
        &["checkout", "feature"],
        &["checkout", "-b", "lost"],
    ] {
        refused(r, args);
    }
    // Resolve one file, leaving other conflicts untouched. Then choose
    // deletion for two paths and keep the working version for the rest.
    for (root, bin) in [(r, MINI), (g, GIT)] {
        put(root, "dir/text", b"chosen\n");
        run(root, bin, &["add", "dir"], true);
    }
    compare(r, g);
    for (root, bin) in [(r, MINI), (g, GIT)] {
        for path in ["du", "ud"] {
            fs::remove_file(root.join(path)).unwrap();
        }
        put(root, "aa", b"resolved");
        run(root, bin, &["add", "du", "ud", "aa", "bin", "link"], true);
    }
    compare(r, g);
    assert!(git(r, &["ls-files", "-u"]).is_empty());
    refused(r, &["checkout", "feature"]);
    refused(r, &["commit", "-m", " "]);
    put(r, ".git/refs/heads/main.lock", b"");
    refused(r, &["commit", "-m", "resolve"]);
    fs::remove_file(r.join(".git/refs/heads/main.lock")).unwrap();
    mini(r, &["commit", "-m", "resolve"]);
    git(g, &["commit", "-m", "resolve"]);
    completed(r, g);
}

#[test]
fn resolve_gits_index_and_commit_unchanged_tree() {
    let repo = diverge(
        |r| put(r, "file", b"base"),
        |r| put(r, "file", b"ours"),
        |r| put(r, "file", b"theirs"),
    );
    let r = repo.path();
    run(r, GIT, &["merge", "feature"], false);
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), GIT)] {
        put(root, "file", b"ours");
        run(root, bin, &["add", "."], true);
        run(root, bin, &["commit", "-m", "keep ours"], true);
    }
    completed(r, other.path());
}

/// Compare even the raw index and pending merge state, not just staged files.
fn refused(root: &Path, args: &[&str]) {
    let before = copy(root);
    run(root, MINI, args, false);
    let diff = Command::new("diff")
        .args(["-r", "--no-dereference", "-x", "objects"])
        .arg(before.path())
        .arg(root)
        .output()
        .unwrap();
    assert!(diff.status.success(), "{args:?}: {diff:?}");
}

#[test]
fn refuse_local_work_and_blocked_parents_before_writing_any_path() {
    let repo = diverge(
        |r| put(r, "a", b"base"),
        |r| put(r, "local", b"ours"),
        |r| {
            put(r, "a", b"target");
            put(r, "z/nested", b"new");
        },
    );
    let external = tempdir().unwrap();
    for case in [
        "staged",
        "dirty",
        "untracked",
        "parent",
        "directory",
        "symlink",
        "index lock",
        "ref lock",
    ] {
        let test = copy(repo.path());
        let r = test.path();
        match case {
            "staged" => {
                put(r, "local", b"staged");
                mini(r, &["add", "local"]);
            }
            "dirty" => put(r, "a", b"my work"),
            "untracked" => put(r, "z/nested", b"my work"),
            "parent" => put(r, "z", b"my work"),
            "directory" => put(r, "z/nested/file", b"my work"),
            "symlink" => symlink(external.path(), r.join("z")).unwrap(),
            "index lock" => put(r, ".git/index.lock", b""),
            "ref lock" => put(r, ".git/refs/heads/main.lock", b""),
            _ => unreachable!(),
        }
        refused(r, &["merge", "feature"]);
    }
    assert!(!external.path().join("nested").exists());
}

#[test]
fn unsupported_file_layouts_leave_repo_untouched() {
    let repo = diverge(
        |_| {},
        |r| put(r, "x", b"file"),
        |r| put(r, "x/y", b"child"),
    );
    refused(repo.path(), &["merge", "feature"]);
    let repo = diverge(
        |_| {},
        |r| put(r, "x", b"file"),
        |r| symlink("dest", r.join("x")).unwrap(),
    );
    refused(repo.path(), &["merge", "feature"]);
}

#[test]
fn adjacent_overlapping_and_end_of_file_edits_match_git() {
    // One common line separates independent edits. Touching edits, competing
    // insertions, and overlapping deletions need a choice from the user.
    let cases = [
        ["a\nb\nc\n", "A\nb\nc\n", "a\nB\nc\n"],
        ["a\nb\nc\n", "b\nc\n", "a\nc\n"],
        ["a\nb\nc\n", "A\nb\nC\n", "AA\nb\nCC\n"],
        ["a\nb\nc\n", "A\nb\nC\n", "A\nB\nc\n"],
        ["a\nb\n", "a\nb\nleft", "a\nb\nright"],
        ["a\nb\nc", "a\nb\nours", "a\nb\ntheirs\n"],
        ["a\nb\nc\n", "a\nb\n", "a\nb\nC\n"],
        ["a\r\nb\r\n", "a\r\nleft\r\n", "a\r\nright\r\n"],
        ["a\nb\nc\n", "A\nb\nc\n", "a\nb\nC\n"],
        [
            "a\nb\nc\nd\ne\nf\ng\n",
            "A\nb\nc\nd\ne\nf\nG\n",
            "Z\nb\nc\nd\ne\nf\nH\n",
        ],
        ["a\nb\nc\n", "a\nleft\nb\nc\n", "a\nright\nb\nc\n"],
    ];
    let write_side = |r: &Path, side: usize| {
        for (n, versions) in cases.iter().enumerate() {
            put(r, &format!("file-{n}"), versions[side].as_bytes());
        }
    };
    let repo = diverge(
        |r| write_side(r, 0),
        |r| write_side(r, 1),
        |r| write_side(r, 2),
    );
    let other = copy(repo.path());
    for (root, bin) in [(repo.path(), MINI), (other.path(), GIT)] {
        run(root, bin, &["merge", "-m", "custom", "feature"], false);
    }
    compare(repo.path(), other.path());
    assert_eq!(
        fs::read(repo.path().join(".git/MERGE_MSG")).unwrap(),
        fs::read(other.path().join(".git/MERGE_MSG")).unwrap()
    );
}

#[test]
fn unrelated_and_criss_cross_histories_are_refused() {
    let repo = diverge(|_| {}, |_| {}, |_| {});
    let r = repo.path();
    let make = |args: &[&str]| String::from_utf8(git(r, args)).unwrap().trim().to_owned();
    let unrelated = make(&["commit-tree", "HEAD^{tree}", "-m", "other"]);
    refused(r, &["merge", &unrelated]);
    let left = make(&[
        "commit-tree",
        "HEAD^{tree}",
        "-p",
        "main",
        "-p",
        "feature",
        "-m",
        "left",
    ]);
    let right = make(&[
        "commit-tree",
        "HEAD^{tree}",
        "-p",
        "feature",
        "-p",
        "main",
        "-m",
        "right",
    ]);
    git(r, &["update-ref", "refs/heads/main", &left]);
    assert_eq!(
        make(&["merge-base", "--all", &left, &right])
            .lines()
            .count(),
        2
    );
    refused(r, &["merge", &right]);
}

#[test]
fn reject_changed_gitlinks_and_protect_local_conflict_edits() {
    let repo = diverge(|_| {}, |_| {}, |_| {});
    let r = repo.path();
    git(r, &["checkout", "feature"]);
    let target = String::from_utf8(git(r, &["rev-parse", "HEAD"])).unwrap();
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            target.trim(),
            "sub",
        ],
    );
    git(r, &["commit", "-m", "add gitlink"]);
    git(r, &["checkout", "main"]);
    refused(r, &["merge", "feature"]);

    let repo = conflicts();
    let r = repo.path();
    put(r, "bin", b"\0local");
    refused(r, &["merge", "feature"]);
    git(r, &["checkout", "--", "bin"]);
    put(r, ".git/MERGE_MSG.lock", b"locked");
    refused(r, &["merge", "feature"]);
}

#[test]
fn repeated_lines_align_like_git() {
    // Each character stands for one line. The first case has several
    // possible alignments. The second must retain two separate conflicts.
    let cases = [
        ["BBDAAAABBBADDCAD", "BBDAXXAABBYYXDCAD", "BYDXAAABBADDCAD"],
        ["CBCBCDDDBDBDCADB", "CBCBCYZDBDBDYADB", "CCBDDDBDBXZADB"],
    ];
    let write_side = |root: &Path, side: usize| {
        for (i, versions) in cases.iter().enumerate() {
            let data: Vec<u8> = versions[side].bytes().flat_map(|c| [c, b'\n']).collect();
            put(root, &format!("repeated-{i}"), &data);
        }
        // No rare anchor, so this uses the Myers fallback.
        let mut lines = vec!["line\n"; 100];
        if side > 0 {
            lines[side * 30] = "change\n";
        }
        put(root, "common", lines.concat().as_bytes());
    };
    let repo = diverge(
        |r| write_side(r, 0),
        |r| write_side(r, 1),
        |r| write_side(r, 2),
    );
    let other = copy(repo.path());
    run(repo.path(), MINI, &["merge", "feature"], false);
    run(other.path(), GIT, &["merge", "feature"], false);
    compare(repo.path(), other.path());
}

fn compare_recovery(a: &Path, b: &Path) {
    compare(a, b);
    for name in ["ORIG_HEAD", "MERGE_HEAD", "MERGE_MSG"] {
        let state = |r: &Path| fs::read(r.join(".git").join(name)).ok();
        assert_eq!(state(a), state(b), "{name}");
    }
    git(a, &["fsck", "--strict"]);
}

#[test]
fn abort_restores_all_conflict_kinds_and_preserves_unrelated_edits() {
    for partial in [false, true] {
        let repo = conflicts();
        let r = repo.path();
        put(r, "local", b"base");
        commit(r, "local file");
        put(r, "local", b"unrelated unstaged edit");
        put(r, "untracked", b"mine");
        let other = copy(r);
        for (root, bin) in [(r, MINI), (other.path(), GIT)] {
            run(root, bin, &["merge", "feature"], false);
            if partial {
                put(root, "dir/text", b"resolved");
                fs::remove_file(root.join("ud")).unwrap();
                run(root, bin, &["add", "dir/text", "ud"], true);
            }
            run(root, bin, &["merge", "--abort"], true);
        }
        compare_recovery(r, other.path());
        assert_eq!(
            fs::read(r.join("local")).unwrap(),
            b"unrelated unstaged edit"
        );
        assert_eq!(fs::read(r.join("untracked")).unwrap(), b"mine");
        refused(r, &["merge", "--abort"]);
    }
}

#[test]
fn abort_undoes_clean_edits_and_deletions_even_without_orig_head() {
    let repo = diverge(
        |r| {
            put(r, "f", b"base");
            put(r, "removed", b"original");
            put(r, "edit", b"original");
        },
        |r| put(r, "f", b"ours"),
        |r| {
            put(r, "f", b"theirs");
            put(r, "edit", b"changed");
            fs::remove_file(r.join("removed")).unwrap();
        },
    );
    let r = repo.path();
    // Merge separately so Git's stat cache refers to the working files
    // in its own repository when checking staged edits during abort.
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), GIT)] {
        run(root, bin, &["merge", "feature"], false);
        fs::remove_file(root.join(".git/ORIG_HEAD")).unwrap();
        run(root, bin, &["merge", "--abort"], true);
    }
    compare_recovery(r, other.path());
}

#[test]
fn abort_refuses_edits_after_staging_and_retries_after_locks_clear() {
    let repo = conflicts();
    let r = repo.path();
    run(r, MINI, &["merge", "feature"], false);
    put(r, "dir/text", b"resolved");
    mini(r, &["add", "dir/text"]);
    put(r, "dir/text", b"more work");
    let other = copy(r);
    run(other.path(), GIT, &["merge", "--abort"], false);
    refused(r, &["merge", "--abort"]);
    put(r, "dir/text", b"resolved");
    for name in [
        "index.lock",
        "ORIG_HEAD.lock",
        "MERGE_HEAD.lock",
        "refs/heads/main.lock",
    ] {
        let lock = r.join(".git").join(name);
        fs::write(&lock, b"held").unwrap();
        refused(r, &["merge", "--abort"]);
        fs::remove_file(lock).unwrap();
    }
    mini(r, &["merge", "--abort"]);
    assert_eq!(fs::read(r.join("dir/text")).unwrap(), b"top\nours\ntail");
}

#[test]
fn continue_uses_saved_message_and_preserves_pending_state_on_failure() {
    let repo = conflicts();
    let r = repo.path();
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), GIT)] {
        run(
            root,
            bin,
            &["merge", "-m", "Custom title\n\nMore detail", "feature"],
            false,
        );
        if bin == MINI {
            refused(root, &["merge", "--continue"]);
            refused(root, &["reset", "--soft", "HEAD~1"]);
        }
        put(root, "dir/text", b"resolved");
        put(root, "aa", b"chosen");
        fs::remove_file(root.join("ud")).unwrap();
        fs::remove_file(root.join("du")).unwrap();
        run(root, bin, &["add", "."], true);
        if bin == MINI {
            refused(root, &["reset", "--soft"]);
            let msg = root.join(".git/MERGE_MSG");
            let saved = fs::read(&msg).unwrap();
            fs::write(&msg, b"\n# empty\n").unwrap();
            refused(root, &["merge", "--continue"]);
            fs::write(&msg, saved).unwrap();
            let lock = root.join(".git/refs/heads/main.lock");
            fs::write(&lock, b"held").unwrap();
            refused(root, &["merge", "--continue"]);
            fs::remove_file(lock).unwrap();
        }
        run(root, bin, &["merge", "--continue"], true);
    }
    completed(r, other.path());
    compare_recovery(r, other.path());
    refused(r, &["merge", "--continue"]);
}

#[test]
fn continue_on_git_merge_allows_same_tree_as_head() {
    let repo = diverge(
        |r| put(r, "f", b"base"),
        |r| put(r, "f", b"ours"),
        |r| put(r, "f", b"theirs"),
    );
    let r = repo.path();
    run(r, GIT, &["merge", "feature"], false);
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), GIT)] {
        put(root, "f", b"ours");
        run(root, bin, &["add", "f"], true);
        run(root, bin, &["merge", "--continue"], true);
    }
    completed(r, other.path());
}

#[test]
fn path_reset_preserves_pending_merge_and_whole_resets_end_it() {
    let repo = conflicts();
    let r = repo.path();
    run(r, MINI, &["merge", "feature"], false);
    let other = copy(r);
    for args in [
        &["reset", "--", "dir"][..],
        &["reset", "HEAD", "du", "clean"],
    ] {
        mini(r, args);
        git(other.path(), args);
        compare_recovery(r, other.path());
        assert!(r.join(".git/MERGE_HEAD").exists());
    }
    for mode in ["--mixed", "--hard"] {
        let a = copy(r);
        let b = copy(r);
        mini(a.path(), &["reset", mode]);
        git(b.path(), &["reset", mode]);
        compare_recovery(a.path(), b.path());
        assert!(!a.path().join(".git/MERGE_HEAD").exists());
    }
}

#[test]
fn invalid_recovery_combinations_and_missing_state_are_rejected() {
    let repo = conflicts();
    let r = repo.path();
    refused(r, &["merge", "--abort"]);
    refused(r, &["merge", "--continue"]);
    run(r, MINI, &["merge", "feature"], false);
    for flag in ["--abort", "--continue"] {
        for arg in ["--no-ff", "feature", "--message=test"] {
            refused(r, &["merge", flag, arg]);
        }
    }
    refused(r, &["merge", "--abort", "--continue"]);
    put(r, ".git/MERGE_HEAD", b"invalid\n");
    refused(r, &["merge", "--abort"]);
    refused(r, &["merge", "--continue"]);
}

#[test]
fn recovery_rejects_linked_messages_and_redacts_malformed_metadata() {
    let repo = conflicts();
    let r = repo.path();
    run(r, MINI, &["merge", "feature"], false);
    mini(r, &["add", "."]);
    // Synthetic fixture only. A linked message must never become commit data.
    let outside = tempdir().unwrap();
    put(outside.path(), "message", b"private-fixture");
    fs::remove_file(r.join(".git/MERGE_MSG")).unwrap();
    symlink(outside.path().join("message"), r.join(".git/MERGE_MSG")).unwrap();
    refused(r, &["merge", "--continue"]);
    fs::remove_file(r.join(".git/MERGE_MSG")).unwrap();
    put(r, ".git/MERGE_MSG", b"normal");
    put(r, ".git/MERGE_HEAD", b"private-fixture");
    let output = run(r, MINI, &["merge", "--continue"], false);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-fixture"));
    assert!(output.stdout.is_empty());
}

#[test]
fn abort_with_only_unresolved_files_restores_untouched_versions() {
    let repo = conflicts();
    let r = repo.path();
    let other = copy(r);
    for (root, bin) in [(r, MINI), (other.path(), GIT)] {
        run(root, bin, &["merge", "feature"], false);
        put(root, "dir/text", b"unfinished resolution");
        run(root, bin, &["merge", "--abort"], true);
    }
    compare_recovery(r, other.path());
}

#[test]
fn staged_renames_match_git() {
    let repo = tempdir().unwrap();
    let r = repo.path();
    mini(r, &["init"]);
    for (i, data) in [
        b"aa\nbb\n".as_slice(),
        b"cc\ndd\n",
        b"ee\nff\n",
        b"",
        b"\0abc",
        b"copy",
        b"copy",
        b"stay",
    ]
    .iter()
    .enumerate()
    {
        put(r, &format!("old {i}"), data);
    }
    commit(r, "base");
    for i in 0..7 {
        fs::rename(r.join(format!("old {i}")), r.join(format!("new{i}"))).unwrap();
    }
    put(r, "new0", b"aa\nzzz\n");
    put(r, "new1", b"cc\nzz\n");
    put(r, "new2", b"ee\nz\n");
    put(r, "copy", b"stay");
    git(r, &["add", "."]);
    put(r, "new1", b"later");
    assert_eq!(
        mini(r, &["status"]),
        git(r, &["status", "--porcelain", "--find-renames"])
    );
    for filter in [vec![], vec!["old 1"], vec!["new1"], vec!["old 1", "new1"]] {
        let mut args = vec!["diff", "--cached", "-U0"];
        args.extend(filter);
        let actual = mini(r, &args);
        args.insert(3, "--");
        args.insert(2, "--find-renames");
        let expected = git(r, &args);
        assert_eq!(
            String::from_utf8_lossy(&actual),
            String::from_utf8_lossy(&expected)
        );
    }
}

#[test]
fn merge_renames_match_git() {
    for case in ["edit", "delete", "diverge", "add", "overlap", "same"] {
        let repo = diverge(
            |r| put(r, "old", b"one\ntwo\nthree\nfour\n"),
            |r| match case {
                "delete" => fs::remove_file(r.join("old")).unwrap(),
                "diverge" => fs::rename(r.join("old"), r.join("other")).unwrap(),
                "add" => put(r, "new", b"other\n"),
                "overlap" => put(r, "old", b"ours\ntwo\nthree\nfour\n"),
                "same" => fs::rename(r.join("old"), r.join("new")).unwrap(),
                _ => put(r, "old", b"one\ntwo\nthree\nlast\n"),
            },
            |r| {
                fs::rename(r.join("old"), r.join("new")).unwrap();
                if matches!(case, "edit" | "overlap" | "same") {
                    put(r, "new", b"first\ntwo\nthree\nfour\n");
                }
            },
        );
        for reverse in [false, true] {
            let a = copy(repo.path());
            let r = a.path();
            if reverse {
                git(r, &["checkout", "feature"]);
            }
            let b = copy(r);
            let args = [
                "merge",
                "-m",
                "merge",
                if reverse { "main" } else { "feature" },
            ];
            let clean = matches!(case, "edit" | "same");
            run(b.path(), GIT, &args, clean);
            run(r, MINI, &args, clean);
            if clean {
                completed(r, b.path());
                continue;
            }
            compare(r, b.path());
            let resolution = copy(r);
            put(resolution.path(), "new", b"resolved\n");
            mini(resolution.path(), &["add", "."]);
            mini(resolution.path(), &["merge", "--continue"]);
            git(resolution.path(), &["fsck", "--strict"]);
            mini(r, &["merge", "--abort"]);
            git(b.path(), &["merge", "--abort"]);
            compare(r, b.path());
        }
    }
}

#[test]
fn rename_destination_obstruction_preserves_checkout() {
    let repo = diverge(
        |r| put(r, "old", b"base\n"),
        |r| put(r, "old", b"edited\n"),
        |r| fs::rename(r.join("old"), r.join("new")).unwrap(),
    );
    let r = repo.path();
    put(r, "new", b"untracked");
    let before = copy(r);
    run(r, MINI, &["merge", "feature"], false);
    compare(r, before.path());
    assert!(!r.join(".git/MERGE_HEAD").exists());
}

#[test]
fn two_sources_renamed_to_one_destination() {
    let repo = diverge(
        |r| {
            put(r, "a", b"left\n");
            put(r, "b", b"right\n");
        },
        |r| fs::rename(r.join("a"), r.join("new")).unwrap(),
        |r| fs::rename(r.join("b"), r.join("new")).unwrap(),
    );
    let r = repo.path();
    let other = copy(r);
    run(r, MINI, &["merge", "feature"], false);
    run(other.path(), GIT, &["merge", "feature"], false);
    compare(r, other.path());
}
