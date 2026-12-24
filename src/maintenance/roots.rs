//! Capture the metadata used to decide which objects are recoverable.
use super::*;
use crate::{index::Index, rebase, reflog, repo::Head, tree::EntryMode};
use storage::{Inventory, Snapshot, exists, files, stamp};

const RECOVERY: &[&str] = &[
    "ORIG_HEAD",
    "FETCH_HEAD",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "AUTO_MERGE",
    "MERGE_AUTOSTASH",
    "BISECT_HEAD",
];

pub(super) fn snapshot(repo: &Repository) -> Result<Snapshot> {
    let git = repo.git_dir();
    for name in [
        "worktrees",
        "commondir",
        "shallow",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
        "gc.pid",
    ] {
        if exists(&git.join(name))? {
            return Err(Error::Integrity(format!(
                "unsupported or busy repository: {name}"
            )));
        }
    }
    let mut state = files(&git.join("refs"))?;
    state.extend(files(&git.join("logs"))?);
    for name in ["HEAD", "packed-refs", "index", "config", "MINI_REBASE"]
        .into_iter()
        .chain(RECOVERY.iter().copied())
    {
        repo.check_lock(name)?;
        let path = git.join(name);
        if exists(&path)? {
            state.insert(path.clone(), stamp(&path)?);
        }
    }
    repo.check_lock("MINI_REBASE_BUSY")?;
    for path in state.keys() {
        if path.extension().is_some_and(|ext| ext == "lock") {
            return Err(Error::Integrity(format!("busy: {}", path.display())));
        }
    }
    Ok(state)
}

pub(super) fn collect(
    repo: &Repository,
    state: &Snapshot,
    db: &Inventory,
) -> Result<BTreeSet<ObjectId>> {
    let git = repo.git_dir();
    let mut ids = BTreeSet::new();
    let mut add = |id, kind, source: &str| -> Result<()> {
        db.require(id, kind, source)?;
        ids.insert(id);
        Ok(())
    };
    let commit = Some(ObjectKind::Commit);
    match repo.head()? {
        Head::Branch(name) if !name.starts_with("refs/heads/") => {
            return Err(Error::InvalidRef(name));
        }
        Head::Detached(id) => add(id, commit, "HEAD")?,
        _ => {}
    }
    let refs = git.join("refs");
    let logs = git.join("logs");
    for path in state.keys() {
        if path.starts_with(&refs) {
            let name = path
                .strip_prefix(git)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| Error::UnsafePath(path.clone()))?;
            if repo
                .resolve_ref(name)
                .map_err(|e| Error::Integrity(format!("{name}: {e}")))?
                .is_none()
            {
                return Err(Error::InvalidRef(name.into()));
            }
        } else if path.starts_with(&logs) {
            let data = fs::read(path).map_err(Error::at(path))?;
            for entry in reflog::entries(path, &data) {
                let entry = entry?;
                for id in [entry.old, entry.new] {
                    if id != reflog::zero() {
                        add(id, None, &path.display().to_string())?;
                    }
                }
            }
        }
    }
    // A loose override can hide a packed tip. Keep both while both exist.
    let packed = crate::refs::Packed::read(repo)?.below("refs");
    for (name, id) in repo.list_refs("refs")?.into_iter().chain(packed) {
        let branch = name.starts_with("refs/heads/")
            || name.starts_with("refs/remotes/")
            || name == "refs/stash";
        add(id, branch.then_some(ObjectKind::Commit), &name)?;
    }
    let index_path = git.join("index");
    let index = if state.contains_key(&index_path) {
        let bytes = fs::read(&index_path).map_err(Error::at(&index_path))?;
        Index::parse_with_extensions(&bytes, |sig, data| {
            for (id, kind) in extension_roots(sig, data)? {
                add(id, Some(kind), "index extension")?;
            }
            Ok(())
        })?
    } else {
        Index::default()
    };
    let conflicts = index
        .conflicts()
        .flat_map(|(_, stages)| stages.iter().flatten());
    for entry in index.iter().map(|(_, e)| e).chain(conflicts) {
        if entry.mode != EntryMode::Submodule {
            add(entry.id, Some(entry.mode.kind()), "index")?;
        }
    }
    for &name in RECOVERY {
        let path = git.join(name);
        if !state.contains_key(&path) {
            continue;
        }
        let data = fs::read_to_string(&path).map_err(Error::at(&path))?;
        let invalid = || Error::InvalidRef(name.into());
        if name != "FETCH_HEAD" && data.is_empty() {
            return Err(invalid());
        }
        for line in data.lines() {
            let (hex, kind) = match name {
                "FETCH_HEAD" => (line.split('\t').next().ok_or_else(invalid)?, None),
                "AUTO_MERGE" => (line, Some(ObjectKind::Tree)),
                _ => (line, commit),
            };
            add(hex.parse().map_err(|_| invalid())?, kind, name)?;
        }
    }
    for id in rebase::recovery_roots(repo)? {
        add(id, commit, "MINI_REBASE")?;
    }
    Ok(ids)
}

// Git may retain objects after resolving a conflict (REUC) or writing a
// staged tree (TREE). Neither set of IDs appears in the regular entries.
fn extension_roots(sig: &[u8], mut data: &[u8]) -> Result<Vec<(ObjectId, ObjectKind)>> {
    const BAD: Error = Error::InvalidIndex("malformed cache-tree or resolve-undo extension");
    fn field<'a>(data: &mut &'a [u8], end: u8) -> Result<&'a [u8]> {
        let n = data.iter().position(|&b| b == end).ok_or(BAD)?;
        let (value, rest) = data.split_at(n);
        *data = &rest[1..];
        Ok(value)
    }
    fn oid(data: &mut &[u8]) -> Result<ObjectId> {
        let (bytes, rest) = data.split_first_chunk::<20>().ok_or(BAD)?;
        *data = rest;
        Ok(ObjectId::from_bytes(*bytes))
    }
    let mut roots = Vec::new();
    while !data.is_empty() {
        match sig {
            b"TREE" => {
                field(&mut data, 0)?;
                let line = std::str::from_utf8(field(&mut data, b'\n')?).map_err(|_| BAD)?;
                let (entries, children) = line.split_once(' ').ok_or(BAD)?;
                children.parse::<u32>().map_err(|_| BAD)?;
                if entries != "-1" {
                    entries.parse::<u32>().map_err(|_| BAD)?;
                    roots.push((oid(&mut data)?, ObjectKind::Tree));
                }
            }
            b"REUC" => {
                field(&mut data, 0)?;
                let mut modes = [0; 3];
                for mode in &mut modes {
                    let value = std::str::from_utf8(field(&mut data, 0)?).map_err(|_| BAD)?;
                    *mode = u32::from_str_radix(value, 8).map_err(|_| BAD)?;
                }
                for mode in modes {
                    match mode {
                        0 => {}
                        0o160000 => {
                            oid(&mut data)?;
                        }
                        0o100644 | 0o100755 | 0o120000 => {
                            roots.push((oid(&mut data)?, ObjectKind::Blob))
                        }
                        _ => return Err(BAD),
                    }
                }
            }
            _ => break,
        }
    }
    Ok(roots)
}
