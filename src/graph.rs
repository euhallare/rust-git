//! Traverse and validate the object dependencies shared by repack and local transfers.
use crate::{
    Error, Result,
    commit::Commit,
    object::{Object, ObjectId, ObjectKind},
    repo::Repository,
    revision,
    tree::{self, EntryMode},
};
use std::collections::{HashMap, HashSet};

pub(crate) fn reachable(
    repo: &Repository,
    roots: impl IntoIterator<Item = ObjectId>,
) -> Result<Vec<ObjectId>> {
    let mut ids = Vec::new();
    let mut todo: Vec<_> = roots.into_iter().map(|id| (id, None)).collect();
    let mut seen = HashMap::new();
    while let Some((id, want)) = todo.pop() {
        let kind = if let Some(&kind) = seen.get(&id) {
            kind
        } else {
            repo.check_object_path(&id)?;
            let obj = repo.read_object(&id)?;
            todo.extend(
                dependencies(id, &obj)?
                    .into_iter()
                    .map(|(id, kind)| (id, Some(kind))),
            );
            ids.push(id);
            seen.insert(id, obj.kind);
            obj.kind
        };
        if want.is_some_and(|expected| expected != kind) {
            return Err(Error::CorruptObject {
                id,
                reason: "unexpected dependency type",
            });
        }
    }
    Ok(ids)
}

pub(crate) fn dependencies(id: ObjectId, obj: &Object) -> Result<Vec<(ObjectId, ObjectKind)>> {
    let mut edges = Vec::new();
    match obj.kind {
        ObjectKind::Commit => {
            let commit = Commit::parse(&obj.content)?;
            edges.extend(commit.parents.into_iter().map(|p| (p, ObjectKind::Commit)));
            edges.push((commit.tree, ObjectKind::Tree));
        }
        ObjectKind::Tree => {
            let mut names = HashSet::new();
            for e in tree::parse(&obj.content)? {
                if matches!(e.name.as_slice(), b"" | b"." | b"..")
                    || e.name.eq_ignore_ascii_case(b".git")
                    || e.name.contains(&b'/')
                    || !names.insert(e.name)
                {
                    return Err(Error::InvalidTree("unsafe or duplicate path component"));
                }
                if e.mode != EntryMode::Submodule {
                    edges.push((e.id, e.mode.kind()));
                }
            }
        }
        ObjectKind::Tag => {
            let target = revision::tag_target(id, &obj.content)?;
            let kind = obj
                .content
                .split(|b| *b == b'\n')
                .nth(1)
                .and_then(|s| s.strip_prefix(b"type "))
                .and_then(ObjectKind::parse)
                .ok_or(Error::CorruptObject {
                    id,
                    reason: "invalid tag type",
                })?;
            edges.push((target, kind));
        }
        ObjectKind::Blob => {}
    }
    Ok(edges)
}
