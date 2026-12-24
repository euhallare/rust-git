//! A wire pack has no index. Find entry boundaries at zlib end markers
//! and resolve bases within this pack only, including forward REF_DELTAs.
use super::{
    Error, HEADER, ObjectId, ObjectKind, Result, byte, delta, hash_object, id, inflate_one, number,
    take, verified,
};
use crate::repo::Repository;
use std::collections::HashMap;

pub(crate) const LIMIT: usize = 256 * 1024 * 1024;

#[derive(Hash, Eq, PartialEq)]
enum Base {
    Offset(usize),
    Id(ObjectId),
}

struct Entry {
    offset: usize,
    kind: ObjectKind,
    content: Vec<u8>,
    depth: usize,
}

pub(crate) fn unpack(repo: &Repository, bytes: &[u8]) -> Result<()> {
    let mut input = verified(bytes)?;
    let end = input.len();
    if take(&mut input, 8)? != HEADER {
        return Err(Error::Pack("expected pack version 2"));
    }
    let count = number(&mut input)?;
    if count > 500_000 {
        return Err(Error::Pack("too many incoming objects"));
    }
    let mut budget = LIMIT;
    let mut ready = Vec::new();
    let mut waiting = HashMap::<Base, Vec<(usize, Vec<u8>)>>::new();
    for _ in 0..count {
        let offset = end - input.len();
        let first = byte(&mut input)?;
        let size = delta::size(&mut input, first, 4)?;
        budget = budget
            .checked_sub(size)
            .ok_or(Error::Pack("incoming pack too large"))?;
        let kind = match (first >> 4) & 7 {
            1 => ObjectKind::Commit,
            2 => ObjectKind::Tree,
            3 => ObjectKind::Blob,
            4 => ObjectKind::Tag,
            t @ (6 | 7) => {
                let base = if t == 6 {
                    Base::Offset(
                        offset
                            .checked_sub(delta::distance(&mut input)?)
                            .ok_or(Error::Pack("bad delta offset"))?,
                    )
                } else {
                    Base::Id(id(&mut input)?)
                };
                waiting
                    .entry(base)
                    .or_default()
                    .push((offset, inflate_one(&mut input, size)?));
                continue;
            }
            _ => return Err(Error::Pack("unknown entry type")),
        };
        ready.push(Entry {
            offset,
            kind,
            content: inflate_one(&mut input, size)?,
            depth: 0,
        });
    }
    if !input.is_empty() {
        return Err(Error::Pack("trailing pack data"));
    }

    while let Some(Entry {
        offset,
        kind,
        content,
        depth,
    }) = ready.pop()
    {
        let name = hash_object(kind, &content);
        repo.check_object_path(&name)?;
        repo.write_object(kind, &content)?;
        for key in [Base::Offset(offset), Base::Id(name)] {
            let Some(children) = waiting.remove(&key) else {
                continue;
            };
            if depth >= 128 {
                return Err(Error::Pack("excessive delta chain"));
            }
            for (offset, code) in children {
                let result = delta::apply_limited(&content, &code, budget)?;
                budget -= result.len();
                ready.push(Entry {
                    offset,
                    kind,
                    content: result,
                    depth: depth + 1,
                });
            }
        }
    }
    if !waiting.is_empty() {
        return Err(Error::Pack("missing or cyclic delta base"));
    }
    Ok(())
}
