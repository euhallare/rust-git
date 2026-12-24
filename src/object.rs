//! The Git object model: ids, kinds, and the loose-object byte format.
//!
//! A loose object on disk is `zlib( "<kind> <size>\0" + content )`, and its id
//! is `SHA-1("<kind> <size>\0" + content)`. The hash covers the *uncompressed*
//! bytes, so compression settings never affect an object's identity.

use std::fmt;
use std::io::{self, Write};
use std::str::FromStr;

use flate2::Compression;

use flate2::write::ZlibEncoder;
use sha1::{Digest, Sha1};

use crate::error::{Error, Result};

/// Length of a SHA-1 digest in bytes.
pub const ID_LEN: usize = 20;

/// A 20-byte SHA-1 object id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId([u8; ID_LEN]);

impl ObjectId {
    /// Wraps raw digest bytes.
    pub const fn from_bytes(bytes: [u8; ID_LEN]) -> Self {
        Self(bytes)
    }

    /// The raw 20 bytes (this is the form used inside tree objects).
    pub fn as_bytes(&self) -> &[u8; ID_LEN] {
        &self.0
    }

    /// The 40-character lowercase hex form.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// The first 7 hex characters, as shown in `commit` summaries and `Merge:` lines.
    pub fn short(&self) -> String {
        let mut hex = self.to_hex();
        hex.truncate(7);
        hex
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({})", self.to_hex())
    }
}

impl FromStr for ObjectId {
    type Err = Error;

    /// Parses a full 40-character hex id (abbreviations are not supported yet).
    fn from_str(s: &str) -> Result<Self> {
        let mut bytes = [0u8; ID_LEN];
        hex::decode_to_slice(s, &mut bytes).map_err(|_| Error::InvalidObjectId(s.to_owned()))?;
        Ok(Self(bytes))
    }
}

/// The four kinds of Git object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Blob,
    Tree,
    Commit,
    Tag,
}

impl ObjectKind {
    /// The name used in the object header.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blob => "blob",
            Self::Tree => "tree",
            Self::Commit => "commit",
            Self::Tag => "tag",
        }
    }

    pub(crate) fn parse(name: &[u8]) -> Option<Self> {
        match name {
            b"blob" => Some(Self::Blob),
            b"tree" => Some(Self::Tree),
            b"commit" => Some(Self::Commit),
            b"tag" => Some(Self::Tag),
            _ => None,
        }
    }
}

impl fmt::Display for ObjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A decoded object: its kind and raw content (header stripped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub kind: ObjectKind,
    pub content: Vec<u8>,
}

/// Builds the `"<kind> <size>\0"` header. `size` counts bytes, not characters.
fn header(kind: ObjectKind, size: usize) -> String {
    format!("{kind} {size}\0")
}

/// Computes the id an object would have, without writing anything.
pub fn hash_object(kind: ObjectKind, content: &[u8]) -> ObjectId {
    let mut hasher = Sha1::new();
    hasher.update(header(kind, content.len()).as_bytes());
    hasher.update(content);
    let digest = hasher.finalize();

    let mut bytes = [0u8; ID_LEN];
    // A SHA-1 digest is always exactly 20 bytes, so the lengths always match.
    bytes.copy_from_slice(&digest);
    ObjectId(bytes)
}

/// Produces the exact bytes stored on disk for a loose object.
pub fn to_loose(kind: ObjectKind, content: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(header(kind, content.len()).as_bytes())?;
    encoder.write_all(content)?;
    encoder.finish()
}

/// Decodes and *verifies* a loose object read from disk.
///
/// Checks the zlib stream, the header, the declared size, and that the content
/// really hashes to `id`. Any mismatch is reported as [`Error::CorruptObject`].
pub fn from_loose(id: ObjectId, compressed: &[u8]) -> Result<Object> {
    let mut input = compressed;
    let mut raw = crate::pack::inflate_stream(&mut input, None)
        .map_err(|_| corrupt(id, "invalid zlib stream"))?;
    if !input.is_empty() {
        return Err(corrupt(id, "trailing bytes after zlib stream"));
    }

    let nul = raw
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| corrupt(id, "missing NUL after header"))?;
    let (kind, size) = parse_header(&raw[..nul]).ok_or_else(|| corrupt(id, "malformed header"))?;

    if size != raw.len() - nul - 1 {
        return Err(corrupt(id, "header size does not match content length"));
    }

    if raw[..=nul] != *header(kind, size).as_bytes() {
        return Err(corrupt(id, "noncanonical object header"));
    }
    raw.drain(..=nul); // drop the header in place, keeping only the content
    if hash_object(kind, &raw) != id {
        return Err(corrupt(id, "content does not hash to its id"));
    }
    Ok(Object { kind, content: raw })
}

fn parse_header(header: &[u8]) -> Option<(ObjectKind, usize)> {
    let space = header.iter().position(|&b| b == b' ')?;
    let kind = ObjectKind::parse(&header[..space])?;
    let size = std::str::from_utf8(&header[space + 1..])
        .ok()?
        .parse()
        .ok()?;
    Some((kind, size))
}

fn corrupt(id: ObjectId, reason: &'static str) -> Error {
    Error::CorruptObject { id, reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_CONTENT_ID: &str = "d670460b4b4aece5915caf5c68d12f560a9fe3e4";
    const EMPTY_BLOB_ID: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

    fn deflate(raw: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn hashes_match_known_git_values() {
        assert_eq!(hash_object(ObjectKind::Blob, b"").to_hex(), EMPTY_BLOB_ID);
        assert_eq!(
            hash_object(ObjectKind::Blob, b"test content\n").to_hex(),
            TEST_CONTENT_ID
        );
    }

    #[test]
    fn object_id_hex_round_trip() {
        let id: ObjectId = TEST_CONTENT_ID.parse().unwrap();
        assert_eq!(id.to_string(), TEST_CONTENT_ID);
    }

    #[test]
    fn object_id_rejects_bad_input() {
        let too_long = "a".repeat(41);
        for bad in [
            "",
            "abc",
            "zz70460b4b4aece5915caf5c68d12f560a9fe3e4",
            too_long.as_str(),
        ] {
            assert!(bad.parse::<ObjectId>().is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn loose_round_trip_preserves_binary_content() {
        let content = b"some \0 binary \xff data".to_vec();
        let id = hash_object(ObjectKind::Blob, &content);
        let bytes = to_loose(ObjectKind::Blob, &content).unwrap();

        let object = from_loose(id, &bytes).unwrap();
        assert_eq!(object.kind, ObjectKind::Blob);
        assert_eq!(object.content, content);
    }

    #[test]
    fn rejects_size_mismatch() {
        let id = hash_object(ObjectKind::Blob, b"abc");
        let bytes = deflate(b"blob 5\0abc");
        assert!(matches!(
            from_loose(id, &bytes),
            Err(Error::CorruptObject { .. })
        ));
    }

    #[test]
    fn rejects_hash_mismatch() {
        let wrong_id = hash_object(ObjectKind::Blob, b"other");
        let bytes = deflate(b"blob 3\0abc");
        assert!(matches!(
            from_loose(wrong_id, &bytes),
            Err(Error::CorruptObject { .. })
        ));
    }

    #[test]
    fn rejects_unknown_kind_and_non_zlib_data() {
        let id = hash_object(ObjectKind::Blob, b"abc");
        assert!(from_loose(id, &deflate(b"blorb 3\0abc")).is_err());
        assert!(from_loose(id, b"definitely not zlib").is_err());
    }
}
