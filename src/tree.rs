//! Tree objects: directory snapshots and their binary encoding.
//!
//! A tree's body is a plain concatenation (no separators, no trailing newline)
//! of entries shaped like `<octal mode> <name>\0<20 raw id bytes>`.

use std::cmp::Ordering;

use crate::error::{Error, Result};
use crate::object::{ID_LEN, ObjectId, ObjectKind};

/// The file modes Git records in a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryMode {
    /// Regular file (`100644`).
    File,
    /// Executable file (`100755`).
    Executable,
    /// Symbolic link (`120000`); the blob holds the link target.
    Symlink,
    /// Subdirectory (`40000`).
    Tree,
    /// Submodule commit pointer (`160000`). Parsed, never produced by us.
    Submodule,
}

impl EntryMode {
    /// The mode as stored inside a tree object (no zero padding).
    pub fn octal(self) -> &'static str {
        match self {
            Self::File => "100644",
            Self::Executable => "100755",
            Self::Symlink => "120000",
            Self::Tree => "40000",
            Self::Submodule => "160000",
        }
    }

    /// The mode as printed by `ls-tree` (always six digits).
    pub fn ls_octal(self) -> &'static str {
        match self {
            Self::Tree => "040000",
            other => other.octal(),
        }
    }

    /// The kind of object an entry with this mode points at.
    pub fn kind(self) -> ObjectKind {
        match self {
            Self::Tree => ObjectKind::Tree,
            Self::Submodule => ObjectKind::Commit,
            Self::File | Self::Executable | Self::Symlink => ObjectKind::Blob,
        }
    }

    fn from_octal(bytes: &[u8]) -> Option<Self> {
        match bytes {
            b"100644" => Some(Self::File),
            b"100755" => Some(Self::Executable),
            b"120000" => Some(Self::Symlink),
            b"40000" => Some(Self::Tree),
            b"160000" => Some(Self::Submodule),
            _ => None,
        }
    }
}

/// One line of a tree: a mode, a file name (raw bytes) and the target object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: EntryMode,
    pub name: Vec<u8>,
    pub id: ObjectId,
}

/// The bytes Git sorts by: the name, plus a trailing `/` for directories.
fn sort_key(entry: &TreeEntry) -> impl Iterator<Item = &u8> {
    let slash = (entry.mode == EntryMode::Tree).then_some(&b'/');
    entry.name.iter().chain(slash)
}

fn git_order(a: &TreeEntry, b: &TreeEntry) -> Ordering {
    sort_key(a).cmp(sort_key(b))
}

/// Serializes entries into a tree body, sorting them the way Git does.
///
/// Input order doesn't matter. Sorting is part of the format: two trees with
/// the same entries in a different order would hash differently.
pub fn encode(entries: &[TreeEntry]) -> Vec<u8> {
    let mut sorted: Vec<&TreeEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| git_order(a, b));

    let mut out = Vec::new();
    for entry in sorted {
        out.extend_from_slice(entry.mode.octal().as_bytes());
        out.push(b' ');
        out.extend_from_slice(&entry.name);
        out.push(0);
        out.extend_from_slice(entry.id.as_bytes());
    }
    out
}

/// Parses a tree body into entries, in stored order.
pub fn parse(mut data: &[u8]) -> Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    while !data.is_empty() {
        let space = data
            .iter()
            .position(|&b| b == b' ')
            .ok_or(Error::InvalidTree("missing space after mode"))?;
        let mode =
            EntryMode::from_octal(&data[..space]).ok_or(Error::InvalidTree("unknown file mode"))?;

        let rest = &data[space + 1..];
        let nul = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or(Error::InvalidTree("missing NUL after name"))?;
        let name = rest[..nul].to_vec();

        let rest = &rest[nul + 1..];
        if rest.len() < ID_LEN {
            return Err(Error::InvalidTree("truncated object id"));
        }
        let (raw_id, tail) = rest.split_at(ID_LEN);
        let mut bytes = [0u8; ID_LEN];
        bytes.copy_from_slice(raw_id);

        entries.push(TreeEntry {
            mode,
            name,
            id: ObjectId::from_bytes(bytes),
        });
        data = tail;
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::hash_object;

    fn entry(mode: EntryMode, name: &str) -> TreeEntry {
        TreeEntry {
            mode,
            name: name.as_bytes().to_vec(),
            id: ObjectId::from_bytes([0; ID_LEN]),
        }
    }

    #[test]
    fn directories_sort_as_if_they_end_with_slash() {
        let entries = [
            entry(EntryMode::Tree, "a"),
            entry(EntryMode::File, "a.txt"),
            entry(EntryMode::File, "a-b"),
            entry(EntryMode::File, "b"),
        ];
        let parsed = parse(&encode(&entries)).unwrap();
        let names: Vec<String> = parsed
            .iter()
            .map(|e| String::from_utf8_lossy(&e.name).into_owned())
            .collect();
        // '-' (0x2d) < '.' (0x2e) < '/' (0x2f): the directory "a" sorts as "a/".
        assert_eq!(names, ["a-b", "a.txt", "a", "b"]);
    }

    #[test]
    fn parse_round_trips() {
        let entries = vec![
            entry(EntryMode::File, "f"),
            entry(EntryMode::Executable, "x"),
            entry(EntryMode::Symlink, "l"),
            entry(EntryMode::Tree, "d"),
            entry(EntryMode::Submodule, "m"),
        ];
        let bytes = encode(&entries);
        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.len(), 5);
        assert!(parsed.contains(&entry(EntryMode::Tree, "d")));
        assert_eq!(encode(&parsed), bytes);
    }

    #[test]
    fn empty_tree_has_the_well_known_id() {
        let id = hash_object(ObjectKind::Tree, &encode(&[]));
        assert_eq!(id.to_hex(), "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
    }

    #[test]
    fn parse_rejects_malformed_input() {
        let mut bad_mode = b"123 x\0".to_vec();
        bad_mode.extend_from_slice(&[0; ID_LEN]);

        for bad in [
            b"100644".to_vec(),             // no space-terminated name
            b"100644 name".to_vec(),        // no NUL
            b"100644 name\0short".to_vec(), // id truncated
            bad_mode,                       // unknown mode
        ] {
            assert!(
                matches!(parse(&bad), Err(Error::InvalidTree(_))),
                "accepted {bad:?}"
            );
        }
    }
}
