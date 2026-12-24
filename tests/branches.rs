//! Differential tests for revisions, `branch`, `merge-base`, `merge` and
//! `log <rev>`, checked against the real `git` CLI.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use mini_git::object::{ObjectKind, hash_object};
use tempfile::{TempDir, tempdir};

const DATE: &str = "1700000000 +0000";

fn isolated<'a>(cmd: &'a mut Command, date: &str) -> &'a mut Command {
    cmd.env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_NAME", "Grace Hopper")
        .env("GIT_COMMITTER_EMAIL", "grace@example.com")
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_MERGE_AUTOEDIT", "no")
}

fn mini_git_at(args: &[&str], cwd: &Path, date: &str) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mini-git"));
    cmd.args(args).current_dir(cwd);
    isolated(&mut cmd, date).output().unwrap()
}

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    mini_git_at(args, cwd, DATE)
}

fn git_at(args: &[&str], cwd: &Path, date: &str) -> Output {
    let mut cmd = Command::new("git");
    // Keep background maintenance from racing copy_repo() in .git/objects.
    cmd.args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
    cmd.args(args).current_dir(cwd);
    isolated(&mut cmd, date).output().unwrap()
}

fn git(args: &[&str], cwd: &Path) -> Output {
    git_at(args, cwd, DATE)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn ok_stdout(out: &Output) -> String {
    assert!(out.status.success(), "command failed: {}", stderr(out));
    stdout(out).trim().to_owned()
}

fn new_repo() -> TempDir {
    let tmp = tempdir().unwrap();
    ok_stdout(&mini_git(&["init"], tmp.path()));
    tmp
}

fn put(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn commit_all(root: &Path, message: &str) -> String {
    ok_stdout(&mini_git(&["add", "."], root));
    ok_stdout(&mini_git(&["commit", "-m", message], root));
    ok_stdout(&git(&["rev-parse", "HEAD"], root))
}

fn head(root: &Path) -> String {
    ok_stdout(&git(&["rev-parse", "HEAD"], root))
}

/// Runs the same read-only query in ours and git: both must fail, or both
/// must succeed with identical output.
fn assert_same_query(root: &Path, ours: &[&str], theirs: &[&str]) {
    let a = mini_git(ours, root);
    let b = git(theirs, root);
    assert_eq!(
        a.status.success(),
        b.status.success(),
        "{ours:?}: ours {} / git {}\nours: {}{}\ngit: {}{}",
        a.status,
        b.status,
        stdout(&a),
        stderr(&a),
        stdout(&b),
        stderr(&b)
    );
    if a.status.success() {
        assert_eq!(stdout(&a), stdout(&b), "{ours:?} differs");
    }
}

/// Commits `tree` with git plumbing, so any parent shape can be built.
fn commit_tree(root: &Path, tree: &str, parents: &[&str], message: &str, date: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    for parent in parents {
        args.push("-p");
        args.push(parent);
    }
    args.extend_from_slice(&["-m", message]);
    ok_stdout(&git_at(&args, root, date))
}

/// A history with a merge, nested and plain branches and two kinds of tags:
///
/// ```text
/// A <- B <- M   (main, HEAD)       B = topic/x = lw (lightweight tag)
///  \       /
///   <- C <-      (feature)         C = ann (annotated tag)
/// ```
struct Graph {
    repo: TempDir,
    a: String,
    b: String,
    c: String,
    m: String,
}

fn branchy_history() -> Graph {
    let repo = new_repo();
    let root = repo.path();
    put(root, "f", b"x\n");
    ok_stdout(&mini_git(&["add", "f"], root));
    let tree = ok_stdout(&mini_git(&["write-tree"], root));

    let a = commit_tree(root, &tree, &[], "root", "1700000000 +0000");
    let b = commit_tree(root, &tree, &[&a], "left", "1700001000 +0000");
    let c = commit_tree(root, &tree, &[&a], "right", "1700002000 +0000");
    let m = commit_tree(root, &tree, &[&b, &c], "merge", "1700003000 +0000");
    for (name, id) in [("main", &m), ("feature", &c), ("topic/x", &b)] {
        ok_stdout(&git(
            &["update-ref", &format!("refs/heads/{name}"), id],
            root,
        ));
    }
    ok_stdout(&git(&["tag", "lw", &b], root));
    ok_stdout(&git(&["tag", "-a", "-m", "annotated", "ann", &c], root));
    Graph { repo, a, b, c, m }
}

#[test]
fn rev_parse_matches_git_for_many_spellings() {
    let g = branchy_history();
    let root = g.repo.path();
    let upper = g.m[..8].to_uppercase();
    let specs: Vec<String> = [
        "HEAD",
        "HEAD^",
        "HEAD^1",
        "HEAD^2",
        "HEAD^0",
        "HEAD~0",
        "HEAD~",
        "HEAD~1",
        "HEAD~2",
        "HEAD~3",
        "HEAD^2^",
        "HEAD^1^",
        "HEAD^^",
        "HEAD~1^",
        "HEAD~1^2",
        "HEAD^3",
        "HEAD~10",
        "HEAD^2~1",
        "main",
        "main^^",
        "main~2",
        "main^2",
        "feature",
        "feature^",
        "feature~1",
        "refs/heads/feature",
        "heads/feature",
        "topic/x",
        "topic/x^",
        "lw",
        "tags/lw",
        "refs/tags/lw",
        "lw^",
        "ann",
        "ann^",
        "ann^0",
        "ann~1",
        "ann^2",
        "nope",
        "HEAD^x",
        "HEAD~x",
        "main..feature",
        "refs/heads/../x",
        "",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([
        g.m.clone(),
        g.m[..7].to_owned(),
        g.m[..12].to_owned(),
        g.m[..4].to_owned(),
        upper,
        format!("{}^2", &g.m[..10]),
        g.a.clone(),
        g.a[..9].to_owned(),
        format!("{}~1", g.c),
    ])
    .collect();

    for spec in &specs {
        assert_same_query(
            root,
            &["rev-parse", spec],
            &["rev-parse", "--verify", "--quiet", spec],
        );
    }
    // sanity: a few concrete answers
    assert_eq!(ok_stdout(&mini_git(&["rev-parse", "HEAD^2"], root)), g.c);
    assert_eq!(ok_stdout(&mini_git(&["rev-parse", "main~2"], root)), g.a);
    assert_eq!(ok_stdout(&mini_git(&["rev-parse", "lw"], root)), g.b);
    assert_eq!(ok_stdout(&mini_git(&["rev-parse", "ann^0"], root)), g.c);
}

#[test]
fn rev_parse_short_and_abbrev_ref() {
    let g = branchy_history();
    let root = g.repo.path();
    ok_stdout(&mini_git(&["checkout", "feature"], root));
    for spec in ["HEAD", "main", "topic/x", "HEAD~1"] {
        assert_same_query(
            root,
            &["rev-parse", "--short", spec],
            &["rev-parse", "--short=7", spec],
        );
    }
    for spec in ["HEAD", "main", "feature", "topic/x", "lw", "nope"] {
        assert_same_query(
            root,
            &["rev-parse", "--abbrev-ref", spec],
            &["rev-parse", "--abbrev-ref", "--verify", "--quiet", spec],
        );
    }
    // Detached HEAD has no branch name.
    ok_stdout(&mini_git(&["checkout", "HEAD^0"], root));
    assert_eq!(
        ok_stdout(&mini_git(&["rev-parse", "--abbrev-ref", "HEAD"], root)),
        "HEAD"
    );
}

#[test]
fn ambiguous_abbreviations_are_rejected() {
    let repo = new_repo();
    let root = repo.path();

    // Find two blobs whose ids share their first four hex digits.
    let mut seen: HashMap<[u8; 2], String> = HashMap::new();
    let (first, second) = (0..)
        .find_map(|i| {
            let content = format!("blob number {i}\n");
            let id = hash_object(ObjectKind::Blob, content.as_bytes());
            let key = [id.as_bytes()[0], id.as_bytes()[1]];
            seen.insert(key, content.clone())
                .map(|other| (other, content))
        })
        .unwrap();
    let mut ids = Vec::new();
    for (n, content) in [first, second].iter().enumerate() {
        put(root, &format!("blob{n}"), content.as_bytes());
        ids.push(ok_stdout(&mini_git(
            &["hash-object", "-w", &format!("blob{n}")],
            root,
        )));
    }
    let shared = &ids[0][..4];
    assert_eq!(shared, &ids[1][..4]);

    assert_same_query(
        root,
        &["rev-parse", shared],
        &["rev-parse", "--verify", "--quiet", shared],
    );
    assert!(!mini_git(&["rev-parse", shared], root).status.success());
    let err = stderr(&mini_git(&["rev-parse", shared], root));
    assert!(err.contains("ambiguous"), "{err}");

    // A longer prefix is fine and answers identically.
    let longer = &ids[0][..10];
    assert_same_query(root, &["rev-parse", longer], &["rev-parse", longer]);
    assert_eq!(ok_stdout(&mini_git(&["rev-parse", longer], root)), ids[0]);
}

#[test]
fn a_branch_named_like_hex_beats_an_object() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a", b"a\n");
    let first = commit_all(root, "one");
    put(root, "a", b"b\n");
    let second = commit_all(root, "two");
    // Name a branch after the *first* commit's first 6 hex digits, pointing
    // at the second commit: the branch must win, like in git.
    let name = &first[..6];
    ok_stdout(&mini_git(&["branch", name, &second], root));
    assert_same_query(
        root,
        &["rev-parse", name],
        &["rev-parse", "--verify", "--quiet", name],
    );
    assert_eq!(ok_stdout(&mini_git(&["rev-parse", name], root)), second);
}

#[test]
fn branch_listing_creation_and_start_points() {
    let g = branchy_history();
    let root = g.repo.path();
    ok_stdout(&mini_git(&["checkout", "main"], root));

    let list = |root: &Path| stdout(&mini_git(&["branch"], root));
    assert_eq!(list(root), stdout(&git(&["branch"], root)));

    ok_stdout(&mini_git(&["branch", "plain"], root));
    ok_stdout(&mini_git(&["branch", "nested/deep/x", "HEAD~1"], root));
    ok_stdout(&mini_git(&["branch", "from-tag", "ann"], root));
    ok_stdout(&mini_git(&["branch", "from-branch", "topic/x"], root));
    ok_stdout(&mini_git(&["branch", "from-short", &g.c[..8]], root));
    assert_eq!(list(root), stdout(&git(&["branch"], root)));

    let tip = |name: &str| ok_stdout(&git(&["rev-parse", &format!("refs/heads/{name}")], root));
    assert_eq!(tip("plain"), g.m);
    assert_eq!(tip("nested/deep/x"), g.b);
    assert_eq!(tip("from-tag"), g.c);
    assert_eq!(tip("from-branch"), g.b);
    assert_eq!(tip("from-short"), g.c);

    // Things git refuses must be refused by us too, and change nothing.
    let before = list(root);
    for args in [
        &["branch", "plain"][..],
        &["branch", "bad name"],
        &["branch", "a..b"],
        &["branch", "HEAD"],
        &["branch", "ends/"],
        &["branch", "x.lock"],
        &["branch", "new", "no-such-start"],
        &["branch", "a", "b", "c"],
        // A name can't be both a branch and a directory of branches.
        &["branch", "feature/y"],
        &["branch", "topic"],
    ] {
        let ours = mini_git(args, root);
        assert!(!ours.status.success(), "{args:?} was accepted");
        if args.len() < 4 {
            let theirs = git(args, root);
            assert!(!theirs.status.success(), "git accepted {args:?}");
        }
    }
    assert_eq!(list(root), before);
    let leftovers = ok_stdout(
        &Command::new("find")
            .args([".git/refs", "-name", "*.lock"])
            .current_dir(root)
            .output()
            .unwrap(),
    );
    assert_eq!(leftovers, "", "stray lock files");
    let fsck = git(&["fsck", "--strict"], root);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn branch_delete_and_rename() {
    let g = branchy_history();
    let root = g.repo.path();
    ok_stdout(&mini_git(&["checkout", "main"], root));
    let list = |root: &Path| stdout(&mini_git(&["branch"], root));

    // `feature` and `topic/x` are merged into main; deleting prints git's line.
    let out = mini_git(&["branch", "-d", "topic/x"], root);
    assert_eq!(
        stdout(&out),
        format!("Deleted branch topic/x (was {}).\n", &g.b[..7])
    );
    assert!(
        !root.join(".git/refs/heads/topic").exists(),
        "empty dir left behind"
    );
    assert_eq!(list(root), stdout(&git(&["branch"], root)));

    // An unmerged branch needs -D; the current branch can never go.
    ok_stdout(&mini_git(&["checkout", "-b", "work"], root));
    put(root, "w", b"w\n");
    commit_all(root, "work");
    ok_stdout(&mini_git(&["checkout", "main"], root));
    assert!(!mini_git(&["branch", "-d", "work"], root).status.success());
    assert!(!git(&["branch", "-d", "work"], root).status.success());
    assert!(!mini_git(&["branch", "-D", "main"], root).status.success());
    assert!(
        !mini_git(&["branch", "-d", "no-such"], root)
            .status
            .success()
    );
    assert!(mini_git(&["branch", "-D", "work"], root).status.success());
    assert_eq!(list(root), stdout(&git(&["branch"], root)));

    // Rename another branch, then the current one; HEAD must follow.
    ok_stdout(&mini_git(&["branch", "-m", "feature", "renamed"], root));
    ok_stdout(&mini_git(&["branch", "-m", "trunk"], root));
    assert_eq!(list(root), stdout(&git(&["branch"], root)));
    assert_eq!(
        ok_stdout(&git(&["symbolic-ref", "HEAD"], root)),
        "refs/heads/trunk"
    );
    assert_eq!(ok_stdout(&git(&["rev-parse", "renamed"], root)), g.c);
    assert!(
        !mini_git(&["branch", "-m", "renamed", "trunk"], root)
            .status
            .success()
    );
    assert!(
        !mini_git(&["branch", "-m", "ghost", "x"], root)
            .status
            .success()
    );
    let fsck = git(&["fsck", "--strict"], root);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn branch_shows_a_detached_head() {
    let g = branchy_history();
    let root = g.repo.path();
    ok_stdout(&mini_git(&["checkout", &g.b[..8]], root));
    let listing = stdout(&mini_git(&["branch"], root));
    let mut lines = listing.lines();
    assert_eq!(
        lines.next(),
        Some(format!("* (HEAD detached at {})", &g.b[..7]).as_str())
    );
    assert!(lines.all(|l| l.starts_with("  ")), "{listing}");
}

#[test]
fn checkout_accepts_any_revision() {
    let g = branchy_history();
    let root = g.repo.path();
    for (spec, expected) in [
        ("HEAD~1", &g.b),
        ("HEAD^2", &g.c),
        ("lw", &g.b),
        ("ann", &g.c),
        ("main~2", &g.a),
    ] {
        ok_stdout(&mini_git(&["checkout", "main"], root));
        let out = mini_git(&["checkout", spec], root);
        assert!(out.status.success(), "{spec}: {}", stderr(&out));
        assert_eq!(&head(root), expected, "{spec}");
        assert!(
            git(&["symbolic-ref", "-q", "HEAD"], root)
                .status
                .is_success_or_not()
        );
    }
    assert!(
        !mini_git(&["checkout", "ambig-or-unknown"], root)
            .status
            .success()
    );
}

trait StatusExt {
    fn is_success_or_not(&self) -> bool;
}
impl StatusExt for std::process::ExitStatus {
    /// `symbolic-ref -q` exits 1 on a detached HEAD; just make sure it ran.
    fn is_success_or_not(&self) -> bool {
        self.code().is_some()
    }
}

#[test]
fn merge_base_matches_git() {
    let g = branchy_history();
    let root = g.repo.path();
    let sorted_lines = |text: String| {
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    };

    for (x, y) in [
        ("main", "feature"),
        ("feature", "main"),
        ("topic/x", "feature"),
        ("main", "HEAD~2"),
        ("HEAD", "HEAD"),
        ("lw", "ann"),
    ] {
        let ours = mini_git(&["merge-base", "--all", x, y], root);
        let theirs = git(&["merge-base", "--all", x, y], root);
        assert_eq!(ours.status.success(), theirs.status.success(), "{x} {y}");
        assert_eq!(
            sorted_lines(stdout(&ours)),
            sorted_lines(stdout(&theirs)),
            "{x} {y}"
        );
        if ours.status.success() {
            // Without --all there is a single answer, and it is one of them.
            let single = ok_stdout(&mini_git(&["merge-base", x, y], root));
            assert!(stdout(&theirs).lines().any(|l| l == single), "{x} {y}");
        }
    }

    // A criss-cross history has two best common ancestors.
    let tree = ok_stdout(&git(&["rev-parse", &format!("{}^{{tree}}", g.a)], root));
    let left = commit_tree(root, &tree, &[&g.a], "left", "1700005000 +0000");
    let right = commit_tree(root, &tree, &[&g.a], "right", "1700006000 +0000");
    let x = commit_tree(root, &tree, &[&left, &right], "x", "1700007000 +0000");
    let y = commit_tree(root, &tree, &[&right, &left], "y", "1700008000 +0000");
    let ours = ok_stdout(&mini_git(&["merge-base", "--all", &x, &y], root));
    let theirs = ok_stdout(&git(&["merge-base", "--all", &x, &y], root));
    assert_eq!(sorted_lines(ours.clone()), sorted_lines(theirs));
    assert_eq!(ours.lines().count(), 2);

    // Unrelated histories have none.
    let island = commit_tree(root, &tree, &[], "island", "1700009000 +0000");
    assert!(
        !mini_git(&["merge-base", &island, &g.m], root)
            .status
            .success()
    );
    assert!(!git(&["merge-base", &island, &g.m], root).status.success());
}

#[test]
fn log_accepts_revisions_oneline_and_limits() {
    let g = branchy_history();
    let root = g.repo.path();
    for (ours, theirs) in [
        (vec!["log"], vec!["log"]),
        (vec!["log", "feature"], vec!["log", "feature"]),
        (vec!["log", "HEAD~1"], vec!["log", "HEAD~1"]),
        (vec!["log", "--oneline"], vec!["log", "--oneline"]),
        (
            vec!["log", "--oneline", "ann"],
            vec!["log", "--oneline", "ann"],
        ),
        (vec!["log", "-n", "2"], vec!["log", "-n", "2"]),
        (
            vec!["log", "-n", "1", "--oneline", "topic/x"],
            vec!["log", "-n", "1", "--oneline", "topic/x"],
        ),
        (
            vec!["log", "--max-count=3", "main"],
            vec!["log", "--max-count=3", "main"],
        ),
    ] {
        assert_same_query(root, &ours, &theirs);
    }
    assert!(!mini_git(&["log", "no-such-rev"], root).status.success());
}

// ---------------------------------------------------------------------------
// merge
// ---------------------------------------------------------------------------

/// `cp -a src/. dst/`: an exact copy, `.git` included.
fn copy_repo(src: &Path) -> TempDir {
    let dst = tempdir().unwrap();
    let status = Command::new("cp")
        .arg("-a")
        .arg(format!("{}/.", src.display()))
        .arg(dst.path())
        .status()
        .unwrap();
    assert!(status.success());
    dst
}

/// `main` has one commit; `feature` adds, changes, removes and re-modes files
/// on top of it, so main can fast-forward to feature.
fn fast_forwardable() -> TempDir {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a.txt", b"one\n");
    put(root, "gone.txt", b"bye\n");
    put(root, "dir/keep.txt", b"keep\n");
    put(root, "script.sh", b"#!/bin/sh\n");
    commit_all(root, "base");

    ok_stdout(&mini_git(&["checkout", "-b", "feature"], root));
    put(root, "a.txt", b"one\ntwo\n");
    put(root, "new/deep/file.txt", b"new\n");
    fs::remove_file(root.join("gone.txt")).unwrap();
    commit_all(root, "feature one");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(root.join("script.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    put(root, "dir/keep.txt", b"changed\n");
    commit_all(root, "feature two");
    ok_stdout(&mini_git(&["checkout", "main"], root));
    repo
}

/// Our tree and git's must agree on everything: HEAD, index, work tree.
fn assert_same_result(ours: &Path, theirs: &Path) {
    assert_eq!(head(ours), head(theirs), "HEAD differs");
    assert_eq!(
        fs::read(ours.join(".git/ORIG_HEAD")).ok(),
        fs::read(theirs.join(".git/ORIG_HEAD")).ok(),
        "ORIG_HEAD differs"
    );
    assert_eq!(
        ok_stdout(&git(&["ls-files", "-s"], ours)),
        ok_stdout(&git(&["ls-files", "-s"], theirs)),
        "index differs"
    );
    let diff = Command::new("diff")
        .args(["-r", "-x", ".git"])
        .arg(ours)
        .arg(theirs)
        .output()
        .unwrap();
    assert!(
        diff.status.success(),
        "work trees differ:\n{}",
        stdout(&diff)
    );
    assert_eq!(stdout(&git(&["status", "--porcelain"], ours)), "");
    let fsck = git(&["fsck", "--strict"], ours);
    assert!(fsck.status.success(), "{}", stderr(&fsck));
}

#[test]
fn fast_forward_matches_git() {
    let ours = fast_forwardable();
    let theirs = copy_repo(ours.path());
    let out = mini_git(&["merge", "feature"], ours.path());
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Fast-forward"), "{}", stdout(&out));
    ok_stdout(&git(&["merge", "feature"], theirs.path()));
    assert_same_result(ours.path(), theirs.path());
    assert_eq!(
        head(ours.path()),
        ok_stdout(&git(&["rev-parse", "feature"], ours.path()))
    );
}

#[test]
fn no_ff_merge_commits_are_identical_to_gits() {
    let cases: [(&[&str], &[&str], &str); 3] = [
        (
            &["merge", "--no-ff", "feature"],
            &["merge", "--no-ff", "--no-edit", "feature"],
            "main",
        ),
        (
            &["merge", "--no-ff", "-m", "custom message", "feature"],
            &["merge", "--no-ff", "-m", "custom message", "feature"],
            "main",
        ),
        (
            &["merge", "--no-ff", "feature"],
            &["merge", "--no-ff", "--no-edit", "feature"],
            "dev",
        ),
    ];
    for (ours_args, theirs_args, branch) in cases {
        let ours = fast_forwardable();
        if branch != "main" {
            ok_stdout(&mini_git(&["checkout", "-b", branch], ours.path()));
        }
        let theirs = copy_repo(ours.path());
        let out = mini_git(ours_args, ours.path());
        assert!(out.status.success(), "{}", stderr(&out));
        ok_stdout(&git(theirs_args, theirs.path()));
        assert_same_result(ours.path(), theirs.path());
        // Really a merge: two parents, the second being `feature`.
        let parents = ok_stdout(&git(
            &["rev-list", "--parents", "-n", "1", "HEAD"],
            ours.path(),
        ));
        assert_eq!(parents.split(' ').count(), 3, "{parents}");
        let message = ok_stdout(&git(&["log", "-1", "--format=%s"], ours.path()));
        assert!(
            message.starts_with("Merge branch 'feature'") || message == "custom message",
            "{message}"
        );
    }
}

#[test]
fn merge_messages_name_the_target_like_git() {
    for (spec, setup_tag) in [("feature", false), ("lightweight", true), ("HEAD@@", false)] {
        let ours = fast_forwardable();
        let id = ok_stdout(&git(&["rev-parse", "feature"], ours.path()));
        let spec = match spec {
            "lightweight" => {
                ok_stdout(&git(&["tag", "lightweight", &id], ours.path()));
                spec.to_owned()
            }
            "HEAD@@" => id.clone(), // a bare commit id
            other => other.to_owned(),
        };
        let _ = setup_tag;
        let theirs = copy_repo(ours.path());
        ok_stdout(&mini_git(&["merge", "--no-ff", &spec], ours.path()));
        ok_stdout(&git(
            &["merge", "--no-ff", "--no-edit", &spec],
            theirs.path(),
        ));
        assert_same_result(ours.path(), theirs.path());
    }
    // Detached HEAD: "Merge branch 'feature' into HEAD".
    let ours = fast_forwardable();
    ok_stdout(&mini_git(&["checkout", "HEAD^0"], ours.path()));
    let theirs = copy_repo(ours.path());
    ok_stdout(&mini_git(&["merge", "--no-ff", "feature"], ours.path()));
    ok_stdout(&git(
        &["merge", "--no-ff", "--no-edit", "feature"],
        theirs.path(),
    ));
    assert_same_result(ours.path(), theirs.path());
}

#[test]
fn merging_something_already_included_does_nothing() {
    let ours = fast_forwardable();
    ok_stdout(&mini_git(&["merge", "feature"], ours.path()));
    let before = head(ours.path());
    for target in ["feature", "HEAD", "HEAD~1", &before[..8]] {
        let out = mini_git(&["merge", target], ours.path());
        assert!(out.status.success(), "{target}: {}", stderr(&out));
        assert!(
            stdout(&out).contains("Already up to date"),
            "{}",
            stdout(&out)
        );
        assert_eq!(head(ours.path()), before);
        assert_eq!(
            ok_stdout(&mini_git(&["rev-parse", "ORIG_HEAD"], ours.path())),
            before
        );
    }
    // --no-ff doesn't create an empty merge either.
    ok_stdout(&mini_git(&["merge", "--no-ff", "feature"], ours.path()));
    assert_eq!(head(ours.path()), before);
}

#[test]
fn merge_into_an_unborn_branch_checks_the_target_out() {
    let ours = fast_forwardable();
    let root = ours.path();
    // Point HEAD at a branch that doesn't exist yet and empty the work tree.
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/fresh\n").unwrap();
    fs::remove_file(root.join(".git/index")).unwrap();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n != ".git") {
            if path.is_dir() {
                fs::remove_dir_all(&path).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
        }
    }
    let theirs = copy_repo(root);
    let out = mini_git(&["merge", "feature"], root);
    assert!(out.status.success(), "{}", stderr(&out));
    ok_stdout(&git(&["merge", "feature"], theirs.path()));
    assert_same_result(root, theirs.path());
    assert_eq!(
        ok_stdout(&git(&["symbolic-ref", "HEAD"], root)),
        "refs/heads/fresh"
    );
}

#[test]
fn merge_refuses_to_overwrite_local_work() {
    // 1. A local edit to a file the merge changes.
    let ours = fast_forwardable();
    let theirs = copy_repo(ours.path());
    put(ours.path(), "a.txt", b"my local edit\n");
    put(theirs.path(), "a.txt", b"my local edit\n");
    let before = head(ours.path());
    let out = mini_git(&["merge", "feature"], ours.path());
    assert!(!out.status.success());
    assert!(stderr(&out).contains("a.txt"), "{}", stderr(&out));
    assert!(!git(&["merge", "feature"], theirs.path()).status.success());
    assert_eq!(head(ours.path()), before);
    assert_eq!(
        fs::read(ours.path().join("a.txt")).unwrap(),
        b"my local edit\n"
    );

    // 2. An untracked file the merge would create.
    let ours = fast_forwardable();
    let theirs = copy_repo(ours.path());
    put(ours.path(), "new/deep/file.txt", b"mine\n");
    put(theirs.path(), "new/deep/file.txt", b"mine\n");
    assert!(
        !mini_git(&["merge", "feature"], ours.path())
            .status
            .success()
    );
    assert!(!git(&["merge", "feature"], theirs.path()).status.success());
    assert_eq!(
        fs::read(ours.path().join("new/deep/file.txt")).unwrap(),
        b"mine\n"
    );

    // 3. A local edit to an unrelated file survives, and both agree.
    let ours = fast_forwardable();
    let theirs = copy_repo(ours.path());
    put(ours.path(), "extra.txt", b"untracked\n");
    put(theirs.path(), "extra.txt", b"untracked\n");
    ok_stdout(&mini_git(&["merge", "feature"], ours.path()));
    ok_stdout(&git(&["merge", "feature"], theirs.path()));
    assert_eq!(head(ours.path()), head(theirs.path()));
    assert_eq!(
        fs::read(ours.path().join("extra.txt")).unwrap(),
        b"untracked\n"
    );
}

#[test]
fn diverged_histories_merge_like_git() {
    let ours = fast_forwardable();
    let root = ours.path();
    put(root, "main-only.txt", b"m\n");
    let main_tip = commit_all(root, "main moves on");
    let theirs = copy_repo(root);
    ok_stdout(&mini_git(&["merge", "feature"], root));
    ok_stdout(&git(&["merge", "--no-edit", "feature"], theirs.path()));
    assert_same_result(root, theirs.path());
    assert_eq!(ok_stdout(&git(&["rev-parse", "HEAD^1"], root)), main_tip);
    assert_eq!(
        ok_stdout(&git(&["rev-parse", "HEAD^2"], root)),
        ok_stdout(&git(&["rev-parse", "feature"], root))
    );
}

/// Tiny deterministic generator (xorshift64*), so no extra crate is needed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % n as u64) as usize
    }
}

/// Random commit graphs (with merges and criss-crosses): our merge bases and
/// ancestry answers must equal git's for many pairs.
#[test]
fn random_graphs_have_the_same_merge_bases_as_git() {
    use mini_git::history::{is_ancestor, merge_bases};
    use mini_git::object::ObjectId;
    use mini_git::repo::Repository;

    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for graph in 0..6 {
        let repo = new_repo();
        let root = repo.path();
        put(root, "f", b"x\n");
        ok_stdout(&mini_git(&["add", "f"], root));
        let tree = ok_stdout(&mini_git(&["write-tree"], root));

        // Each commit gets 0-2 distinct earlier commits as parents; a few
        // roots make some pairs unrelated.
        let mut commits: Vec<String> = Vec::new();
        for n in 0..(8 + rng.below(18)) {
            let mut parents: Vec<&str> = Vec::new();
            if !commits.is_empty() && rng.below(8) != 0 {
                parents.push(&commits[rng.below(commits.len())]);
                if rng.below(3) == 0 {
                    let other = &commits[rng.below(commits.len())];
                    if !parents.contains(&other.as_str()) {
                        parents.push(other);
                    }
                }
            }
            let date = format!("{} +0000", 1_700_000_000 + n * 100);
            let id = commit_tree(root, &tree, &parents, &format!("c{n}"), &date);
            commits.push(id);
        }

        let lib = Repository::discover(root).unwrap();
        let parse = |id: &String| -> ObjectId { id.parse().unwrap() };
        for _ in 0..25 {
            let (a, b) = (
                &commits[rng.below(commits.len())],
                &commits[rng.below(commits.len())],
            );

            let mut ours: Vec<String> = merge_bases(&lib, &parse(a), &parse(b))
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect();
            let theirs = git(&["merge-base", "--all", a, b], root);
            let mut expected: Vec<String> = stdout(&theirs).lines().map(str::to_owned).collect();
            ours.sort();
            expected.sort();
            assert_eq!(ours, expected, "graph {graph}: merge-base {a} {b}");

            let git_says = git(&["merge-base", "--is-ancestor", a, b], root)
                .status
                .success();
            let we_say = is_ancestor(&lib, &parse(a), &parse(b)).unwrap();
            assert_eq!(we_say, git_says, "graph {graph}: is-ancestor {a} {b}");
        }
    }
}
