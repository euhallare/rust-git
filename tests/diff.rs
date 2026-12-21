//! Differential tests for `diff`: our output must equal
//! `git diff --no-indent-heuristic --no-renames --abbrev=7` byte for byte.
//!
//! (The indent heuristic is the one part of Git's diff we don't implement, and
//! rename detection is out of scope.)

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};

use tempfile::{TempDir, tempdir};

const DATE: &str = "1700000000 +0000";

fn isolated(cmd: &mut Command) -> &mut Command {
    cmd.env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_AUTHOR_DATE", DATE)
        .env("GIT_COMMITTER_NAME", "Grace Hopper")
        .env("GIT_COMMITTER_EMAIL", "grace@example.com")
        .env("GIT_COMMITTER_DATE", DATE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env("GIT_OPTIONAL_LOCKS", "0")
}

fn mini_git(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mini-git"));
    cmd.args(args).current_dir(cwd);
    isolated(&mut cmd).output().unwrap()
}

fn git(args: &[&str], cwd: &Path) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    isolated(&mut cmd).output().unwrap()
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

fn commit_all(root: &Path, message: &str) {
    ok_stdout(&mini_git(&["add", "."], root));
    ok_stdout(&mini_git(&["commit", "-m", message], root));
}

/// Runs `diff` with `args` in ours and git, asserts they agree, returns it.
fn assert_same_diff(root: &Path, args: &[&str]) -> String {
    let ours = mini_git(&[&["diff"], args].concat(), root);
    let theirs = git(
        &[
            &[
                "diff",
                "--no-indent-heuristic",
                "--no-renames",
                "--abbrev=7",
            ],
            args,
        ]
        .concat(),
        root,
    );
    assert!(ours.status.success(), "{}", stderr(&ours));
    assert!(theirs.status.success(), "{}", stderr(&theirs));
    assert_eq!(
        ours.stdout,
        theirs.stdout,
        "diff {args:?} differs\n--- ours ---\n{}--- git ---\n{}",
        stdout(&ours),
        stdout(&theirs)
    );
    stdout(&ours)
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

#[test]
fn no_changes_means_no_output() {
    let repo = new_repo();
    put(repo.path(), "a.txt", b"one\n");
    commit_all(repo.path(), "one");
    assert_eq!(assert_same_diff(repo.path(), &[]), "");
    assert_eq!(assert_same_diff(repo.path(), &["--cached"]), "");
}

#[test]
fn edits_inserts_and_deletes_with_context() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "f.txt", numbered(40).as_bytes());
    commit_all(root, "base");

    let edited = numbered(40)
        .replace("line 3\n", "THREE\n")
        .replace("line 4\n", "")
        .replace("line 20\n", "line 20\nextra a\nextra b\n")
        .replace("line 27\n", "");
    put(root, "f.txt", edited.as_bytes());

    for args in [
        &[][..],
        &["-U0"],
        &["-U1"],
        &["-U5"],
        &["-U100"],
        &["--unified=2"],
    ] {
        assert_same_diff(root, args);
    }
}

#[test]
fn hunks_merge_exactly_when_git_merges_them() {
    // Gaps of 5, 6, 7 and 8 unchanged lines between two edits, at several
    // context sizes, straddle the 2 * context merge boundary.
    for gap in 4..=9usize {
        let repo = new_repo();
        let root = repo.path();
        put(root, "f", numbered(30).as_bytes());
        commit_all(root, "base");
        let second = 5 + gap + 1;
        let edited = numbered(30)
            .replace("line 5\n", "FIVE\n")
            .replace(&format!("line {second}\n"), "SECOND\n");
        put(root, "f", edited.as_bytes());
        for args in [&[][..], &["-U1"], &["-U2"], &["-U4"]] {
            assert_same_diff(root, args);
        }
    }
}

#[test]
fn function_names_appear_in_hunk_headers() {
    // Five sections, each a "function" line followed by filler. One edit deep in
    // every section, so each hunk's header must name its own section's start.
    let starts = [
        "fn alpha() {",
        "_private_fn() {",
        "$dollar() {",
        "1st_starts_with_a_digit() {",
        "    indented() {",
    ];
    let build = |edit: bool| -> String {
        let mut text = String::new();
        for start in starts {
            text.push_str(start);
            text.push('\n');
            for i in 1..=12 {
                let marked = edit && i == 9;
                let tag = if marked { " EDITED" } else { "" };
                text.push_str(&format!("    pad {i}{tag};\n"));
            }
        }
        text
    };
    let repo = new_repo();
    let root = repo.path();
    put(root, "code.rs", build(false).as_bytes());
    commit_all(root, "base");
    put(root, "code.rs", build(true).as_bytes());

    let out = assert_same_diff(root, &[]);
    for expected in ["@@ fn alpha() {", "@@ _private_fn() {", "@@ $dollar() {"] {
        assert!(out.contains(expected), "missing {expected:?} in\n{out}");
    }
    // Lines starting with a digit or whitespace don't count as functions, so
    // those sections keep the previous name.
    assert!(!out.contains("1st_starts"), "{out}");
    assert!(!out.contains("@@     indented"), "{out}");
    assert_same_diff(root, &["-U1"]);
    assert_same_diff(root, &["-U0"]);
}

#[test]
fn new_deleted_empty_and_mode_changed_files() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "gone.txt", b"bye\nbye\n");
    put(root, "gone-empty.txt", b"");
    put(root, "script.sh", b"#!/bin/sh\necho hi\n");
    put(root, "both.sh", b"#!/bin/sh\necho a\n");
    commit_all(root, "base");

    fs::remove_file(root.join("gone.txt")).unwrap();
    fs::remove_file(root.join("gone-empty.txt")).unwrap();
    fs::set_permissions(root.join("script.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    put(root, "both.sh", b"#!/bin/sh\necho b\n");
    fs::set_permissions(root.join("both.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    put(root, "new.txt", b"fresh\n");
    put(root, "new-empty.txt", b"");

    // Unstaged: untracked files are invisible to `git diff`.
    let out = assert_same_diff(root, &[]);
    assert!(out.contains("deleted file mode"), "{out}");
    assert!(out.contains("old mode 100644"), "{out}");

    // Staged: new files appear too.
    ok_stdout(&mini_git(&["add", "."], root));
    let out = assert_same_diff(root, &["--cached"]);
    assert!(out.contains("new file mode 100644"), "{out}");
    assert_same_diff(root, &["--staged"]);
}

#[test]
fn missing_trailing_newlines_are_marked() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a", b"one\ntwo");
    put(root, "b", b"one\ntwo\n");
    put(root, "c", b"one\ntwo");
    commit_all(root, "base");
    put(root, "a", b"one\ntwo\n");
    put(root, "b", b"one\ntwo");
    put(root, "c", b"one\nthree");
    assert_same_diff(root, &[]);
}

#[test]
fn symlinks_and_type_changes() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "target.txt", b"t\n");
    put(root, "plain", b"content\n");
    symlink("target.txt", root.join("link")).unwrap();
    commit_all(root, "base");

    fs::remove_file(root.join("link")).unwrap();
    symlink("elsewhere", root.join("link")).unwrap();
    fs::remove_file(root.join("plain")).unwrap();
    symlink("target.txt", root.join("plain")).unwrap();

    assert_same_diff(root, &[]);
    ok_stdout(&mini_git(&["add", "."], root));
    assert_same_diff(root, &["--cached"]);
}

#[test]
fn binary_files_are_summarised() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "blob.bin", b"\x00\x01\x02binary\n");
    put(root, "text.txt", b"text\n");
    commit_all(root, "base");
    put(root, "blob.bin", b"\x00\x01\x03changed\n");
    put(root, "text.txt", b"now\x00binary\n");
    let out = assert_same_diff(root, &[]);
    assert!(
        out.contains("Binary files a/blob.bin and b/blob.bin differ"),
        "{out}"
    );
}

#[test]
fn awkward_file_names() {
    let repo = new_repo();
    let root = repo.path();
    for name in [
        "with space.txt",
        "héllo.txt",
        "quo\"te.txt",
        "dir with space/in ner.txt",
    ] {
        put(root, name, b"old\n");
    }
    commit_all(root, "base");
    for name in [
        "with space.txt",
        "héllo.txt",
        "quo\"te.txt",
        "dir with space/in ner.txt",
    ] {
        put(root, name, b"new\n");
    }
    assert_same_diff(root, &[]);
    ok_stdout(&mini_git(&["add", "."], root));
    assert_same_diff(root, &["--cached"]);

    // New and deleted files with a space in the name.
    put(root, "fresh file.txt", b"hello\n");
    ok_stdout(&mini_git(&["add", "."], root));
    fs::remove_file(root.join("with space.txt")).unwrap();
    ok_stdout(&mini_git(&["add", "."], root));
    assert_same_diff(root, &["--cached"]);
}

#[test]
fn unborn_branch_and_path_filters() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "a/x.txt", b"x\n");
    put(root, "b/y.txt", b"y\n");
    put(root, "top.txt", b"t\n");
    ok_stdout(&mini_git(&["add", "."], root));
    assert_same_diff(root, &["--cached"]); // everything is new

    ok_stdout(&mini_git(&["commit", "-m", "base"], root));
    put(root, "a/x.txt", b"x2\n");
    put(root, "b/y.txt", b"y2\n");
    put(root, "top.txt", b"t2\n");
    assert_same_diff(root, &["a"]);
    assert_same_diff(root, &["a", "top.txt"]);
    assert_same_diff(root, &["b/y.txt"]);
    assert_same_diff(root, &["--", "nothing-here"]);

    // From a subdirectory, paths are relative to it but output is root-relative.
    let ours = mini_git(&["diff", "."], &root.join("a"));
    let theirs = git(
        &[
            "diff",
            "--no-indent-heuristic",
            "--no-renames",
            "--abbrev=7",
            ".",
        ],
        &root.join("a"),
    );
    assert_eq!(stdout(&ours), stdout(&theirs));
}

#[test]
fn staged_and_unstaged_changes_are_separate() {
    let repo = new_repo();
    let root = repo.path();
    put(root, "f", numbered(10).as_bytes());
    commit_all(root, "base");
    put(
        root,
        "f",
        numbered(10).replace("line 2\n", "two\n").as_bytes(),
    );
    ok_stdout(&mini_git(&["add", "f"], root));
    put(
        root,
        "f",
        numbered(10)
            .replace("line 2\n", "two\n")
            .replace("line 9\n", "nine\n")
            .as_bytes(),
    );
    let unstaged = assert_same_diff(root, &[]);
    let staged = assert_same_diff(root, &["--cached"]);
    assert!(
        unstaged.contains("+nine") && !unstaged.contains("+two"),
        "{unstaged}"
    );
    assert!(
        staged.contains("+two") && !staged.contains("+nine"),
        "{staged}"
    );
}

#[test]
fn we_diff_a_repository_created_by_git() {
    let repo = tempdir().unwrap();
    let root = repo.path();
    ok_stdout(&git(&["init", "-b", "main"], root));
    put(root, "a.txt", numbered(20).as_bytes());
    ok_stdout(&git(&["add", "-A"], root));
    ok_stdout(&git(&["commit", "-q", "-m", "one"], root));
    put(
        root,
        "a.txt",
        numbered(20).replace("line 10\n", "ten\n").as_bytes(),
    );
    assert_same_diff(root, &[]);
    ok_stdout(&git(&["add", "-A"], root));
    assert_same_diff(root, &["--cached"]);
}

// ---------------------------------------------------------------------------
// Randomised differential testing
// ---------------------------------------------------------------------------

/// Tiny deterministic generator (xorshift64*), so no extra crate is needed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A line from a code-like vocabulary: lots of repeated structural lines
/// (which exercise the "too frequent" clean-up) mixed with distinct ones.
fn random_line(rng: &mut Rng, unique: &mut usize) -> String {
    match rng.below(10) {
        0 | 1 => "}\n".to_owned(),
        2 | 3 => "\n".to_owned(),
        4 => "    return x;\n".to_owned(),
        5 => "{\n".to_owned(),
        6 => format!("fn function_{}() {{\n", rng.below(4)),
        7 => format!("    let v{} = {};\n", rng.below(5), rng.below(3)),
        _ => {
            *unique += 1;
            format!("    unique statement {unique};\n")
        }
    }
}

fn mutate(rng: &mut Rng, old: &[String], unique: &mut usize) -> Vec<String> {
    let mut lines = old.to_vec();
    for _ in 0..1 + rng.below(6) {
        let len = lines.len();
        match rng.below(5) {
            0 if len > 0 => {
                let at = rng.below(len);
                let n = 1 + rng.below(4);
                lines.drain(at..(at + n).min(len));
            }
            1 => {
                let at = rng.below(len + 1);
                for k in 0..1 + rng.below(4) {
                    lines.insert(at + k, random_line(rng, unique));
                }
            }
            2 if len > 0 => {
                let at = rng.below(len);
                lines[at] = random_line(rng, unique);
            }
            3 if len > 1 => {
                // duplicate a block elsewhere (creates slidable ambiguity)
                let from = rng.below(len);
                let n = 1 + rng.below(3).min(len - from - 1);
                let block: Vec<String> = lines[from..from + n].to_vec();
                let at = rng.below(lines.len() + 1);
                for (k, line) in block.into_iter().enumerate() {
                    lines.insert(at + k, line);
                }
            }
            _ if len > 1 => {
                // swap two lines
                let (i, j) = (rng.below(len), rng.below(len));
                lines.swap(i, j);
            }
            _ => {}
        }
    }
    lines
}

fn render(lines: &[String], rng: &mut Rng) -> Vec<u8> {
    let mut text = lines.concat();
    if rng.below(8) == 0 && text.ends_with('\n') {
        text.pop(); // sometimes no newline at the end of the file
    }
    text.into_bytes()
}

/// Reads a number from the environment (used to crank the fuzz test up).
fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Mutates random code-like files and demands byte-identical output from git.
///
/// Set `MINI_GIT_FUZZ_ROUNDS` and `MINI_GIT_FUZZ_SEED` to run it harder.
#[test]
fn random_edits_match_git_exactly() {
    let repo = new_repo();
    let root = repo.path();
    let rounds = env_number("MINI_GIT_FUZZ_ROUNDS", 300) as usize;
    let mut rng = Rng(env_number("MINI_GIT_FUZZ_SEED", 0x2545_f491_4f6c_dd1d) | 1);
    let mut unique = 0;

    for round in 0..rounds {
        // Mostly small files; now and then a big one, to get past the 100-line
        // scan window and larger frequency thresholds.
        let size = if round % 10 == 9 {
            rng.below(500)
        } else {
            rng.below(60)
        };
        let old: Vec<String> = (0..size)
            .map(|_| random_line(&mut rng, &mut unique))
            .collect();
        let new = mutate(&mut rng, &old, &mut unique);
        let (old_bytes, new_bytes) = (render(&old, &mut rng), render(&new, &mut rng));

        put(root, "f", &old_bytes);
        ok_stdout(&mini_git(&["add", "f"], root));
        put(root, "f", &new_bytes);

        let context = ["-U3", "-U0", "-U1", "-U6"][round % 4];
        let ours = mini_git(&["diff", context], root);
        let theirs = git(
            &[
                "diff",
                "--no-indent-heuristic",
                "--no-renames",
                "--abbrev=7",
                context,
            ],
            root,
        );
        assert!(ours.status.success(), "{}", stderr(&ours));
        assert_eq!(
            ours.stdout,
            theirs.stdout,
            "round {round} ({context}) differs\n--- old ---\n{}--- new ---\n{}--- ours ---\n{}--- git ---\n{}",
            String::from_utf8_lossy(&old_bytes),
            String::from_utf8_lossy(&new_bytes),
            stdout(&ours),
            stdout(&theirs)
        );
    }
}
