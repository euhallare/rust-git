//! SHA-1 pack and index v2. Index order is by ID, pack order by byte offset.
use crate::{
    Error, Result,
    object::{Object, ObjectId, ObjectKind, hash_object},
};
use flate2::{Crc, Decompress, FlushDecompress, Status};
use sha1::{Digest, Sha1};
use std::{collections::BTreeMap, fs, io, path::Path};

mod delta;
mod receive;
pub(crate) use receive::{LIMIT, unpack};
pub(crate) mod write;

const INDEX: &[u8] = b"\xfftOc\0\0\0\x02";
const HEADER: &[u8] = b"PACK\0\0\0\x02";
const SHORT: Error = Error::Pack("truncated data");

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (bytes, rest) = input.split_at_checked(n).ok_or(SHORT)?;
    *input = rest;
    Ok(bytes)
}
fn byte(input: &mut &[u8]) -> Result<u8> {
    Ok(take(input, 1)?[0])
}
fn number(input: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(take(input, 4)?.try_into().unwrap()))
}
fn id(input: &mut &[u8]) -> Result<ObjectId> {
    Ok(ObjectId::from_bytes(take(input, 20)?.try_into().unwrap()))
}
fn digest(bytes: &[u8]) -> ObjectId {
    ObjectId::from_bytes(Sha1::digest(bytes).into())
}
fn crc(bytes: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(bytes);
    c.sum()
}
fn verified(bytes: &[u8]) -> Result<&[u8]> {
    let (data, mut trailer) = bytes.split_at(bytes.len().checked_sub(20).ok_or(SHORT)?);
    if digest(data) != id(&mut trailer)? {
        return Err(Error::Pack("checksum mismatch"));
    }
    Ok(data)
}

#[derive(Debug)]
pub(crate) struct Pack {
    data: Vec<u8>,
    fan: [usize; 256],
    entries: Vec<(ObjectId, usize)>,
    // Maps the start of each entry to its ID and exclusive end.
    offsets: BTreeMap<usize, (ObjectId, usize)>,
}

pub(crate) fn discover(dir: &Path) -> Result<Vec<Pack>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(Error::at(dir)(e)),
    };
    let mut packs = vec![];
    for file in files {
        let path = file.map_err(Error::at(dir))?.path();
        if path.extension().is_some_and(|e| e == "idx") {
            let pack = path.with_extension("pack");
            packs.push(Pack::open(&pack)?);
        }
    }
    Ok(packs)
}

impl Pack {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let index = path.with_extension("idx");
        Self::parse(
            fs::read(path).map_err(Error::at(path))?,
            &fs::read(&index).map_err(Error::at(&index))?,
        )
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.entries.iter().map(|entry| entry.0)
    }

    fn parse(data: Vec<u8>, index: &[u8]) -> Result<Self> {
        let mut body = verified(&data)?;
        let end = body.len();
        let mut idx = verified(index)?;
        if take(&mut body, 8)? != HEADER || take(&mut idx, 8)? != INDEX {
            return Err(Error::Pack("expected pack and index version 2"));
        }
        let count = number(&mut body)? as usize;
        let mut fan = [0usize; 256];
        for n in &mut fan {
            *n = number(&mut idx)? as usize;
        }
        if fan[255] != count || count > idx.len() / 28 {
            return Err(Error::Pack("invalid object count"));
        }
        let mut names = take(&mut idx, count * 20)?;
        let mut checks = take(&mut idx, count * 4)?;
        let mut positions = take(&mut idx, count * 4)?;
        let len = idx.len().checked_sub(20).ok_or(SHORT)?;
        let large = take(&mut idx, len)?;
        if !large.len().is_multiple_of(8) || idx != &data[end..] {
            return Err(Error::Pack("index does not match pack"));
        }
        let mut entries = Vec::with_capacity(count);
        let mut ordered = BTreeMap::new();
        let mut wide = 0;
        for (bucket, limit) in fan.into_iter().enumerate() {
            if limit < entries.len() || limit > count {
                return Err(Error::Pack("invalid fanout"));
            }
            while entries.len() < limit {
                let name = id(&mut names)?;
                if name.as_bytes()[0] as usize != bucket
                    || entries.last().is_some_and(|&(prev, _)| prev >= name)
                {
                    return Err(Error::Pack("unordered object IDs"));
                }
                let pos = number(&mut positions)?;
                let offset = if pos >> 31 == 0 {
                    pos as usize
                } else {
                    wide += 1;
                    let start = ((pos & 0x7fffffff) as usize).checked_mul(8).ok_or(SHORT)?;
                    let bytes = large
                        .get(start..)
                        .and_then(|s| s.first_chunk::<8>())
                        .ok_or(SHORT)?;
                    usize::try_from(u64::from_be_bytes(*bytes)).map_err(|_| SHORT)?
                };
                if offset < 12
                    || offset >= end
                    || ordered
                        .insert(offset, (name, number(&mut checks)?))
                        .is_some()
                {
                    return Err(Error::Pack("invalid entry offset"));
                }
                entries.push((name, offset));
            }
        }
        let mut offsets = BTreeMap::new();
        let mut next = end;
        for (offset, (name, expected)) in ordered.into_iter().rev() {
            if crc(&data[offset..next]) != expected {
                return Err(Error::Pack("entry CRC mismatch"));
            }
            offsets.insert(offset, (name, next));
            next = offset;
        }
        if next != 12 || wide != large.len() / 8 {
            return Err(Error::Pack("invalid offset table"));
        }
        Ok(Self {
            data,
            fan,
            entries,
            offsets,
        })
    }

    fn bucket(&self, first: u8) -> &[(ObjectId, usize)] {
        let i = usize::from(first);
        let start = if i == 0 { 0 } else { self.fan[i - 1] };
        &self.entries[start..self.fan[i]]
    }

    pub(crate) fn prefix(&self, prefix: &str, out: &mut Vec<ObjectId>) {
        // The repository has already validated the hexadecimal prefix.
        let bucket = self.bucket(u8::from_str_radix(&prefix[..2], 16).unwrap());
        let start = bucket.partition_point(|(name, _)| name.to_hex().as_str() < prefix);
        out.extend(
            bucket[start..]
                .iter()
                .map(|e| e.0)
                .take_while(|name| name.to_hex().starts_with(prefix)),
        );
    }

    fn locate(&self, name: ObjectId) -> Option<usize> {
        let bucket = self.bucket(name.as_bytes()[0]);
        bucket
            .binary_search_by_key(&name, |e| e.0)
            .ok()
            .map(|i| bucket[i].1)
    }

    pub(crate) fn read(&self, name: ObjectId) -> Result<Option<Object>> {
        let Some(mut offset) = self.locate(name) else {
            return Ok(None);
        };
        let mut chain = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut obj = loop {
            if !seen.insert(offset) || chain.len() > 128 {
                return Err(Error::Pack("cyclic or excessive delta chain"));
            }
            let &(expected, end) = self
                .offsets
                .get(&offset)
                .ok_or(Error::Pack("missing base offset"))?;
            let mut input = &self.data[offset..end];
            let first = byte(&mut input)?;
            let size = delta::size(&mut input, first, 4)?;
            let kind = match (first >> 4) & 7 {
                1 => ObjectKind::Commit,
                2 => ObjectKind::Tree,
                3 => ObjectKind::Blob,
                4 => ObjectKind::Tag,
                t @ (6 | 7) => {
                    offset = if t == 6 {
                        offset.checked_sub(delta::distance(&mut input)?)
                    } else {
                        self.locate(id(&mut input)?)
                    }
                    .ok_or(Error::Pack("missing delta base"))?;
                    chain.push((expected, input, size));
                    continue;
                }
                _ => return Err(Error::Pack("unknown entry type")),
            };
            let content = inflate(input, size)?;
            if hash_object(kind, &content) != expected {
                return Err(Error::Pack("base ID mismatch"));
            }
            break Object { kind, content };
        };
        for (expected, input, size) in chain.into_iter().rev() {
            obj.content = delta::apply(&obj.content, &inflate(input, size)?)?;
            if hash_object(obj.kind, &obj.content) != expected {
                return Err(Error::Pack("delta ID mismatch"));
            }
        }
        Ok(Some(obj))
    }
}

// Require an actual zlib end marker at the next indexed boundary.
fn inflate(input: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut rest = input;
    let data = inflate_one(&mut rest, size)?;
    if !rest.is_empty() {
        return Err(Error::Pack("incorrect entry length"));
    }
    Ok(data)
}

fn inflate_one(input: &mut &[u8], size: usize) -> Result<Vec<u8>> {
    inflate_stream(input, Some(size))
}

pub(crate) fn inflate_stream(input: &mut &[u8], size: Option<usize>) -> Result<Vec<u8>> {
    let mut z = Decompress::new(true);
    let mut result = Vec::new();
    let mut buf = [0; 16384];
    loop {
        let start = z.total_in() as usize;
        let status = z
            .decompress(&input[start..], &mut buf, FlushDecompress::None)
            .map_err(|_| Error::Pack("bad zlib stream"))?;
        let n = z.total_out() as usize;
        if size.is_some_and(|size| n > size) {
            return Err(Error::Pack("inflated entry too long"));
        }
        if n == result.len() && start == z.total_in() as usize && status != Status::StreamEnd {
            return Err(SHORT);
        }
        result.extend_from_slice(&buf[..n - result.len()]);
        if status == Status::StreamEnd {
            if size.is_some_and(|size| n != size) {
                return Err(Error::Pack("incorrect entry length"));
            }
            *input = &input[z.total_in() as usize..];
            return Ok(result);
        }
    }
}
