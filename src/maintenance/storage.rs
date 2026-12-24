//! Inventory each copy, including objects hidden by a loose or packed duplicate.
use super::*;
use crate::{
    graph,
    object::{self, Object},
    pack::Pack,
    tree,
};
use std::os::unix::fs::MetadataExt;

#[derive(PartialEq, Eq)]
pub(super) struct Stamp {
    device: u64,
    inode: u64,
    len: u64,
    change: (i64, i64),
    pub modified: SystemTime,
}

pub(super) fn stamp(path: &Path) -> Result<Stamp> {
    let meta = path.symlink_metadata().map_err(Error::at(path))?;
    if !meta.is_file() {
        return Err(Error::UnsafePath(path.into()));
    }
    Ok(Stamp {
        device: meta.dev(),
        inode: meta.ino(),
        len: meta.len(),
        change: (meta.ctime(), meta.ctime_nsec()),
        modified: meta.modified().map_err(Error::at(path))?,
    })
}

pub(super) type Snapshot = BTreeMap<PathBuf, Stamp>;

pub(super) fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_symlink() => Err(Error::UnsafePath(path.into())),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::at(path)(e)),
    }
}

// All traversed paths are rooted at the repository. Check each directory
// before descending, including fanout directories and nested reflogs.
pub(super) fn files(dir: &Path) -> Result<Snapshot> {
    let mut paths = Snapshot::new();
    if !exists(dir)? {
        return Ok(paths);
    }
    let mut todo = vec![dir.to_owned()];
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(&dir).map_err(Error::at(&dir))? {
            let entry = entry.map_err(Error::at(&dir))?;
            let path = entry.path();
            if entry.file_type().map_err(Error::at(&path))?.is_dir() {
                todo.push(path);
            } else {
                let meta = stamp(&path)?;
                paths.insert(path, meta);
            }
        }
    }
    Ok(paths)
}

pub(super) fn snapshot(dir: &Path) -> Result<Snapshot> {
    let paths = files(dir)?;
    for path in paths.keys() {
        let rel = path
            .strip_prefix(dir)
            .map_err(|_| Error::UnsafePath(path.clone()))?;
        if rel == Path::new("info/alternates")
            || rel == Path::new("info/http-alternates")
            || (rel.starts_with("pack") && rel.components().count() != 2)
            || rel == Path::new("pack/multi-pack-index")
            || matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("promisor" | "lock")
            )
        {
            return Err(Error::Integrity(format!(
                "unsupported or busy object store: {}",
                path.display()
            )));
        }
    }
    Ok(paths)
}

pub(super) struct Node {
    pub kind: ObjectKind,
    edges: Vec<(ObjectId, ObjectKind)>,
}

#[derive(Default)]
pub(super) struct Inventory {
    pub nodes: BTreeMap<ObjectId, Node>,
    pub loose: BTreeMap<PathBuf, ObjectId>,
    pub packs: BTreeMap<PathBuf, BTreeSet<ObjectId>>,
}

pub(super) fn verify_pack(path: &Path) -> Result<Pack> {
    Pack::open(path).map_err(|e| {
        Error::Integrity(format!(
            "{} / {}: {e}",
            path.display(),
            path.with_extension("idx").display()
        ))
    })
}

impl Inventory {
    pub fn read(dir: &Path, paths: &Snapshot) -> Result<Self> {
        let mut db = Self::default();
        for path in paths.keys() {
            let rel = path
                .strip_prefix(dir)
                .map_err(|_| Error::UnsafePath(path.clone()))?;
            if rel.starts_with("info") {
                continue;
            }
            if rel.starts_with("pack") {
                match path.extension().and_then(|s| s.to_str()) {
                    Some("idx") if !paths.contains_key(&path.with_extension("pack")) => {
                        return Err(Error::Integrity(format!(
                            "missing pack for {}",
                            path.display()
                        )));
                    }
                    Some("pack") => {
                        for ext in ["keep", "mtimes"] {
                            let marker = path.with_extension(ext);
                            if exists(&marker)? && !paths.contains_key(&marker) {
                                return Err(Error::UnsafePath(marker));
                            }
                        }
                        let pack = verify_pack(path)?;
                        for id in pack.ids() {
                            let obj = pack
                                .read(id)
                                .map_err(|e| {
                                    Error::Integrity(format!("{} object {id}: {e}", path.display()))
                                })?
                                .ok_or(Error::ObjectNotFound(id))?;
                            db.add(id, obj)?;
                        }
                        db.packs.insert(path.clone(), pack.ids().collect());
                    }
                    _ => {}
                }
                continue;
            }
            let bad = || Error::Integrity(format!("invalid loose object path {}", path.display()));
            let Some((prefix, suffix)) = rel.to_str().and_then(|s| s.split_once('/')) else {
                return Err(bad());
            };
            if prefix.len() != 2
                || suffix.len() != 38
                || prefix
                    .bytes()
                    .chain(suffix.bytes())
                    .any(|b| b.is_ascii_uppercase())
            {
                return Err(bad());
            }
            let id = format!("{prefix}{suffix}").parse().map_err(|_| bad())?;
            db.add(
                id,
                object::from_loose(id, &fs::read(path).map_err(Error::at(path))?)?,
            )?;
            db.loose.insert(path.clone(), id);
        }
        for (id, node) in &db.nodes {
            for &(target, kind) in &node.edges {
                db.require(target, Some(kind), &format!("{} {id}", node.kind))?;
            }
        }
        Ok(db)
    }

    fn add(&mut self, id: ObjectId, obj: Object) -> Result<()> {
        let bad = |reason: &str| Error::Integrity(format!("{} {id}: {reason}", obj.kind));
        let edges = graph::dependencies(id, &obj).map_err(|e| bad(&e.to_string()))?;
        match obj.kind {
            ObjectKind::Tree => {
                if tree::encode(&tree::parse(&obj.content)?) != obj.content {
                    return Err(bad("noncanonical tree order or mode"));
                }
            }
            ObjectKind::Tag => {
                if !obj
                    .content
                    .split(|b| *b == b'\n')
                    .nth(2)
                    .is_some_and(|line| line.starts_with(b"tag ") && line.len() > 4)
                {
                    return Err(bad("invalid tag name header"));
                }
            }
            ObjectKind::Commit => {
                let headers = std::str::from_utf8(&obj.content)
                    .ok()
                    .and_then(|s| s.split_once("\n\n"))
                    .ok_or_else(|| bad("invalid commit headers"))?
                    .0;
                let mut lines = headers.lines().peekable();
                if !lines.next().is_some_and(|s| s.starts_with("tree ")) {
                    return Err(bad("expected tree header"));
                }
                while lines.next_if(|s| s.starts_with("parent ")).is_some() {}
                if !lines.next().is_some_and(|s| s.starts_with("author "))
                    || !lines.next().is_some_and(|s| s.starts_with("committer "))
                    || lines.any(|line| {
                        matches!(
                            line.split(' ').next(),
                            Some("tree" | "parent" | "author" | "committer")
                        )
                    })
                    || headers.contains('\0')
                {
                    return Err(bad("invalid commit headers"));
                }
            }
            ObjectKind::Blob => {}
        }
        self.nodes.insert(
            id,
            Node {
                kind: obj.kind,
                edges,
            },
        );
        Ok(())
    }

    pub fn require(&self, id: ObjectId, expected: Option<ObjectKind>, source: &str) -> Result<()> {
        let Some(node) = self.nodes.get(&id) else {
            return Err(Error::Integrity(format!(
                "missing object {id} referenced by {source}"
            )));
        };
        if let Some(kind) = expected
            && kind != node.kind
        {
            return Err(Error::Integrity(format!(
                "{source} expected {kind} {id}, found {}",
                node.kind
            )));
        }
        Ok(())
    }

    // Roots and edges have already been checked against the complete inventory.
    pub fn walk(&self, roots: impl IntoIterator<Item = ObjectId>) -> BTreeSet<ObjectId> {
        let mut todo: Vec<_> = roots.into_iter().collect();
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if seen.insert(id) {
                todo.extend(self.nodes[&id].edges.iter().map(|&(id, _)| id));
            }
        }
        seen
    }
    // Remove referrers first. If removal stops halfway, every remaining
    // expired object still has its dependencies.
    pub fn prune_order(&self, mut expired: BTreeMap<ObjectId, PathBuf>) -> Result<Vec<PathBuf>> {
        let mut incoming = BTreeMap::<ObjectId, usize>::new();
        for id in expired.keys() {
            for (target, _) in &self.nodes[id].edges {
                if expired.contains_key(target) {
                    *incoming.entry(*target).or_default() += 1;
                }
            }
        }
        let mut ready: BTreeSet<_> = expired
            .keys()
            .filter(|id| !incoming.contains_key(*id))
            .copied()
            .collect();
        let mut paths = Vec::new();
        while let Some(id) = ready.pop_first() {
            let path = expired
                .remove(&id)
                .ok_or_else(|| Error::Integrity("invalid prune order".into()))?;
            paths.push(path);
            for (target, _) in &self.nodes[&id].edges {
                if let Some(n) = incoming.get_mut(target) {
                    *n -= 1;
                    if *n == 0 {
                        ready.insert(*target);
                    }
                }
            }
        }
        if !expired.is_empty() {
            return Err(Error::Integrity("cyclic object graph".into()));
        }
        Ok(paths)
    }
}
