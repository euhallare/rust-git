//! `diff` at the repository level: pick the file pairs to compare and print
//! them in `git diff`'s format (`diff --git` header, mode lines, `index` line,
//! `---`/`+++` labels, then the hunks from [`crate::diff`]).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;

use crate::checkout::snapshot_of_head;
use crate::diff;
use crate::error::{Error, Result};
use crate::index::Index;
use crate::object::{self, ObjectId, ObjectKind};
use crate::repo::Repository;
use crate::status::quote_path_with;
use crate::tree::EntryMode;
use crate::worktree;

/// A file as recorded in a tree or the index: its mode and blob id.
type State = (EntryMode, ObjectId);

/// One side of a comparison: a file's mode, blob id and content.
#[derive(Debug)]
pub struct Side {
    pub mode: EntryMode,
    pub id: ObjectId,
    pub data: Vec<u8>,
}

/// A path that differs, with its old and new state (`None` = absent).
/// Two absent sides denote an unmerged path without a stage zero comparison.
#[derive(Debug)]
pub struct FilePair {
    pub(crate) rename: Option<crate::rename::Rename>,
    pub path: Vec<u8>,
    pub old: Option<Side>,
    pub new: Option<Side>,
}

/// Collects the differing files, sorted by path.
///
/// Without `cached` it compares the index (old) with the working tree (new);
/// with it, `HEAD` (old) with the index (new). `filters` limits the result to
/// those paths or directories; an empty filter list, or an empty path, means all.
pub fn collect(repo: &Repository, cached: bool, filters: &[Vec<u8>]) -> Result<Vec<FilePair>> {
    let selected = |path: &[u8]| {
        filters.is_empty()
            || filters.iter().any(|f| {
                f.is_empty()
                    || path == f.as_slice()
                    || (path.starts_with(f) && path.get(f.len()) == Some(&b'/'))
            })
    };
    let mut pairs = Vec::new();
    let index = Index::load(repo)?;

    if cached {
        let mut both: BTreeMap<Vec<u8>, (Option<State>, Option<State>)> = BTreeMap::new();
        let head = snapshot_of_head(repo)?;
        let mut moves = crate::rename::staged(repo, &head, &index, selected)?;
        for (path, state) in head {
            both.entry(path).or_default().0 = Some(state);
        }
        for (path, entry) in index.iter() {
            both.entry(path.to_vec()).or_default().1 = Some((entry.mode, entry.id));
        }
        for (path, _) in index.conflicts() {
            both.remove(path);
        }
        for (to, movement) in &moves {
            let old = both.remove(&movement.from).unwrap().0;
            both.get_mut(to).unwrap().0 = old;
        }
        for (path, (old, new)) in both {
            if (old == new && !moves.contains_key(&path)) || !selected(&path) {
                continue;
            }
            let old = old.map(|(mode, id)| load(repo, mode, id)).transpose()?;
            let new = new.map(|(mode, id)| load(repo, mode, id)).transpose()?;
            let rename = moves.remove(&path);
            push_pair(&mut pairs, path, old, new);
            pairs.last_mut().unwrap().rename = rename;
        }
    } else {
        for (path, entry) in index.iter() {
            if entry.mode == EntryMode::Submodule || !selected(path) {
                continue;
            }
            let abs = repo.work_tree().join(OsStr::from_bytes(path));
            let new = worktree::working_file(&abs)?.map(|(mode, data)| Side {
                mode,
                id: object::hash_object(ObjectKind::Blob, &data),
                data,
            });
            if let Some(side) = &new
                && (side.mode, side.id) == (entry.mode, entry.id)
            {
                continue;
            }
            let old = load(repo, entry.mode, entry.id)?;
            push_pair(&mut pairs, path.to_vec(), Some(old), new);
        }
    }
    if index.conflicts().next().is_some() {
        for (path, _) in index.conflicts() {
            if selected(path) {
                pairs.push(FilePair {
                    rename: None,
                    path: path.to_vec(),
                    old: None,
                    new: None,
                });
            }
        }
        pairs.sort_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(pairs)
}

/// Reads a blob from the object database.
fn load(repo: &Repository, mode: EntryMode, id: ObjectId) -> Result<Side> {
    let object = repo.read_object(&id)?;
    if object.kind != ObjectKind::Blob {
        return Err(Error::NotABlob(id));
    }
    Ok(Side {
        mode,
        id,
        data: object.content,
    })
}

/// Adds a pair; a regular file turning into a symlink (or back) is reported,
/// like Git does, as a deletion followed by a creation.
fn push_pair(pairs: &mut Vec<FilePair>, path: Vec<u8>, old: Option<Side>, new: Option<Side>) {
    let type_changed = matches!((&old, &new), (Some(o), Some(n))
        if (o.mode == EntryMode::Symlink) != (n.mode == EntryMode::Symlink));
    if type_changed {
        pairs.push(FilePair {
            rename: None,
            path: path.clone(),
            old,
            new: None,
        });
        pairs.push(FilePair {
            rename: None,
            path,
            old: None,
            new,
        });
    } else {
        pairs.push(FilePair {
            rename: None,
            path,
            old,
            new,
        });
    }
}

/// Writes one file's diff in `git diff` format.
pub fn write_pair<W: Write>(out: &mut W, pair: &FilePair, context: usize) -> io::Result<()> {
    if pair.old.is_none() && pair.new.is_none() {
        out.write_all(b"* Unmerged path ")?;
        out.write_all(&quote_path_with(&pair.path, false))?;
        return out.write_all(b"\n");
    }
    let name_a = label(b"a/", pair.rename.as_ref().map_or(&pair.path, |r| &r.from));
    let name_b = label(b"b/", &pair.path);
    out.write_all(b"diff --git ")?;
    out.write_all(&name_a)?;
    out.write_all(b" ")?;
    out.write_all(&name_b)?;
    out.write_all(b"\n")?;

    let short = |side: &Option<Side>| side.as_ref().map_or("0000000".to_owned(), |s| s.id.short());
    match (&pair.old, &pair.new) {
        (None, Some(new)) => {
            writeln!(out, "new file mode {}", new.mode.octal())?;
            writeln!(out, "index 0000000..{}", short(&pair.new))?;
        }
        (Some(old), None) => {
            writeln!(out, "deleted file mode {}", old.mode.octal())?;
            writeln!(out, "index {}..0000000", short(&pair.old))?;
        }
        (Some(old), Some(new)) => {
            if old.mode != new.mode {
                writeln!(out, "old mode {}", old.mode.octal())?;
                writeln!(out, "new mode {}", new.mode.octal())?;
            }
            if let Some(rename) = &pair.rename {
                writeln!(out, "similarity index {}%", rename.score)?;
                out.write_all(b"rename from ")?;
                out.write_all(&quote_path_with(&rename.from, false))?;
                out.write_all(b"\nrename to ")?;
                out.write_all(&quote_path_with(&pair.path, false))?;
                writeln!(out)?;
            }
            if old.id != new.id {
                write!(out, "index {}..{}", short(&pair.old), short(&pair.new))?;
                if old.mode == new.mode {
                    write!(out, " {}", new.mode.octal())?;
                }
                writeln!(out)?;
            }
        }
        (None, None) => return Ok(()),
    }

    let empty: &[u8] = &[];
    let old_data = pair.old.as_ref().map_or(empty, |s| s.data.as_slice());
    let new_data = pair.new.as_ref().map_or(empty, |s| s.data.as_slice());
    if old_data == new_data {
        return Ok(()); // mode change only, or an empty file appearing/vanishing
    }

    let label_a: &[u8] = if pair.old.is_some() {
        &name_a
    } else {
        b"/dev/null"
    };
    let label_b: &[u8] = if pair.new.is_some() {
        &name_b
    } else {
        b"/dev/null"
    };
    if diff::is_binary(old_data) || diff::is_binary(new_data) {
        out.write_all(b"Binary files ")?;
        out.write_all(label_a)?;
        out.write_all(b" and ")?;
        out.write_all(label_b)?;
        return out.write_all(b" differ\n");
    }

    let hunks = diff::unified(old_data, new_data, context);
    if hunks.is_empty() {
        return Ok(());
    }
    // A real name containing a space gets a trailing tab so patch(1) can find
    // where it ends; `/dev/null` never does.
    for (marker, name) in [(&b"--- "[..], label_a), (&b"+++ "[..], label_b)] {
        out.write_all(marker)?;
        out.write_all(name)?;
        if name.contains(&b' ') {
            out.write_all(b"\t")?;
        }
        out.write_all(b"\n")?;
    }
    out.write_all(&hunks)
}

/// `a/<path>` or `b/<path>`, quoted like Git does when the path needs it.
fn label(prefix: &[u8], path: &[u8]) -> Vec<u8> {
    let mut full = prefix.to_vec();
    full.extend_from_slice(path);
    quote_path_with(&full, false)
}
