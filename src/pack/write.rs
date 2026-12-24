//! Non-pruning repack of reachable objects.
use super::{Error, HEADER, INDEX, Object, ObjectId, ObjectKind, Pack, Result, crc, delta, digest};
use crate::{
    commit::Commit,
    repo::{LockedWrite, Repository},
    revision,
    tree::{self, EntryMode},
};
use flate2::{Compression, write::ZlibEncoder};
use std::{
    collections::{HashSet, VecDeque},
    io::Write,
};

fn reachable(repo: &Repository) -> Result<Vec<ObjectId>> {
    let mut todo: Vec<_> = repo
        .list_refs("refs")?
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    todo.extend(repo.head_commit()?);
    let mut visited = HashSet::new();
    let mut ids = Vec::new();
    while let Some(id) = todo.pop() {
        if !visited.insert(id) {
            continue;
        }
        let object = repo.read_object(&id)?;
        match object.kind {
            ObjectKind::Commit => {
                let commit = Commit::parse(&object.content)?;
                todo.extend(commit.parents);
                todo.push(commit.tree);
            }
            ObjectKind::Tree => todo.extend(
                tree::parse(&object.content)?
                    .into_iter()
                    .filter(|e| e.mode != EntryMode::Submodule)
                    .map(|e| e.id),
            ),
            ObjectKind::Tag => todo.push(revision::tag_target(id, &object.content)?),
            ObjectKind::Blob => {}
        }
        ids.push(id);
    }
    Ok(ids)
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

pub(crate) fn repack(repo: &Repository) -> Result<()> {
    let ids = reachable(repo)?;
    if ids.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(ids.len()).map_err(|_| Error::Pack("too many objects"))?;
    let mut data = HEADER.to_vec();
    data.extend_from_slice(&count.to_be_bytes());
    let mut window = VecDeque::new();
    let mut rows = Vec::new();
    for name in ids {
        let obj = repo.read_object(&name)?;
        let offset = data.len();
        let (bytes, depth) = best_entry(&obj, offset, &window)?;
        rows.push((name, crc(&bytes), offset));
        data.extend(bytes);
        if window.len() == 32 {
            window.pop_front();
        }
        window.push_back(Base { obj, offset, depth });
    }
    drop(window);
    let checksum = digest(&data);
    data.extend_from_slice(checksum.as_bytes());
    let idx = index(rows, checksum);
    let pack = Pack::parse(data, &idx)?;
    for &(name, _) in &pack.entries {
        pack.read(name)?;
    }

    // Reserve both names before publishing either. Readers discover the index last.
    let path = repo
        .git_dir()
        .join("objects/pack")
        .join(format!("pack-{checksum}.pack"));
    let index_path = path.with_extension("idx");
    let pack_lock = LockedWrite::prepare(&path, &pack.data)?;
    let idx_lock = LockedWrite::prepare(&index_path, &idx)?;
    pack_lock.commit()?;
    idx_lock.commit()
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
