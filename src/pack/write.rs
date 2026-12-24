//! Non-pruning repack of reachable objects.
use super::{Error, HEADER, INDEX, Object, ObjectId, ObjectKind, Pack, Result, crc, delta, digest};
use crate::repo::{LockedWrite, Repository};
use flate2::{Compression, write::ZlibEncoder};
use std::{collections::VecDeque, io::Write};

fn reachable(repo: &Repository) -> Result<Vec<ObjectId>> {
    let mut todo: Vec<_> = repo
        .list_refs("refs")?
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    todo.extend(repo.head_commit()?);
    crate::graph::reachable(repo, todo)
}

fn entry(kind: u8, back: usize, data: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    delta::header(&mut bytes, kind, data.len());
    if back != 0 {
        delta::put_distance(&mut bytes, back);
    }
    let mut z = ZlibEncoder::new(bytes, Compression::default());
    z.write_all(data)
        .and_then(|_| z.finish())
        .map_err(|_| Error::Pack("compression failed"))
}

struct Base {
    obj: Object,
    offset: usize,
    depth: u8,
}

fn best_entry(obj: &Object, offset: usize, window: &VecDeque<Base>) -> Result<(Vec<u8>, u8)> {
    let kind = match obj.kind {
        ObjectKind::Commit => 1,
        ObjectKind::Tree => 2,
        ObjectKind::Blob => 3,
        ObjectKind::Tag => 4,
    };
    let mut best = entry(kind, 0, &obj.content)?;
    let mut depth = 0;
    for base in window.iter().rev() {
        if base.depth >= 16 || base.obj.kind != obj.kind {
            continue;
        }
        if let Some(code) = delta::encode(&base.obj.content, &obj.content) {
            let candidate = entry(6, offset - base.offset, &code)?;
            if candidate.len() < best.len() {
                best = candidate;
                depth = base.depth + 1;
            }
        }
    }
    Ok((best, depth))
}

fn index(mut rows: Vec<(ObjectId, u32, usize)>, checksum: ObjectId) -> Vec<u8> {
    rows.sort_unstable();
    let mut idx = INDEX.to_vec();
    for bucket in 0..=255 {
        let count = rows.partition_point(|row| row.0.as_bytes()[0] <= bucket);
        idx.extend_from_slice(&(count as u32).to_be_bytes());
    }
    for (name, _, _) in &rows {
        idx.extend_from_slice(name.as_bytes());
    }
    for (_, crc, _) in &rows {
        idx.extend_from_slice(&crc.to_be_bytes());
    }
    let mut large = Vec::new();
    for (_, _, offset) in rows {
        let pos = if offset < 0x80000000 {
            offset as u32
        } else {
            let pos = 0x80000000 | (large.len() / 8) as u32;
            large.extend_from_slice(&(offset as u64).to_be_bytes());
            pos
        };
        idx.extend_from_slice(&pos.to_be_bytes());
    }
    idx.extend(large);
    idx.extend_from_slice(checksum.as_bytes());
    idx.extend_from_slice(digest(&idx).as_bytes());
    idx
}

// Only on-disk packs need an index. Wire packs can omit offset deltas
// when the receiver does not advertise ofs-delta.
pub(crate) fn wire_pack(repo: &Repository, ids: &[ObjectId], deltas: bool) -> Result<Vec<u8>> {
    Ok(encode(repo, ids, deltas, None)?.0)
}

fn encode(
    repo: &Repository,
    ids: &[ObjectId],
    deltas: bool,
    mut rows: Option<&mut Vec<(ObjectId, u32, usize)>>,
) -> Result<(Vec<u8>, ObjectId)> {
    let count = u32::try_from(ids.len()).map_err(|_| Error::Pack("too many objects"))?;
    let mut data = HEADER.to_vec();
    data.extend_from_slice(&count.to_be_bytes());
    let mut window = VecDeque::new();

    for &name in ids {
        let obj = repo.read_object(&name)?;
        let offset = data.len();
        let (bytes, depth) = best_entry(&obj, offset, &window)?;
        if let Some(rows) = &mut rows {
            rows.push((name, crc(&bytes), offset));
        }
        data.extend(bytes);
        if window.len() == 32 {
            window.pop_front();
        }
        if deltas {
            window.push_back(Base { obj, offset, depth });
        }
    }
    drop(window);
    let checksum = digest(&data);
    data.extend_from_slice(checksum.as_bytes());
    Ok((data, checksum))
}

pub(crate) fn repack(repo: &Repository) -> Result<()> {
    let ids = reachable(repo)?;
    if ids.is_empty() {
        return Ok(());
    }
    Replacement::build(repo, &ids)?.publish()
}

pub(crate) struct Replacement {
    pub path: std::path::PathBuf,
    pack: Pack,
    index: Vec<u8>,
}

impl Replacement {
    pub fn build(repo: &Repository, ids: &[ObjectId]) -> Result<Self> {
        let mut rows = Vec::new();
        let (data, checksum) = encode(repo, ids, true, Some(&mut rows))?;
        let index = index(rows, checksum);
        let pack = Pack::parse(data, &index)?;
        for name in pack.ids() {
            pack.read(name)?;
        }
        let path = repo
            .git_dir()
            .join("objects/pack")
            .join(format!("pack-{checksum}.pack"));
        Ok(Self { path, pack, index })
    }

    pub fn publish(self) -> Result<()> {
        // Readers discover the index last. Roll back only a newly created pack.
        let existed = self.path.try_exists().map_err(Error::at(&self.path))?;
        let pack_lock = LockedWrite::prepare(&self.path, &self.pack.data)?;
        let idx_lock = LockedWrite::prepare(&self.path.with_extension("idx"), &self.index)?;
        pack_lock.commit()?;
        if let Err(e) = idx_lock.commit() {
            if !existed {
                let _ = std::fs::remove_file(&self.path);
            }
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::hash_object;

    fn single(blob: &[u8], bytes: &[u8], offset: usize) -> (Vec<u8>, Vec<u8>, ObjectId) {
        let name = hash_object(ObjectKind::Blob, blob);
        let mut data = HEADER.to_vec();
        data.extend_from_slice(&1u32.to_be_bytes());
        data.extend_from_slice(bytes);
        let sum = digest(&data);
        data.extend_from_slice(sum.as_bytes());
        (data, index(vec![(name, crc(bytes), offset)], sum), name)
    }

    #[test]
    fn reconstructs_mixed_delta_chain() {
        let mut data = HEADER.to_vec();
        data.extend_from_slice(&3u32.to_be_bytes());
        let mut rows = Vec::new();
        let versions = [b"prefix---0", b"prefix---1", b"prefix---2"];
        for (i, body) in versions.iter().enumerate() {
            let bytes = match i {
                0 => entry(3, 0, *body).unwrap(),
                1 => entry(
                    6,
                    data.len() - 12,
                    &delta::encode(versions[0], *body).unwrap(),
                )
                .unwrap(),
                _ => {
                    let code = delta::encode(versions[1], *body).unwrap();
                    let mut bytes = entry(7, 0, &code).unwrap();
                    let base = hash_object(ObjectKind::Blob, versions[1]);
                    bytes.splice(1..1, base.as_bytes().iter().copied());
                    bytes
                }
            };
            rows.push((
                hash_object(ObjectKind::Blob, *body),
                crc(&bytes),
                data.len(),
            ));
            data.extend(bytes);
        }
        let target = rows[2].0;
        let sum = digest(&data);
        data.extend_from_slice(sum.as_bytes());
        let pack = Pack::parse(data, &index(rows, sum)).unwrap();
        assert_eq!(pack.read(target).unwrap().unwrap().content, versions[2]);
    }

    #[test]
    fn wire_pack_resolves_forward_references_but_rejects_thin_packs() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = Repository::init(tmp.path()).unwrap();
        let base = b"prefix---0";
        let target = b"prefix---1";
        let id = repo.write_object(ObjectKind::Blob, base).unwrap();
        let mut bytes = entry(7, 0, &delta::encode(base, target).unwrap()).unwrap();
        bytes.splice(1..1, id.as_bytes().iter().copied());
        let (thin, _, _) = single(target, &bytes, 12);
        assert!(crate::pack::unpack(&repo, &thin).is_err());

        let mut data = HEADER.to_vec();
        data.extend_from_slice(&2u32.to_be_bytes());
        data.extend(bytes);
        data.extend(entry(3, 0, base).unwrap());
        data.extend_from_slice(digest(&data).as_bytes());
        crate::pack::unpack(&repo, &data).unwrap();
        let result = hash_object(ObjectKind::Blob, target);
        assert_eq!(repo.read_object(&result).unwrap().content, target);
    }

    #[test]
    fn wide_offsets_and_invalid_boundaries() {
        let bytes = entry(3, 0, b"x").unwrap();
        for offset in [11, 13, 0x80000000] {
            let (data, idx, _) = single(b"x", &bytes, offset);
            assert!(Pack::parse(data, &idx).is_err());
        }
        // Force a valid small offset through the 64-bit indirection table.
        let (data, mut idx, name) = single(b"x", &bytes, 0x80000000);
        let end = idx.len() - 20;
        idx[end - 28..end - 20].copy_from_slice(&12u64.to_be_bytes());
        let sum = digest(&idx[..end]);
        idx[end..].copy_from_slice(sum.as_bytes());
        let pack = Pack::parse(data, &idx).unwrap();
        assert_eq!(pack.read(name).unwrap().unwrap().content, b"x");
    }

    #[test]
    fn checksummed_but_unreadable_entries() {
        let mut truncated = entry(3, 0, b"x").unwrap();
        truncated.pop();
        let mut cyclic = entry(7, 0, b"").unwrap();
        cyclic.splice(
            1..1,
            hash_object(ObjectKind::Blob, b"x")
                .as_bytes()
                .iter()
                .copied(),
        );
        for bytes in [
            truncated,
            cyclic,
            entry(3, 0, b"wrong").unwrap(),
            entry(6, 1, b"").unwrap(),
        ] {
            let (data, idx, name) = single(b"x", &bytes, 12);
            assert!(Pack::parse(data, &idx).unwrap().read(name).is_err());
        }
    }
}
