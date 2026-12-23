//! The stash stack is the reflog of a single loose ref. Preserve the original
//! log bytes when editing it, including the identity and date of each push.
use crate::object::ObjectId;
use crate::reflog::{self, Entry};
use crate::repo::{LockedWrite, Repository};
use crate::{Error, Result};

const REF: &str = "refs/stash";

pub(super) struct Stack {
    raw: Vec<u8>,
    entries: Vec<Entry>,
}

impl Stack {
    pub fn load(repo: &Repository) -> Result<Self> {
        if repo.git_dir().join("refs").is_symlink() {
            return Err(Error::InvalidRef(REF.into()));
        }
        let path = reflog::path(repo, REF)?;
        let raw = reflog::read(&path)?;
        let entries = reflog::entries(&path, &raw).collect::<Result<Vec<_>>>()?;
        let stack = Self { raw, entries };
        if stack.tip() != repo.read_pseudoref(REF)? {
            return Err(Error::StashChanged);
        }
        Ok(stack)
    }

    fn tip(&self) -> Option<ObjectId> {
        self.entries.last().map(|e| e.new)
    }

    pub fn list(&self) {
        for (n, entry) in self.entries.iter().rev().enumerate() {
            println!("stash@{{{n}}}: {}", entry.message);
        }
    }

    pub fn select(&self, spec: Option<&str>) -> Result<(usize, ObjectId)> {
        let spec = spec.unwrap_or("0");
        let digits = spec
            .strip_prefix("stash@{")
            .or_else(|| spec.strip_prefix("refs/stash@{"))
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or(spec);
        let invalid = || Error::InvalidStash(spec.into());
        if !digits.bytes().all(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        let n = digits.parse::<usize>().map_err(|_| invalid())?;
        if self.entries.is_empty() {
            return Err(Error::NoStash);
        }
        let entry = self.entries.iter().rev().nth(n).ok_or_else(invalid)?;
        Ok((n, entry.new))
    }

    pub fn push(&self, repo: &Repository, id: ObjectId, message: &str) -> Result<()> {
        // Git coalesces consecutive pushes with identical commit IDs.
        if self.tip() == Some(id) {
            return self.check(repo);
        }
        let record = reflog::action(repo, self.tip(), id, message)?;
        let mut next = self.raw.clone();
        next.extend_from_slice(record.as_bytes());
        self.prepare(repo, Some(id), &next)?.commit(repo)
    }

    pub fn prepare_drop(&self, repo: &Repository, n: usize) -> Result<Change<'_>> {
        let remove = self.entries.len() - 1 - n;
        let mut next = Vec::new();
        let mut previous = None;
        for (i, (line, entry)) in self
            .raw
            .split_inclusive(|b| *b == b'\n')
            .zip(&self.entries)
            .enumerate()
        {
            if i == remove {
                continue;
            }
            if i == remove + 1 {
                // Only the next record's old ID changes.
                next.extend_from_slice(previous.unwrap_or_else(reflog::zero).to_hex().as_bytes());
                next.extend_from_slice(&line[40..]);
            } else {
                next.extend_from_slice(line);
            }
            previous = Some(entry.new);
        }
        self.prepare(repo, previous, &next)
    }

    fn check(&self, repo: &Repository) -> Result<()> {
        if self.tip() != repo.read_pseudoref(REF)?
            || self.raw != reflog::read(&reflog::path(repo, REF)?)?
        {
            return Err(Error::StashChanged);
        }
        Ok(())
    }

    fn prepare(&self, repo: &Repository, next: Option<ObjectId>, raw: &[u8]) -> Result<Change<'_>> {
        let tip = next.map(|id| format!("{id}\n")).unwrap_or_default();
        let reference = LockedWrite::prepare(&repo.git_dir().join(REF), tip.as_bytes())?;
        let log = LockedWrite::prepare(&reflog::path(repo, REF)?, raw)?;
        self.check(repo)?;
        Ok(Change {
            before: self,
            reference,
            log,
            next,
        })
    }
}

/// Pop keeps both locks through application. Dropping this value cancels
/// removal on any conflict or preflight failure.
pub(super) struct Change<'a> {
    before: &'a Stack,
    reference: LockedWrite,
    log: LockedWrite,
    next: Option<ObjectId>,
}

impl Change<'_> {
    pub fn commit(self, repo: &Repository) -> Result<()> {
        self.before.check(repo)?;
        let root = repo.git_dir();
        // A middle drop only changes the log. Keep the ref locked until
        // the new log is in place so the selected position cannot shift.
        if self.next == self.before.tip() {
            return self.log.commit();
        }
        let published = if self.next.is_none() {
            self.reference.remove(&root.join("refs"))?;
            self.log.remove(&root.join("logs/refs"))
        } else {
            self.reference.commit()?;
            self.log.commit()
        };
        if let Err(error) = published {
            // The old log is still intact. Restore its tip if another writer
            // has not taken over in the meantime.
            let old = self.before.tip();
            let bytes = old.map(|id| format!("{id}\n")).unwrap_or_default();
            let rollback = LockedWrite::prepare(&root.join(REF), bytes.as_bytes())?;
            if repo.read_pseudoref(REF)? == self.next {
                if old.is_some() {
                    rollback.commit()?;
                } else {
                    rollback.remove(&root.join("refs"))?;
                }
            }
            return Err(error);
        }
        Ok(())
    }
}
