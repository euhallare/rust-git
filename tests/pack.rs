//! Compare Git and mini-git with no loose objects to mask reader failures.
#[allow(dead_code)]
mod common;
use common::*;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::{TempDir, tempdir};

fn fixture() -> TempDir {
    let dir = tempdir().unwrap();
    let r = dir.path();
    run(r, MINI, &["init"]);
    let mut data: Vec<_> = (0..70000u32)
        .map(|x| x.wrapping_mul(2654435761).rotate_left(x % 32) as u8)
        .collect();
    for i in 0..5 {
        data[20000 + i * 100] ^= 17;
        fs::write(r.join("binary"), &data).unwrap();
        git(r, &["add", "."]);
        git(r, &["commit", "-m", &format!("version {i}")]);
    }
    git(r, &["tag", "-a", "v1", "-m", "tag", "HEAD~2"]);
    dir
}
fn files(r: &Path, ext: &str) -> Vec<PathBuf> {
    fs::read_dir(r.join(".git/objects/pack"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect()
}
fn objects(r: &Path) -> Vec<String> {
    String::from_utf8(git(
        r,
        &["rev-list", "--objects", "--all", "--no-object-names"],
    ))
    .unwrap()
    .lines()
    .map(str::to_owned)
    .collect()
}
fn compare_objects(src: &Path, r: &Path) {
    for id in objects(src) {
        for flag in ["-p", "-s", "-t"] {
            let args = ["cat-file", flag, &id];
            assert_eq!(run(r, MINI, &args), git(src, &args));
        }
        assert_eq!(
            run(r, MINI, &["rev-parse", &id[..9]]),
            format!("{id}\n").as_bytes()
        );
    }
}

fn verify(r: &Path, kind: u8) {
    let idx = files(r, "idx").pop().unwrap();
    let info = String::from_utf8(git(r, &["verify-pack", "-v", idx.to_str().unwrap()])).unwrap();
    let data = fs::read(idx.with_extension("pack")).unwrap();
    let mut max_depth = 0;
    for line in info.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() == 7 && fields[0].len() == 40 {
            let offset = fields[4].parse::<usize>().unwrap();
            assert_eq!((data[offset] >> 4) & 7, kind);
            max_depth = max_depth.max(fields[5].parse::<usize>().unwrap());
        }
    }
    assert!(max_depth > 0, "{info}");
}

#[test]
fn reads_git_reference_and_offset_deltas() {
    for ofs in [false, true] {
        let dir = fixture();
        let r = dir.path();
        let mut args = vec!["pack-objects", "--all"];
        if ofs {
            args.push("--delta-base-offset");
        }
        args.push(".git/objects/pack/pack");
        git(r, &args);
        verify(r, if ofs { 6 } else { 7 });
        git(r, &["prune-packed"]);
        compare_objects(r, r);
        assert!(run(r, MINI, &["status"]).is_empty());
        assert!(run(r, MINI, &["diff"]).is_empty());
        assert_eq!(
            run(r, MINI, &["log", "--oneline"]),
            git(r, &["log", "--oneline"])
        );
        run(r, MINI, &["checkout", "HEAD~2"]);
        assert!(git(r, &["status", "--porcelain"]).is_empty());
    }
}

#[test]
fn self_contained_pack_and_repeat_writes() {
    let dir = fixture();
    let r = dir.path();
    run(r, MINI, &["repack", "-a"]);
    verify(r, 6);
    compare_objects(r, r);
    let idx = files(r, "idx").pop().unwrap();
    let pack = idx.with_extension("pack");
    let fresh = tempdir().unwrap();
    let dst = fresh.path();
    run(dst, MINI, &["init"]);
    for p in [&pack, &idx] {
        fs::copy(
            p,
            dst.join(".git/objects/pack").join(p.file_name().unwrap()),
        )
        .unwrap();
    }
    for name in ["refs/heads/main", "refs/tags/v1"] {
        let id = String::from_utf8(git(r, &["rev-parse", name])).unwrap();
        git(dst, &["update-ref", name, id.trim()]);
    }
    git(dst, &["fsck", "--strict"]);
    compare_objects(r, dst);
    git(
        r,
        &["index-pack", "--strict", "--verify", pack.to_str().unwrap()],
    );
    run(dst, MINI, &["repack", "-a"]);
    assert_eq!(files(dst, "pack").len(), 1);
    fs::write(idx.with_extension("idx.lock"), "busy").unwrap();
    refused(r, &["repack", "-a"]);
}

#[test]
fn empty_and_corrupt_packs() {
    let empty = tempdir().unwrap();
    run(empty.path(), MINI, &["init"]);
    run(empty.path(), MINI, &["repack", "-a"]);
    assert!(files(empty.path(), "pack").is_empty());
    let dir = fixture();
    let r = dir.path();
    git(r, &["repack", "-ad"]);
    let name = objects(r).remove(0);
    for ext in ["idx", "pack"] {
        let path = files(r, ext).pop().unwrap();
        let data = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, &data[..data.len() - 1]).unwrap();
        refused(r, &["cat-file", "-t", &name]);
        fs::write(&path, data).unwrap();
    }
}

#[test]
fn distinct_packs_and_loose_copies_share_one_prefix_namespace() {
    use mini_git::{
        object::{ObjectKind, hash_object},
        repo::Repository,
    };
    let dir = tempdir().unwrap();
    let r = dir.path();
    let (repo, _) = Repository::init(r).unwrap();
    let mut prefixes = std::collections::HashMap::new();
    let (a, b) = (0..=65536u32)
        .find_map(|i| {
            let data = i.to_be_bytes();
            let id = hash_object(ObjectKind::Blob, &data);
            prefixes
                .insert(id.to_hex()[..4].to_owned(), data)
                .map(|prev| (prev, data))
        })
        .unwrap();
    for (name, data) in [("refs/tags/a", a), ("refs/tags/b", b)] {
        let id = repo.write_object(ObjectKind::Blob, &data).unwrap();
        repo.update_ref(name, &id).unwrap();
        git(r, &["repack", "-d"]);
    }
    assert_eq!(files(r, "idx").len(), 2);
    let first = repo.write_object(ObjectKind::Blob, &a).unwrap().to_hex();
    refused(r, &["rev-parse", &first[..4]]);
    assert_eq!(
        run(r, MINI, &["rev-parse", &first[..12]]),
        format!("{first}\n").as_bytes()
    );
    run(r, MINI, &["repack", "-a"]);
    assert_eq!(files(r, "idx").len(), 3);
    git(r, &["prune-packed"]);
    refused(r, &["rev-parse", &first[..4]]);
    compare_objects(r, r);
}
