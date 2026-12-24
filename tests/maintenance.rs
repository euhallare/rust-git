//! Exercise collection only inside disposable Git repositories.
#[allow(dead_code)]
mod common;
use common::{MINI, command, git, run};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tempfile::{TempDir, tempdir};

fn init() -> TempDir {
    let tmp = tempdir().unwrap();
    git(tmp.path(), &["init", "-b", "main"]);
    tmp
}
fn commit(r: &Path, text: &str) {
    fs::write(r.join("notes"), format!("{text}\n")).unwrap();
    git(r, &["add", "notes"]);
    git(r, &["commit", "-m", text]);
}
fn id(r: &Path, args: &[&str]) -> String {
    String::from_utf8(git(r, args)).unwrap().trim().to_string()
}
fn rev(r: &Path, s: &str) -> String {
    id(r, &["rev-parse", s])
}
fn blob(r: &Path, s: &str) -> String {
    fs::write(r.join("file"), s).unwrap();
    id(r, &["hash-object", "-w", "file"])
}
fn loose(r: &Path, id: &str) -> PathBuf {
    r.join(".git/objects").join(&id[..2]).join(&id[2..])
}
fn age(r: &Path, id: &str, days: u64) {
    fs::File::open(loose(r, id))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(days * 86400))
        .unwrap();
}
fn mini(r: &Path, args: &[&str]) -> String {
    String::from_utf8(run(r, MINI, args)).unwrap()
}
fn reject(r: &Path, args: &[&str]) -> String {
    let out = command(r, MINI).args(args).output().unwrap();
    assert!(
        !out.status.success() && out.status.code() != Some(101),
        "{args:?} {out:?}"
    );
    String::from_utf8(out.stderr).unwrap()
}
fn snapshot(r: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut todo = vec![r.join(".git")];
    let mut files = BTreeMap::new();
    while let Some(dir) = todo.pop() {
        for item in fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                let data = (
                    fs::read(&path).unwrap(),
                    fs::metadata(&path).unwrap().modified().unwrap(),
                );
                files.insert(path, data);
            }
        }
    }
    files
}
fn packs(r: &Path) -> Vec<PathBuf> {
    fs::read_dir(r.join(".git/objects/pack"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|s| s == "pack"))
        .collect()
}
fn verify(r: &Path) {
    for pack in packs(r) {
        git(
            r,
            &[
                "verify-pack",
                "-v",
                pack.with_extension("idx").to_str().unwrap(),
            ],
        );
    }
    git(r, &["fsck", "--full", "--strict"]);
    mini(r, &["fsck"]);
}

#[test]
fn walkthrough_preserves_history_index_and_recent_objects() {
    let tmp = init();
    let r = tmp.path();
    commit(r, "first");
    commit(r, "second");
    let saved = rev(r, "HEAD");
    git(r, &["reset", "--hard", "HEAD~1"]);
    fs::write(r.join("draft"), "staged").unwrap();
    git(r, &["add", "draft"]);
    let recent = blob(r, "recent");
    let original = snapshot(r);
    assert!(mini(r, &["fsck"]).contains(&format!("unreachable blob {recent}")));
    let plan = mini(r, &["gc", "--dry-run"]);
    assert_eq!(snapshot(r), original);
    assert_eq!(plan, mini(r, &["gc"]));
    assert_eq!(rev(r, "HEAD@{1}"), saved);
    git(r, &["cat-file", "-p", &saved]);
    assert_eq!(git(r, &["show", ":draft"]), b"staged");
    assert!(loose(r, &recent).exists());
    assert!(!loose(r, &saved).exists());
    assert_eq!(packs(r).len(), 1);
    let compact = snapshot(r);
    mini(r, &["gc"]);
    assert_eq!(compact, snapshot(r));
    verify(r);
}

#[test]
fn empty_and_bare_repositories() {
    let tmp = init();
    let r = tmp.path();
    mini(r, &["gc"]);
    assert!(packs(r).is_empty());
    verify(r);
    commit(r, "first");
    git(r, &["clone", "--bare", "--no-local", ".", "bare.git"]);
    let bare = r.join("bare.git");
    mini(&bare, &["gc"]);
    mini(&bare, &["fsck"]);
    git(&bare, &["fsck", "--strict"]);
}

#[test]
fn grace_period_protects_older_dependencies() {
    let tmp = init();
    let r = tmp.path();
    commit(r, "base");
    let old = blob(r, "old");
    age(r, &old, 15);
    let young = blob(r, "young");
    age(r, &young, 13);
    let child = blob(r, "child");
    git(r, &["add", "file"]);
    let tree = id(r, &["write-tree"]);
    git(r, &["read-tree", "HEAD"]);
    age(r, &child, 16);
    let unreachable = git(r, &["fsck", "--unreachable"]);
    for hash in [&old, &young, &child, &tree] {
        assert!(String::from_utf8_lossy(&unreachable).contains(hash));
    }
    mini(r, &["gc"]);
    assert!(!loose(r, &old).exists());
    for hash in [&young, &child, &tree] {
        assert!(loose(r, hash).exists());
    }
    age(r, &tree, 15);
    mini(r, &["gc"]);
    assert!(!loose(r, &tree).exists() && !loose(r, &child).exists());
    verify(r);
}

#[test]
fn reflog_only_history_stash_tags_and_detached_head() {
    let tmp = init();
    let r = tmp.path();
    commit(r, "base");
    git(r, &["tag", "-a", "v1", "-m", "version"]);
    commit(r, "lost");
    let lost = rev(r, "HEAD");
    git(r, &["reset", "--hard", "HEAD~1"]);
    fs::remove_file(r.join(".git/ORIG_HEAD")).unwrap();
    age(r, &lost, 30);
    fs::write(r.join("notes"), "stashed").unwrap();
    git(r, &["stash", "push"]);
    git(r, &["checkout", "--detach"]);
    commit(r, "detached");
    git(r, &["pack-refs", "--all"]);
    mini(r, &["gc"]);
    assert_eq!(git(r, &["show", &format!("{lost}:notes")]), b"lost\n");
    assert_eq!(git(r, &["show", "stash:notes"]), b"stashed");
    assert_eq!(git(r, &["show", "HEAD:notes"]), b"detached\n");
    assert_eq!(git(r, &["show", "v1:notes"]), b"base\n");
    verify(r);
}

#[test]
fn conflict_stages_and_recovery_refs_are_roots() {
    use std::io::Write;
    use std::process::Stdio;
    let tmp = init();
    let r = tmp.path();
    commit(r, "base");
    let ids = ["ancestor", "ours", "theirs"].map(|s| blob(r, s));
    let mut update = command(r, "git")
        .args(["update-index", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = update.stdin.take().unwrap();
    for (i, hash) in ids.iter().enumerate() {
        age(r, hash, 20);
        writeln!(input, "100644 {hash} {}\tconflict", i + 1).unwrap();
    }
    drop(input);
    assert!(update.wait().unwrap().success());
    let tree = rev(r, "HEAD^{tree}");
    let extra = id(r, &["commit-tree", &tree, "-m", "recovery"]);
    age(r, &extra, 20);
    fs::write(r.join(".git/CHERRY_PICK_HEAD"), &extra).unwrap();
    let before = git(r, &["ls-files", "--stage"]);
    mini(r, &["gc"]);
    assert_eq!(before, git(r, &["ls-files", "--stage"]));
    for hash in ids.iter().chain([&extra]) {
        assert!(!loose(r, hash).exists());
        git(r, &["cat-file", "-e", hash]);
    }
    fs::write(r.join("conflict"), "resolved").unwrap();
    git(r, &["add", "conflict"]);
    let staged = id(r, &["write-tree"]);
    age(r, &staged, 21);
    mini(r, &["gc"]);
    assert!(!loose(r, &staged).exists());
    let report = mini(r, &["fsck"]);
    for hash in &ids {
        assert!(!report.contains(hash));
    }
    git(r, &["checkout", "-m", "conflict"]);
    assert_eq!(git(r, &["ls-files", "--stage"]), before);
    verify(r);
}

#[test]
fn keep_marker_protects_superseded_pack() {
    let tmp = init();
    let r = tmp.path();
    commit(r, "base");
    git(r, &["repack", "-ad"]);
    let first = packs(r).pop().unwrap();
    let keep = first.with_extension("keep");
    fs::write(&keep, "retain").unwrap();
    commit(r, "next");
    mini(r, &["gc"]);
    assert!(first.exists());
    assert_eq!(packs(r).len(), 2);
    fs::remove_file(keep).unwrap();
    mini(r, &["gc"]);
    assert!(!first.exists());
    assert_eq!(packs(r).len(), 1);
    verify(r);
}

#[test]
fn corruption_in_any_copy_blocks_collection() {
    for damage in ["blob", "pack", "idx", "ref", "log", "index", "missing"] {
        let tmp = init();
        let r = tmp.path();
        commit(r, "base");
        let hash = rev(r, "HEAD:notes");
        let tree = rev(r, "HEAD^{tree}");
        let orphan = blob(r, "old");
        age(r, &orphan, 20);
        if damage != "missing" {
            mini(r, &["repack", "-a"]);
        }
        let path = match damage {
            "ref" => r.join(".git/refs/heads/main"),
            "log" => r.join(".git/logs/HEAD"),
            "index" => r.join(".git/index"),
            "pack" | "idx" => packs(r).pop().unwrap().with_extension(damage),
            _ => loose(r, &hash),
        };
        fs::remove_file(&path).unwrap();
        if damage != "missing" {
            fs::write(&path, "broken").unwrap();
        }
        let before = snapshot(r);
        let err = reject(r, &["fsck"]);
        if damage == "missing" {
            assert!(err.contains(&hash) && err.contains(&tree), "{err}");
        }
        reject(r, &["gc", "--dry-run"]);
        reject(r, &["gc"]);
        assert_eq!(before, snapshot(r), "{damage}");
    }
}

#[test]
fn locks_and_unsupported_layouts_do_not_delete_data() {
    let tmp = init();
    let r = tmp.path();
    commit(r, "base");
    for file in [
        "gc.lock",
        "index.lock",
        "refs/heads/main.lock",
        "objects/info/alternates",
        "objects/pack/incomplete.pack",
    ] {
        let path = r.join(".git").join(file);
        fs::write(&path, "busy").unwrap();
        let before = snapshot(r);
        reject(r, &["gc"]);
        assert_eq!(snapshot(r), before);
        fs::remove_file(path).unwrap();
    }
    fs::create_dir(r.join(".git/worktrees")).unwrap();
    reject(r, &["gc"]);
    fs::remove_dir(r.join(".git/worktrees")).unwrap();
    let external = tempdir().unwrap();
    let outside = external.path().join("outside");
    fs::write(&outside, "safe").unwrap();
    symlink(&outside, r.join(".git/objects/pack/link.pack")).unwrap();
    reject(r, &["gc"]);
    assert_eq!(fs::read(outside).unwrap(), b"safe");
}

#[test]
fn mixed_pack_keeps_unique_unreachable_history() {
    let tmp = init();
    let r = tmp.path();
    commit(r, "first");
    commit(r, "second");
    let lost = rev(r, "HEAD");
    git(r, &["repack", "-ad"]);
    let pack = packs(r).pop().unwrap();
    git(r, &["reset", "--hard", "HEAD~1"]);
    fs::remove_file(r.join(".git/ORIG_HEAD")).unwrap();
    git(r, &["reflog", "expire", "--expire=all", "--all"]);
    assert!(mini(r, &["fsck"]).contains(&format!("unreachable commit {lost}")));
    mini(r, &["gc"]);
    assert!(pack.exists());
    git(r, &["cat-file", "-e", &lost]);
    verify(r);
}

#[test]
fn wrong_dependency_type_and_truncated_zlib_are_rejected() {
    let tmp = init();
    let r = tmp.path();
    let hash = blob(r, "data");
    fs::write(
        r.join("invalid"),
        format!("object {hash}\ntype commit\ntag invalid\n\n"),
    )
    .unwrap();
    let tag = id(
        r,
        &["hash-object", "--literally", "-t", "tag", "-w", "invalid"],
    );
    let err = reject(r, &["fsck"]);
    assert!(err.contains(&hash) && err.contains(&tag), "{err}");
    fs::remove_file(loose(r, &tag)).unwrap();
    let path = loose(r, &hash);
    let mut bytes = fs::read(&path).unwrap();
    bytes.pop();
    fs::remove_file(&path).unwrap();
    fs::write(&path, bytes).unwrap();
    assert!(reject(r, &["gc"]).contains(&hash));
}
