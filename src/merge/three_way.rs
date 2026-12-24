//! Path decisions for a single merge base. The working copy of a conflicted
//! file is separate from its original blob IDs in stages 1, 2 and 3.

use std::collections::{BTreeMap, BTreeSet};

use super::content;
use crate::checkout::Snapshot;
use crate::diff;
use crate::error::{Error, Result};
use crate::index::{IndexEntry, Stages};
use crate::object::{ObjectId, ObjectKind};
use crate::repo::Repository;
use crate::tree::EntryMode;

type File = (EntryMode, ObjectId);

#[derive(Default)]
pub(crate) struct Plan {
    pub files: Snapshot,
    pub conflicts: BTreeMap<Vec<u8>, Stages>,
}

pub(crate) fn plan(
    repo: &Repository,
    base: &Snapshot,
    ours: &Snapshot,
    theirs: &Snapshot,
    labels: Option<[&str; 2]>,
) -> Result<Plan> {
    let paths: BTreeSet<&[u8]> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .map(Vec::as_slice)
        .collect();
    let left = crate::rename::detect(repo, base, ours)?;
    let right = crate::rename::detect(repo, base, theirs)?;
    let mut destinations = BTreeMap::new();
    for (i, moves) in [left, right].into_iter().enumerate() {
        for (to, movement) in moves {
            destinations.entry(movement.from).or_insert([None, None])[i] = Some(to);
        }
    }
    let mut plan = Plan::default();
    let mut inputs = BTreeMap::new();
    for &path in &paths {
        for (i, &byte) in path.iter().enumerate() {
            if byte == b'/' && paths.contains(&path[..i]) {
                return Err(Error::Unsupported("file/directory collisions in a merge"));
            }
        }
        let versions = [base, ours, theirs].map(|tree| tree.get(path).copied());
        inputs.insert(path.to_vec(), versions);
    }

    // Align the ancestor and the opposite side's edits at the new path.
    // A divergent move keeps three separate unmerged index paths.
    let mut forced = BTreeSet::new();
    let mut origins = BTreeMap::new();
    for (from, [a, b]) in destinations {
        if let (Some(x), Some(y)) = (&a, &b)
            && x != y
        {
            forced.extend([from, x.clone(), y.clone()]);
            continue;
        }
        let [ancestor, old_left, old_right] = inputs.remove(&from).unwrap();
        let to = a.as_ref().or(b.as_ref()).unwrap();
        let target = inputs.get_mut(to).unwrap();
        if a.is_some() && b.is_some() {
            target[0] = ancestor;
            continue;
        }
        let (moved, other, edit) = if a.is_some() {
            (1, 2, old_right)
        } else {
            (2, 1, old_left)
        };
        if target[other].is_some() {
            // A competing addition occupies the destination. First carry
            // edits across the move, then merge the two additions.
            let mut versions = *target;
            versions[0] = ancestor;
            versions[other] = edit;
            if edit.is_some() {
                let (merged, conflict) = decide(repo, versions, labels)?;
                target[moved] = merged;
                if conflict {
                    forced.insert(to.clone());
                }
            }
        } else {
            target[0] = ancestor;
            target[other] = edit;
            if edit.is_none() {
                forced.insert(to.clone());
            }
            origins.insert(to.clone(), (other, from));
        }
    }
    for (path, versions) in inputs {
        let names;
        let labels = if let (Some((other, from)), Some(labels)) = (origins.get(&path), labels) {
            names = [0, 1].map(|i| {
                let name = if i + 1 == *other { from } else { &path };
                format!("{}:{}", labels[i], String::from_utf8_lossy(name))
            });
            Some(names.each_ref().map(String::as_str))
        } else {
            labels
        };
        let (mut file, mut conflict) = decide(repo, versions, labels)?;
        if forced.contains(&path) {
            conflict = true;
            file = file.or(versions[1]).or(versions[2]);
        }
        if let Some(file) = file {
            plan.files.insert(path.to_vec(), file);
        }
        if conflict {
            let stages = versions.map(|file| {
                file.map(|(mode, id)| IndexEntry {
                    mode,
                    id,
                    stat: Default::default(),
                })
            });
            plan.conflicts.insert(path.to_vec(), stages);
        }
    }
    Ok(plan)
}

fn decide(
    repo: &Repository,
    [base, ours, theirs]: [Option<File>; 3],
    labels: Option<[&str; 2]>,
) -> Result<(Option<File>, bool)> {
    let modes = [base, ours, theirs]
        .into_iter()
        .flatten()
        .map(|(mode, _)| mode);
    if modes.clone().any(|m| m == EntryMode::Submodule) && (base != ours || base != theirs) {
        return Err(Error::Unsupported("submodule changes in a merge"));
    }
    if ours == theirs || theirs == base {
        return Ok((ours, false));
    }
    if ours == base {
        return Ok((theirs, false));
    }
    let (Some((om, oid)), Some((tm, tid))) = (ours, theirs) else {
        // Modify/delete: leave the modified version for the user to inspect.
        return Ok((ours.or(theirs), true));
    };
    if om == EntryMode::Symlink && tm == EntryMode::Symlink {
        return Ok((ours, true));
    }
    if modes.clone().any(|m| m == EntryMode::Symlink) {
        return Err(Error::Unsupported("incompatible file types in a merge"));
    }

    // Merge the executable bit independently of changes to the blob. With
    // two new files and different modes there is no base to break the tie.
    let mode_conflict = base.is_none() && om != tm;
    let mode = if base.is_some_and(|(m, _)| m == om) {
        tm
    } else {
        om
    };
    let base_id = base.map(|(_, id)| id);
    if oid == tid || base_id == Some(tid) {
        return Ok((Some((mode, oid)), mode_conflict));
    }
    if base_id == Some(oid) {
        return Ok((Some((mode, tid)), mode_conflict));
    }

    let load = |id: ObjectId| {
        let obj = repo.read_object(&id)?;
        if obj.kind != ObjectKind::Blob {
            return Err(Error::NotABlob(id));
        }
        Ok(obj.content)
    };
    let ancestor = base_id.map(load).transpose()?.unwrap_or_default();
    let left = load(oid)?;
    let right = load(tid)?;
    if [&ancestor, &left, &right]
        .iter()
        .any(|data| diff::is_binary(data))
    {
        return Ok((Some((mode, oid)), true));
    }
    // Index-only merges need the conflict decision but never the markers.
    let merged = content::merge(&ancestor, &left, &right, labels.unwrap_or(["", ""]));
    if labels.is_none() && (merged.conflicted || mode_conflict) {
        return Ok((ours, true));
    }
    let id = repo.write_object(ObjectKind::Blob, &merged.data)?;
    Ok((Some((mode, id)), mode_conflict || merged.conflicted))
}
