//! Walking commit history from a starting commit.

use std::cmp::{Ordering, Reverse};
use std::collections::hash_map::Entry;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::commit::Commit;
use crate::error::Result;
use crate::object::ObjectId;
use crate::repo::Repository;

/// A commit waiting in the priority queue.
struct Queued {
    /// Newest committer date first; on ties, the commit queued earlier wins.
    key: (i64, Reverse<u64>),
    id: ObjectId,
    commit: Commit,
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl Eq for Queued {}
impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Queued {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key)
    }
}

/// A lazy iterator over a commit and all its ancestors, newest first.
///
/// It is a graph walk, not a list walk: merge commits have several parents, so
/// it keeps a priority queue ordered by committer date and a `seen` set so a
/// commit reachable by two paths is yielded once. Commits are read only when
/// they are queued, so `log | head` never reads the whole history.
pub struct History<'a> {
    repo: &'a Repository,
    queue: BinaryHeap<Queued>,
    seen: HashSet<ObjectId>,
    next_order: u64,
}

impl<'a> History<'a> {
    /// Starts a walk at `start`.
    pub fn new(repo: &'a Repository, start: ObjectId) -> Result<Self> {
        let mut history = Self {
            repo,
            queue: BinaryHeap::new(),
            seen: HashSet::new(),
            next_order: 0,
        };
        history.enqueue(start)?;
        Ok(history)
    }

    fn enqueue(&mut self, id: ObjectId) -> Result<()> {
        if !self.seen.insert(id) {
            return Ok(());
        }
        let commit = self.repo.read_commit(&id)?;
        self.next_order += 1;
        self.queue.push(Queued {
            key: (commit.committer.when.seconds, Reverse(self.next_order)),
            id,
            commit,
        });
        Ok(())
    }
}

impl Iterator for History<'_> {
    type Item = Result<(ObjectId, Commit)>;

    fn next(&mut self) -> Option<Self::Item> {
        let Queued { id, commit, .. } = self.queue.pop()?;
        for parent in &commit.parents {
            if let Err(err) = self.enqueue(*parent) {
                return Some(Err(err));
            }
        }
        Some(Ok((id, commit)))
    }
}

/// Every commit reachable from `start` (including `start`), with each
/// commit's parents cached in `parents` so repeated walks read each only once.
fn ancestors(
    repo: &Repository,
    start: ObjectId,
    parents: &mut HashMap<ObjectId, Vec<ObjectId>>,
) -> Result<HashSet<ObjectId>> {
    let mut seen = HashSet::new();
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Entry::Vacant(slot) = parents.entry(id) {
            slot.insert(repo.read_commit(&id)?.parents);
        }
        stack.extend(parents[&id].iter().copied());
    }
    Ok(seen)
}

/// Is `ancestor` reachable from `descendant` (or equal to it)?
pub fn is_ancestor(repo: &Repository, ancestor: &ObjectId, descendant: &ObjectId) -> Result<bool> {
    let mut parents = HashMap::new();
    Ok(ancestors(repo, *descendant, &mut parents)?.contains(ancestor))
}

/// The best common ancestors of `a` and `b`: commits reachable from both that
/// are not themselves ancestors of another common commit. Usually one; a
/// "criss-cross" history can have several. Sorted newest first (ties by id).
pub fn merge_bases(repo: &Repository, a: &ObjectId, b: &ObjectId) -> Result<Vec<ObjectId>> {
    let mut parents = HashMap::new();
    let from_a = ancestors(repo, *a, &mut parents)?;
    let from_b = ancestors(repo, *b, &mut parents)?;
    let common: HashSet<ObjectId> = from_a.intersection(&from_b).copied().collect();

    // A common commit reachable from another common commit is not "best".
    // One shared `reached` set keeps this linear: each commit is expanded once.
    let mut reached: HashSet<ObjectId> = HashSet::new();
    let mut stack: Vec<ObjectId> = Vec::new();
    for id in &common {
        stack.extend(parents[id].iter().copied());
    }
    while let Some(id) = stack.pop() {
        if reached.insert(id) {
            stack.extend(parents[&id].iter().copied());
        }
    }

    let mut bases: Vec<(i64, ObjectId)> = Vec::new();
    for id in common.difference(&reached) {
        bases.push((repo.read_commit(id)?.committer.when.seconds, *id));
    }
    bases.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)));
    Ok(bases.into_iter().map(|(_, id)| id).collect())
}
