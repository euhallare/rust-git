//! Walking commit history from a starting commit.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashSet};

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
