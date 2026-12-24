//! The index (staging area): `.git/index`, format version 2.
//!
//! ```text
//! "DIRC" | version (u32 = 2) | entry count (u32)
//! entry*   (sorted by path bytes, then stage)
//! extensions*                 (optional; skipped on read, dropped on write)
//! SHA-1 of everything above   (20 bytes)
//! ```
//!
//! Each entry is 62 fixed bytes (ten big-endian `u32` stat fields, the 20-byte
//! object id and a 16-bit flags field), then the path, then 1-8 NUL bytes so the
//! entry length is a multiple of 8. All integers are big-endian.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;

use sha1::{Digest, Sha1};

use crate::error::{Error, Result};
use crate::object::{ID_LEN, ObjectId, ObjectKind};
use crate::repo::{Repository, write_locked};
use crate::tree::{self, EntryMode, TreeEntry};

const SIGNATURE: &[u8; 4] = b"DIRC";
const VERSION: u32 = 2;
const HEADER_LEN: usize = 12;
const FIXED_ENTRY_LEN: usize = 62;
const CHECKSUM_LEN: usize = 20;
/// The low 12 flag bits hold the path length, capped at this value.
const MAX_NAME_LEN_IN_FLAGS: usize = 0xFFF;

/// The file metadata Git caches so it can skip re-reading unchanged files.
///
/// Values are truncated to 32 bits, exactly like Git does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stat {
    pub ctime_secs: u32,
    pub ctime_nanos: u32,
    pub mtime_secs: u32,
    pub mtime_nanos: u32,
    pub dev: u32,
    pub ino: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u32,
}

impl Stat {
    /// Captures the cached fields from a file's metadata.
    ///
    /// The `as u32` casts truncate on purpose: the index format stores 32-bit
    /// fields, and Git truncates the same way (a stale cache entry only costs a
    /// re-hash, never correctness).
    pub fn from_metadata(meta: &fs::Metadata) -> Self {
        Self {
            ctime_secs: meta.ctime() as u32,
            ctime_nanos: meta.ctime_nsec() as u32,
            mtime_secs: meta.mtime() as u32,
            mtime_nanos: meta.mtime_nsec() as u32,
            dev: meta.dev() as u32,
            ino: meta.ino() as u32,
            uid: meta.uid(),
            gid: meta.gid(),
            size: meta.size() as u32,
        }
    }
}

/// One staged file: cached stat data, its mode and the blob it points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub stat: Stat,
    pub mode: EntryMode,
    pub id: ObjectId,
}

/// Nonzero stages, in Git order: base, ours, theirs. A deleted side is absent.
pub(crate) type Stages = [Option<IndexEntry>; 3];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Resolved(IndexEntry),
    Unmerged(Box<Stages>),
}

/// The staging area: a flat, path-sorted map of every tracked file.
///
/// Keys are full paths such as `src/util/mod.rs`. A `BTreeMap` over raw bytes
/// gives exactly the order Git requires (plain byte order, *not* tree order).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Index {
    entries: BTreeMap<Vec<u8>, Entry>,
}

impl Index {
    /// Loads `.git/index`; a missing file is an empty index.
    pub fn load(repo: &Repository) -> Result<Self> {
        let path = repo.git_dir().join("index");
        let mut file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(Error::at(&path)(e)),
        };
        let meta = file.metadata().map_err(Error::at(&path))?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(Error::at(&path))?;
        let mut index = Self::parse(&data)?;
        // Rewriting the index advances its timestamp. An untouched file
        // edited in the same clock tick as the old index can still have
        // identical size and stat data. Force Git to recheck such entries.
        let written = (meta.mtime() as u32, meta.mtime_nsec() as u32);
        for entry in index.entries.values_mut() {
            if let Entry::Resolved(entry) = entry
                && (entry.stat.mtime_secs, entry.stat.mtime_nanos) >= written
            {
                entry.stat = Stat::default();
            }
        }
        Ok(index)
    }

    /// Writes `.git/index` atomically (lock file + rename).
    pub fn save(&self, repo: &Repository) -> Result<()> {
        write_locked(&repo.git_dir().join("index"), &self.encode()?)
    }

    /// Number of staged files.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is staged.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All tracked paths, including unmerged ones, once per path.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &[u8]> {
        self.entries.keys().map(Vec::as_slice)
    }

    /// Stage zero entries in path order.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &IndexEntry)> {
        self.entries.iter().filter_map(|(path, entry)| match entry {
            Entry::Resolved(e) => Some((path.as_slice(), e)),
            Entry::Unmerged(_) => None,
        })
    }

    pub(crate) fn conflicts(&self) -> impl Iterator<Item = (&[u8], &Stages)> {
        self.entries.iter().filter_map(|(path, entry)| match entry {
            Entry::Resolved(_) => None,
            Entry::Unmerged(stages) => Some((path.as_slice(), stages.as_ref())),
        })
    }

    pub(crate) fn ensure_resolved(&self) -> Result<()> {
        if self.conflicts().next().is_some() {
            return Err(Error::Unmerged);
        }
        Ok(())
    }

    pub(crate) fn set_conflict(&mut self, path: Vec<u8>, stages: Stages) {
        self.entries.insert(path, Entry::Unmerged(Box::new(stages)));
    }

    /// Worktree conflict markers never supply stat data for the original blobs.
    pub(crate) fn refresh_stat(&mut self, path: &[u8], stat: Stat) {
        if let Some(Entry::Resolved(entry)) = self.entries.get_mut(path) {
            entry.stat = stat;
        }
    }

    pub(crate) fn tracks(&self, path: &[u8]) -> bool {
        self.entries.contains_key(path)
    }

    /// Whether any entry lives below the directory `dir`.
    pub fn contains_dir(&self, dir: &[u8]) -> bool {
        let mut prefix = dir.to_vec();
        prefix.push(b'/');
        self.entries
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&prefix))
    }

    /// The stage zero entry for an exact path.
    pub fn get(&self, path: &[u8]) -> Option<&IndexEntry> {
        match self.entries.get(path)? {
            Entry::Resolved(e) => Some(e),
            Entry::Unmerged(_) => None,
        }
    }

    /// Stages `entry` at `path`, resolving file/directory conflicts like Git:
    /// a file replaces any entries below it, and a new path below an existing
    /// file replaces that file.
    pub fn insert(&mut self, path: Vec<u8>, entry: IndexEntry) {
        if self.contains_dir(&path) {
            self.remove_dir(&path);
        }
        let slashes: Vec<usize> = path
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| (b == b'/').then_some(i))
            .collect();
        for i in slashes {
            self.entries.remove(&path[..i]);
        }
        self.entries.insert(path, Entry::Resolved(entry));
    }

    /// Replace selected stages with the source tree's stage zero entries.
    /// Remove first so both directions of a file/directory swap work.
    pub(crate) fn replace_selected(
        &mut self,
        tree: &crate::checkout::Snapshot,
        paths: &BTreeSet<Vec<u8>>,
    ) {
        for path in paths {
            self.remove(path);
        }
        for path in paths {
            if let Some(&(mode, id)) = tree.get(path) {
                self.insert(
                    path.clone(),
                    IndexEntry {
                        mode,
                        id,
                        stat: Stat::default(),
                    },
                );
            }
        }
    }

    /// Removes one exact path. Returns whether it was present.
    pub fn remove(&mut self, path: &[u8]) -> bool {
        self.entries.remove(path).is_some()
    }

    /// Removes every entry below `dir` (an empty `dir` clears the index).
    /// Returns how many entries were removed.
    pub fn remove_dir(&mut self, dir: &[u8]) -> usize {
        let before = self.entries.len();
        if dir.is_empty() {
            self.entries.clear();
        } else {
            let mut prefix = dir.to_vec();
            prefix.push(b'/');
            self.entries.retain(|key, _| !key.starts_with(&prefix));
        }
        before - self.entries.len()
    }

    /// Writes the index as nested tree objects and returns the root tree id.
    pub fn write_tree(&self, repo: &Repository) -> Result<ObjectId> {
        self.ensure_resolved()?;
        let mut root = Node::default();
        for (path, entry) in self.iter() {
            let (dirs, file) = match path.iter().rposition(|&b| b == b'/') {
                Some(i) => (&path[..i], &path[i + 1..]),
                None => (&path[..0], path),
            };
            let mut node = &mut root;
            if !dirs.is_empty() {
                for part in dirs.split(|&b| b == b'/') {
                    node = node.dirs.entry(part.to_vec()).or_default();
                }
            }
            node.files.push(TreeEntry {
                mode: entry.mode,
                name: file.to_vec(),
                id: entry.id,
            });
        }
        write_node(repo, &root)
    }

    /// Decodes and verifies an index file.
    pub fn parse(data: &[u8]) -> Result<Self> {
        Self::parse_with_extensions(data, |_, _| Ok(()))
    }

    pub(crate) fn parse_with_extensions(
        data: &[u8],
        visit: impl FnMut(&[u8], &[u8]) -> Result<()>,
    ) -> Result<Self> {
        if data.len() < HEADER_LEN + CHECKSUM_LEN {
            return Err(Error::InvalidIndex("file too short"));
        }
        let (body, checksum) = data.split_at(data.len() - CHECKSUM_LEN);
        let digest = Sha1::digest(body);
        if digest[..] != *checksum {
            return Err(Error::InvalidIndex("checksum mismatch"));
        }
        if &body[..4] != SIGNATURE {
            return Err(Error::InvalidIndex("bad signature"));
        }
        if be32(body, 4) != VERSION {
            return Err(Error::Unsupported("index versions other than 2"));
        }

        let count = be32(body, 8) as usize;
        let mut pos = HEADER_LEN;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            let fixed = body
                .get(pos..pos + FIXED_ENTRY_LEN)
                .ok_or(Error::InvalidIndex("truncated entry"))?;
            let flags = u16::from_be_bytes([fixed[60], fixed[61]]);
            let stage = usize::from((flags >> 12) & 3);
            if flags & 0x4000 != 0 {
                return Err(Error::InvalidIndex("extended flags in a version 2 index"));
            }
            let mode =
                mode_from_u32(be32(fixed, 24)).ok_or(Error::InvalidIndex("unknown file mode"))?;

            let mut id = [0u8; ID_LEN];
            id.copy_from_slice(&fixed[40..60]);

            // The path runs up to the first NUL; padding follows it.
            let name_area = &body[pos + FIXED_ENTRY_LEN..];
            let name_len = name_area
                .iter()
                .position(|&b| b == 0)
                .ok_or(Error::InvalidIndex("unterminated path"))?;
            let entry_len = padded_len(name_len);
            if pos + entry_len > body.len() {
                return Err(Error::InvalidIndex("truncated entry"));
            }

            let stat = Stat {
                ctime_secs: be32(fixed, 0),
                ctime_nanos: be32(fixed, 4),
                mtime_secs: be32(fixed, 8),
                mtime_nanos: be32(fixed, 12),
                dev: be32(fixed, 16),
                ino: be32(fixed, 20),
                uid: be32(fixed, 28),
                gid: be32(fixed, 32),
                size: be32(fixed, 36),
            };
            let path = name_area[..name_len].to_vec();
            let entry = IndexEntry {
                stat,
                mode,
                id: ObjectId::from_bytes(id),
            };
            if stage == 0 {
                if entries.insert(path, Entry::Resolved(entry)).is_some() {
                    return Err(Error::InvalidIndex("duplicate or mixed stage zero entry"));
                }
            } else {
                let Entry::Unmerged(stages) = entries
                    .entry(path)
                    .or_insert_with(|| Entry::Unmerged(Box::default()))
                else {
                    return Err(Error::InvalidIndex("mixed resolved and unmerged entries"));
                };
                if stages[stage - 1].replace(entry).is_some() {
                    return Err(Error::InvalidIndex("duplicate conflict stage"));
                }
            }
            pos += entry_len;
        }
        visit_extensions(&body[pos..], visit)?;
        Ok(Self { entries })
    }

    /// Serializes the index (without extensions) including its checksum.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend_from_slice(SIGNATURE);
        out.extend_from_slice(&VERSION.to_be_bytes());
        let mut count = 0u32;
        out.extend_from_slice(&count.to_be_bytes());

        for (path, entry) in &self.entries {
            match entry {
                Entry::Resolved(e) => {
                    encode_entry(&mut out, path, 0, e)?;
                    count += 1;
                }
                Entry::Unmerged(stages) => {
                    for (i, stage) in stages.iter().enumerate() {
                        if let Some(e) = stage {
                            encode_entry(&mut out, path, i as u16 + 1, e)?;
                            count += 1;
                        }
                    }
                }
            }
        }
        out[8..12].copy_from_slice(&count.to_be_bytes());
        let digest = Sha1::digest(&out);
        out.extend_from_slice(&digest);
        Ok(out)
    }
}

fn encode_entry(out: &mut Vec<u8>, path: &[u8], stage: u16, entry: &IndexEntry) -> Result<()> {
    let mode = mode_to_u32(entry.mode)
        .ok_or(Error::InvalidIndex("a directory cannot be an index entry"))?;
    let s = &entry.stat;
    for field in [
        s.ctime_secs,
        s.ctime_nanos,
        s.mtime_secs,
        s.mtime_nanos,
        s.dev,
        s.ino,
        mode,
        s.uid,
        s.gid,
        s.size,
    ] {
        out.extend_from_slice(&field.to_be_bytes());
    }
    out.extend_from_slice(entry.id.as_bytes());
    let flags = (stage << 12) | path.len().min(MAX_NAME_LEN_IN_FLAGS) as u16;
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(path);
    let padding = padded_len(path.len()) - FIXED_ENTRY_LEN - path.len();
    out.resize(out.len() + padding, 0);
    Ok(())
}

/// A directory being assembled before it is written as a tree object.
#[derive(Default)]
struct Node {
    files: Vec<TreeEntry>,
    dirs: BTreeMap<Vec<u8>, Node>,
}

/// Writes children first (a tree needs its children's ids), then the node.
fn write_node(repo: &Repository, node: &Node) -> Result<ObjectId> {
    let mut entries = node.files.clone();
    for (name, child) in &node.dirs {
        entries.push(TreeEntry {
            mode: EntryMode::Tree,
            name: name.clone(),
            id: write_node(repo, child)?,
        });
    }
    repo.write_object(ObjectKind::Tree, &tree::encode(&entries))
}

/// Total on-disk size of an entry whose path is `name_len` bytes: always a
/// multiple of 8 and always at least one NUL after the path.
fn padded_len(name_len: usize) -> usize {
    (FIXED_ENTRY_LEN + name_len + 8) & !7
}

fn be32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn mode_from_u32(raw: u32) -> Option<EntryMode> {
    match raw {
        0o100644 => Some(EntryMode::File),
        0o100755 => Some(EntryMode::Executable),
        0o120000 => Some(EntryMode::Symlink),
        0o160000 => Some(EntryMode::Submodule),
        _ => None,
    }
}

fn mode_to_u32(mode: EntryMode) -> Option<u32> {
    match mode {
        EntryMode::File => Some(0o100644),
        EntryMode::Executable => Some(0o100755),
        EntryMode::Symlink => Some(0o120000),
        EntryMode::Submodule => Some(0o160000),
        EntryMode::Tree => None,
    }
}

/// Visits extensions: `<4-byte signature><u32 size><data>`. Signatures starting
/// with an uppercase letter are optional; anything else must be understood.
fn visit_extensions(
    mut rest: &[u8],
    mut visit: impl FnMut(&[u8], &[u8]) -> Result<()>,
) -> Result<()> {
    while !rest.is_empty() {
        if rest.len() < 8 {
            return Err(Error::InvalidIndex("truncated extension header"));
        }
        if !rest[0].is_ascii_uppercase() {
            return Err(Error::Unsupported("required index extensions"));
        }
        let size = be32(rest, 4) as usize;
        let (data, next) = rest[8..]
            .split_at_checked(size)
            .ok_or(Error::InvalidIndex("truncated extension"))?;
        visit(&rest[..4], data)?;
        rest = next;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::hash_object;

    fn entry(mode: EntryMode, content: &[u8]) -> IndexEntry {
        IndexEntry {
            stat: Stat {
                size: content.len() as u32,
                mtime_secs: 1_700_000_000,
                ..Stat::default()
            },
            mode,
            id: hash_object(ObjectKind::Blob, content),
        }
    }

    fn sample() -> Index {
        let mut index = Index::default();
        index.insert(b"b".to_vec(), entry(EntryMode::File, b"b"));
        index.insert(b"a/x".to_vec(), entry(EntryMode::Executable, b"x"));
        index.insert(b"a.txt".to_vec(), entry(EntryMode::File, b"dot"));
        index.insert(b"l".to_vec(), entry(EntryMode::Symlink, b"b"));
        index
    }

    fn paths(index: &Index) -> Vec<String> {
        index
            .entries
            .keys()
            .map(|k| String::from_utf8_lossy(k).into_owned())
            .collect()
    }

    fn with_extension(encoded: &[u8], signature: &[u8; 4]) -> Vec<u8> {
        let mut body = encoded[..encoded.len() - CHECKSUM_LEN].to_vec();
        body.extend_from_slice(signature);
        body.extend_from_slice(&3u32.to_be_bytes());
        body.extend_from_slice(b"abc");
        let digest = Sha1::digest(&body);
        body.extend_from_slice(&digest);
        body
    }

    #[test]
    fn encode_parse_round_trip() {
        let index = sample();
        let parsed = Index::parse(&index.encode().unwrap()).unwrap();
        assert_eq!(parsed, index);
        // Plain byte order: '.' (0x2e) sorts before '/' (0x2f).
        assert_eq!(paths(&parsed), ["a.txt", "a/x", "b", "l"]);
    }

    #[test]
    fn entries_are_padded_to_eight_bytes() {
        let mut index = Index::default();
        index.insert(b"a".to_vec(), entry(EntryMode::File, b"1"));
        index.insert(b"bb".to_vec(), entry(EntryMode::File, b"2"));
        let bytes = index.encode().unwrap();

        assert_eq!(&bytes[..4], b"DIRC");
        assert_eq!(&bytes[4..8], &[0, 0, 0, 2]);
        // 62 + 1 path byte + 1 NUL = 64; 62 + 2 + 8 NULs = 72.
        assert_eq!(bytes.len(), 12 + 64 + 72 + 20);
        assert_eq!(&bytes[138..140], b"bb");
    }

    #[test]
    fn rejects_corrupt_files() {
        let mut bytes = sample().encode().unwrap();
        bytes[20] ^= 0xff;
        assert!(matches!(Index::parse(&bytes), Err(Error::InvalidIndex(_))));
        assert!(Index::parse(b"DIRC").is_err());
    }

    #[test]
    fn files_and_directories_replace_each_other() {
        let mut index = Index::default();
        index.insert(b"a/x".to_vec(), entry(EntryMode::File, b"x"));
        index.insert(b"a/y".to_vec(), entry(EntryMode::File, b"y"));
        index.insert(b"a".to_vec(), entry(EntryMode::File, b"a"));
        assert_eq!(paths(&index), ["a"]);

        index.insert(b"a/z".to_vec(), entry(EntryMode::File, b"z"));
        assert_eq!(paths(&index), ["a/z"]);
        assert_eq!(index.remove_dir(b"a"), 1);
        assert!(index.is_empty());
    }

    #[test]
    fn optional_extensions_are_skipped_and_required_ones_rejected() {
        let encoded = sample().encode().unwrap();
        let with_tree = with_extension(&encoded, b"TREE");
        assert_eq!(Index::parse(&with_tree).unwrap(), sample());
        assert!(matches!(
            Index::parse(&with_extension(&encoded, b"link")),
            Err(Error::Unsupported(_))
        ));
    }
}
