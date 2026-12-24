//! Pair deleted and added paths without recording history in the index.
use crate::{
    checkout::Snapshot,
    diff,
    error::{Error, Result},
    index::Index,
    object::ObjectKind,
    repo::Repository,
    tree::EntryMode,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

// Retain score precision when ordering candidates with the same percentage.
const MAX_SCORE: usize = 60_000;
const MAX_PAIRS: usize = 1_000_000;

#[derive(Debug)]
pub(crate) struct Rename {
    pub from: Vec<u8>,
    pub score: usize,
}
pub(crate) type Renames = BTreeMap<Vec<u8>, Rename>;

pub(crate) fn staged(
    repo: &Repository,
    head: &Snapshot,
    index: &Index,
    include: impl Fn(&[u8]) -> bool,
) -> Result<Renames> {
    let conflicts: HashSet<_> = index.conflicts().map(|(p, _)| p).collect();
    let deleted = head
        .iter()
        .filter(|(p, _)| !index.tracks(p) && !conflicts.contains(p.as_slice()) && include(p))
        .map(|(p, v)| (p.clone(), *v))
        .collect();
    let added = index
        .iter()
        .filter(|(p, _)| !head.contains_key(*p) && include(p))
        .map(|(p, e)| (p.to_vec(), (e.mode, e.id)))
        .collect();
    detect(repo, &deleted, &added)
}

fn regular(mode: EntryMode) -> bool {
    matches!(mode, EntryMode::File | EntryMode::Executable)
}

fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(|b| *b == b'/').next().unwrap()
}

pub(crate) fn detect(repo: &Repository, base: &Snapshot, side: &Snapshot) -> Result<Renames> {
    let mut sources: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (p, &(mode, id)) in base {
        if !side.contains_key(p) && mode != EntryMode::Submodule {
            sources.entry(id).or_default().push((p, mode));
        }
    }
    let mut moves = Renames::new();
    let mut added = Vec::new();
    for (to, &(mode, id)) in side {
        if base.contains_key(to) {
            continue;
        }
        if let Some(group) = sources.get_mut(&id)
            && let Some(i) = group
                .iter()
                .position(|(p, m)| regular(*m) == regular(mode) && basename(p) == basename(to))
                .or_else(|| group.iter().position(|(_, m)| regular(*m) == regular(mode)))
        {
            let (from, _) = group.remove(i);
            moves.insert(
                to.clone(),
                Rename {
                    from: from.clone(),
                    score: 100,
                },
            );
        } else if regular(mode) {
            added.push((to, id));
        }
    }
    let deleted: Vec<_> = sources
        .into_values()
        .flatten()
        .filter(|(_, m)| regular(*m))
        .map(|(p, _)| p)
        .collect();
    // Keep exact matches even when the inexact search would be quadratic.
    if added.is_empty()
        || deleted.is_empty()
        || added.len().saturating_mul(deleted.len()) > MAX_PAIRS
    {
        return Ok(moves);
    }
    let mut spans = HashMap::new();
    for id in deleted
        .iter()
        .map(|p| base[*p].1)
        .chain(added.iter().map(|x| x.1))
    {
        if let std::collections::hash_map::Entry::Vacant(slot) = spans.entry(id) {
            let obj = repo.read_object(&id)?;
            if obj.kind != ObjectKind::Blob {
                return Err(Error::NotABlob(id));
            }
            slot.insert(Spans::new(&obj.content));
        }
    }
    let mut candidates = Vec::new();
    for (to, id) in added {
        for &from in &deleted {
            let score = spans[&base[from].1].score(&spans[&id]);
            if score >= MAX_SCORE / 2 {
                candidates.push((Reverse(score), basename(from) != basename(to), to, from));
            }
        }
    }
    candidates.sort_unstable();
    let mut used = HashSet::new();
    for (Reverse(score), _, to, from) in candidates {
        if !moves.contains_key(to) && used.insert(from) {
            moves.insert(
                to.clone(),
                Rename {
                    from: from.clone(),
                    score: score * 100 / MAX_SCORE,
                },
            );
        }
    }
    Ok(moves)
}

// Git counts copied bytes in newline- or 64-byte-terminated spans.
// Repeated spans contribute at most the smaller of the two byte counts.
struct Spans {
    size: usize,
    counts: HashMap<u32, usize>,
}

impl Spans {
    fn new(data: &[u8]) -> Self {
        let text = !diff::is_binary(data);
        let mut counts = HashMap::new();
        let (mut a, mut b, mut n) = (0u32, 0u32, 0);
        for (i, &byte) in data.iter().enumerate() {
            if text && byte == b'\r' && data.get(i + 1) == Some(&b'\n') {
                continue;
            }
            (a, b) = (
                ((a << 7) ^ (b >> 25)).wrapping_add(byte as u32),
                (b << 7) ^ (a >> 25),
            );
            n += 1;
            if n == 64 || byte == b'\n' {
                let hash = a.wrapping_add(b.wrapping_mul(0x61)) % 107927;
                *counts.entry(hash).or_default() += n;
                (a, b, n) = (0, 0, 0);
            }
        }
        Self {
            size: data.len(),
            counts,
        }
    }

    fn score(&self, other: &Self) -> usize {
        let size = self.size.max(other.size);
        if size == 0 || self.size.min(other.size) * 2 < size {
            return 0;
        }
        let copied: usize = self
            .counts
            .iter()
            .map(|(k, v)| *v.min(other.counts.get(k).unwrap_or(&0)))
            .sum();
        ((copied as u64 * MAX_SCORE as u64) / size as u64) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::hash_object;

    #[test]
    fn limit_preserves_exact_matches_without_loading_other_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, _) = Repository::init(dir.path()).unwrap();
        let snapshot = |prefix: &str| -> Snapshot {
            (0..1001)
                .map(|i| {
                    let path = format!("{prefix}{i}").into_bytes();
                    let id = hash_object(ObjectKind::Blob, &path);
                    (path, (EntryMode::File, id))
                })
                .collect()
        };
        let old = snapshot("old");
        let mut new = snapshot("new");
        new.insert(b"exact".to_vec(), old[b"old0".as_slice()]);
        let moves = detect(&repo, &old, &new).unwrap();
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[b"exact".as_slice()].from, b"old0");
    }
}
