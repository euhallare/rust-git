//! `status`: compare `HEAD`, the index and the working tree.
//!
//! Three questions, answered independently:
//! 1. `HEAD` vs index: what is staged?
//! 2. index vs working tree: what changed since staging?
//! 3. working tree vs index: what is untracked (and not ignored)?
//!
//! Output is Git's short/porcelain v1 form: `XY path`, where `X` is the staged
//! state, `Y` the unstaged state, and `??` marks untracked paths. Staged renames show both paths.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::checkout::snapshot_of_head;
use crate::error::{Error, Result};
use crate::ignore::Ignore;
use crate::index::{Index, IndexEntry};
use crate::repo::{GIT_DIR_NAME, Repository};
use crate::tree::EntryMode;
use crate::worktree;

/// How one side of a path differs from the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Renamed,
    Unmerged,
    Added,
    Modified,
    Deleted,
    /// A regular file became a symlink or vice versa.
    TypeChanged,
}

impl Change {
    fn letter(self) -> u8 {
        match self {
            Self::Unmerged => b'U',
            Self::Renamed => b'R',
            Self::Added => b'A',
            Self::Modified => b'M',
            Self::Deleted => b'D',
            Self::TypeChanged => b'T',
        }
    }
}

/// The two columns of a short-status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStatus {
    /// `HEAD` vs index (left column).
    pub staged: Option<Change>,
    /// Index vs working tree (right column).
    pub unstaged: Option<Change>,
}

/// The full result of a `status` run.
#[derive(Debug, Default)]
pub struct Status {
    pub renames: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Tracked paths that differ somewhere, sorted by path bytes.
    pub changes: BTreeMap<Vec<u8>, PathStatus>,
    /// Untracked, non-ignored paths. Directories end in `/` and are listed as a
    /// whole when nothing inside them is tracked.
    pub untracked: Vec<Vec<u8>>,
}

/// Computes the status of `repo`.
pub fn compute(repo: &Repository) -> Result<Status> {
    let head = snapshot_of_head(repo)?;
    let index = Index::load(repo)?;
    let mut status = Status::default();

    for (path, entry) in index.iter() {
        let staged = match head.get(path) {
            None => Some(Change::Added),
            Some(&(mode, id)) if (mode, id) != (entry.mode, entry.id) => {
                Some(classify(mode, entry.mode))
            }
            Some(_) => None,
        };
        let unstaged = worktree_change(repo.work_tree(), path, entry)?;
        if staged.is_some() || unstaged.is_some() {
            status
                .changes
                .insert(path.to_vec(), PathStatus { staged, unstaged });
        }
    }
    for path in head.keys() {
        if !index.tracks(path) {
            status.changes.insert(
                path.clone(),
                PathStatus {
                    staged: Some(Change::Deleted),
                    unstaged: None,
                },
            );
        }
    }

    for (to, rename) in crate::rename::staged(repo, &head, &index, |_| true)? {
        status.changes.remove(&rename.from);
        status.changes.get_mut(&to).unwrap().staged = Some(Change::Renamed);
        status.renames.insert(to, rename.from);
    }
    for (path, stages) in index.conflicts() {
        use Change::{Added, Deleted, Unmerged};
        let (left, right) = match stages.each_ref().map(Option::is_some) {
            [true, true, true] => (Unmerged, Unmerged),
            [true, true, false] => (Unmerged, Deleted),
            [true, false, true] => (Deleted, Unmerged),
            [true, false, false] => (Deleted, Deleted),
            [false, true, true] => (Added, Added),
            [false, true, false] => (Added, Unmerged),
            [false, false, true] => (Unmerged, Added),
            [false, false, false] => return Err(Error::InvalidIndex("empty conflict")),
        };
        status.changes.insert(
            path.to_vec(),
            PathStatus {
                staged: Some(left),
                unstaged: Some(right),
            },
        );
    }

    let mut walker = Untracked {
        index: &index,
        ignore: Ignore::new(repo)?,
        found: Vec::new(),
    };
    walker.walk(repo.work_tree(), b"", true)?;
    status.untracked = walker.found;
    status.untracked.sort();
    Ok(status)
}

/// `Modified`, unless the file switched between regular file and symlink.
fn classify(old: EntryMode, new: EntryMode) -> Change {
    if (old == EntryMode::Symlink) == (new == EntryMode::Symlink) {
        Change::Modified
    } else {
        Change::TypeChanged
    }
}

/// How the file on disk differs from its index entry, if at all.
///
/// Always re-hashes the file. Git skips that when the cached stat data matches;
/// doing so safely needs the "racily clean" check, so it is left out for now.
fn worktree_change(work_tree: &Path, path: &[u8], entry: &IndexEntry) -> Result<Option<Change>> {
    if entry.mode == EntryMode::Submodule {
        return Ok(None); // submodules are not supported
    }
    let abs = work_tree.join(OsStr::from_bytes(path));
    Ok(match worktree::working_entry(&abs)? {
        // A directory where a file used to be counts as the file being gone.
        None | Some((EntryMode::Tree, _)) => Some(Change::Deleted),
        Some((mode, id)) if (mode, id) != (entry.mode, entry.id) => {
            Some(classify(entry.mode, mode))
        }
        Some(_) => None,
    })
}

/// Walks the working tree looking for paths the index doesn't know about.
struct Untracked<'a> {
    index: &'a Index,
    ignore: Ignore,
    found: Vec<Vec<u8>>,
}

impl Untracked<'_> {
    /// Walks `abs` (work-tree-relative path `rel`). With `collect` the
    /// untracked paths are recorded; without it the walk stops at the first one.
    /// Returns whether anything untracked was seen.
    fn walk(&mut self, abs: &Path, rel: &[u8], collect: bool) -> Result<bool> {
        let pushed = self.ignore.push_dir(abs, rel)?;
        let result = self.walk_entries(abs, rel, collect);
        if pushed {
            self.ignore.pop(); // also on error, so the stack stays balanced
        }
        result
    }

    fn walk_entries(&mut self, abs: &Path, rel: &[u8], collect: bool) -> Result<bool> {
        let mut any = false;
        for item in fs::read_dir(abs).map_err(Error::at(abs))? {
            let item = item.map_err(Error::at(abs))?;
            let name = item.file_name();
            if name == GIT_DIR_NAME {
                continue;
            }
            let path = item.path();
            let file_type = item.file_type().map_err(Error::at(&path))?;
            let child = worktree::join_rel(rel, name.as_bytes());

            if file_type.is_dir() {
                // A directory sitting where a tracked *file* is recorded: Git
                // treats the name as tracked and lists nothing inside it (the
                // file itself already shows up as deleted).
                if self.index.tracks(&child) {
                    continue;
                }
                if self.ignore.is_ignored(&child, true) {
                    continue; // tracked files inside are reported via the index
                }
                if self.index.contains_dir(&child) {
                    any |= self.walk(&path, &child, collect)?;
                } else if self.walk(&path, &child, false)? {
                    // Untracked directory: show it as one `dir/` entry.
                    any = true;
                    if collect {
                        let mut shown = child;
                        shown.push(b'/');
                        self.found.push(shown);
                    }
                }
            } else if file_type.is_file() || file_type.is_symlink() {
                if self.index.tracks(&child) || self.ignore.is_ignored(&child, false) {
                    continue;
                }
                any = true;
                if collect {
                    self.found.push(child);
                }
            }
            if any && !collect {
                return Ok(true);
            }
        }
        Ok(any)
    }
}

impl Status {
    /// Whether there is nothing to report.
    pub fn is_clean(&self) -> bool {
        self.changes.is_empty() && self.untracked.is_empty()
    }

    /// Writes the short format: tracked changes first, then untracked paths.
    pub fn write_short<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let letter = |change: Option<Change>| change.map_or(b' ', Change::letter);
        for (path, st) in &self.changes {
            out.write_all(&[letter(st.staged), letter(st.unstaged), b' '])?;
            if let Some(from) = self.renames.get(path) {
                out.write_all(&quote_path(from))?;
                out.write_all(b" -> ")?;
            }
            out.write_all(&quote_path(path))?;
            out.write_all(b"\n")?;
        }
        for path in &self.untracked {
            out.write_all(b"?? ")?;
            out.write_all(&quote_path(path))?;
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}

/// Printable ASCII: the bytes Git leaves unescaped.
fn is_printable(b: u8) -> bool {
    (0x20..0x7f).contains(&b)
}

/// Quotes a path the way Git's short status does (`core.quotePath` on): a path
/// with a space, quote, backslash, control character or non-ASCII byte is
/// wrapped in double quotes, with those bytes written as C-style escapes.
fn quote_path(path: &[u8]) -> Vec<u8> {
    quote_path_with(path, true)
}

/// [`quote_path`], where `quote_space` says whether a space alone forces
/// quotes (`status` does, `diff` headers don't).
pub(crate) fn quote_path_with(path: &[u8], quote_space: bool) -> Vec<u8> {
    let needs_quotes = path
        .iter()
        .copied()
        .any(|b| !is_printable(b) || matches!(b, b'"' | b'\\') || (quote_space && b == b' '));
    if !needs_quotes {
        return path.to_vec();
    }
    let mut out = vec![b'"'];
    for &b in path {
        match b {
            0x07 => out.extend_from_slice(b"\\a"),
            0x08 => out.extend_from_slice(b"\\b"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            0x0b => out.extend_from_slice(b"\\v"),
            0x0c => out.extend_from_slice(b"\\f"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b if !is_printable(b) => out.extend_from_slice(format!("\\{b:03o}").as_bytes()),
            b => out.push(b),
        }
    }
    out.push(b'"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paths_are_not_quoted() {
        assert_eq!(quote_path(b"src/main.rs"), b"src/main.rs");
    }

    #[test]
    fn special_bytes_are_escaped_like_git() {
        assert_eq!(quote_path(b"with space"), b"\"with space\"");
        assert_eq!(quote_path(b"a\"b\\c\n"), b"\"a\\\"b\\\\c\\n\"");
        assert_eq!(quote_path("é".as_bytes()), b"\"\\303\\251\"");
        assert_eq!(quote_path(b"\x7f"), b"\"\\177\"");
    }
}
