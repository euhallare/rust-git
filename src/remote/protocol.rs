//! Git protocol v0. Only text packets are negotiated; the pack travels raw.
use super::HEADS;
use crate::{
    Error, Result, checkout,
    object::ObjectId,
    repo::{Head, validate_ref_name},
};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Write},
};

pub(super) const IO: Error = Error::Remote("SSH transfer failed or ended unexpectedly");
const INVALID: Error = Error::Remote("invalid Git protocol response");
const MAX: usize = 65520;
pub(super) const ZERO: ObjectId = ObjectId::from_bytes([0; 20]);

pub(super) fn packet(input: &mut impl Read) -> Result<Option<String>> {
    let mut header = [0; 4];
    input.read_exact(&mut header).map_err(|_| IO)?;
    if !header.iter().all(u8::is_ascii_hexdigit) {
        return Err(INVALID);
    }
    let size = usize::from_str_radix(std::str::from_utf8(&header).map_err(|_| INVALID)?, 16)
        .map_err(|_| INVALID)?;
    if size == 0 {
        return Ok(None);
    }
    if !(4..=MAX).contains(&size) {
        return Err(INVALID);
    }
    let mut bytes = vec![0; size - 4];
    input.read_exact(&mut bytes).map_err(|_| IO)?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    let line = String::from_utf8(bytes).map_err(|_| INVALID)?;
    if line.starts_with("ERR ") {
        return Err(Error::Remote("Git service refused request"));
    }
    Ok(Some(line))
}

pub(super) fn send(out: &mut impl Write, line: &str) -> Result<()> {
    let len = line.len() + 5;
    if len > MAX {
        return Err(Error::Remote("request too long"));
    }
    writeln!(out, "{len:04x}{line}").map_err(|_| IO)
}

pub(super) fn flush(out: &mut impl Write) -> Result<()> {
    out.write_all(b"0000").map_err(|_| IO)
}

#[derive(Default)]
pub(super) struct Advertisement {
    pub refs: BTreeMap<String, ObjectId>,
    pub caps: HashSet<String>,
    symbolic: Option<String>,
}

impl Advertisement {
    pub fn read(input: &mut impl Read) -> Result<Self> {
        let mut ad = Self::default();
        let mut first = true;
        let mut budget = 16usize * 1024 * 1024;
        while let Some(line) = packet(input)? {
            budget = budget.checked_sub(line.len() + 4).ok_or(INVALID)?;
            let record = if let Some((record, caps)) = line.split_once('\0') {
                if !first || caps.chars().any(char::is_control) {
                    return Err(INVALID);
                }
                for cap in caps.split_ascii_whitespace() {
                    if cap.starts_with("object-format=") && cap != "object-format=sha1" {
                        return Err(Error::Unsupported("remote object format"));
                    }
                    if let Some(target) = cap.strip_prefix("symref=HEAD:") {
                        checkout::branch_ref(target.strip_prefix(HEADS).ok_or(INVALID)?)
                            .map_err(|_| INVALID)?;
                        if ad.symbolic.replace(target.to_owned()).is_some() {
                            return Err(INVALID);
                        }
                    }
                    ad.caps.insert(cap.to_owned());
                }
                record
            } else {
                &line
            };
            let (hex, name) = record.split_once(' ').ok_or(INVALID)?;
            let id: ObjectId = hex.parse().map_err(|_| INVALID)?;
            if id == ZERO {
                if !first || name != "capabilities^{}" {
                    return Err(INVALID);
                }
            } else if name != ".have" {
                if let Some(tag) = name.strip_suffix("^{}") {
                    if !tag.starts_with("refs/tags/") || !ad.refs.contains_key(tag) {
                        return Err(INVALID);
                    }
                } else {
                    if name != "HEAD" {
                        validate_ref_name(name).map_err(|_| INVALID)?;
                    }
                    if let Some(branch) = name.strip_prefix(HEADS) {
                        checkout::branch_ref(branch).map_err(|_| INVALID)?;
                    }
                    if ad.refs.insert(name.to_owned(), id).is_some() {
                        return Err(INVALID);
                    }
                }
            }
            first = false;
        }
        if let Some(target) = &ad.symbolic
            && ad.refs.get(target) != ad.refs.get("HEAD")
        {
            return Err(INVALID);
        }
        Ok(ad)
    }

    pub fn head(&self) -> Head {
        if let Some(target) = &self.symbolic {
            Head::Branch(target.clone())
        } else if let Some(id) = self.refs.get("HEAD") {
            Head::Detached(*id)
        } else {
            // Protocol v0 does not normally advertise an unborn HEAD.
            Head::Branch("refs/heads/main".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fragmented<'a>(&'a [u8]);
    impl Read for Fragmented<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn fragmented_packets_and_detached_head() {
        let mut bytes = Vec::new();
        let id = ObjectId::from_bytes([7; 20]);
        send(&mut bytes, &format!("{id} HEAD\0object-format=sha1")).unwrap();
        flush(&mut bytes).unwrap();
        let ad = Advertisement::read(&mut Fragmented(&bytes)).unwrap();
        assert_eq!(ad.head(), Head::Detached(id));
        assert!(send(&mut bytes, &"a".repeat(MAX)).is_err());
    }

    #[test]
    fn inconsistent_head_or_duplicate_ref_is_invalid() {
        let id = ObjectId::from_bytes([1; 20]);
        let other = ObjectId::from_bytes([2; 20]);
        for first in ["HEAD\0symref=HEAD:refs/heads/main", "refs/heads/main"] {
            let mut bytes = Vec::new();
            send(&mut bytes, &format!("{id} {first}")).unwrap();
            send(&mut bytes, &format!("{other} refs/heads/main")).unwrap();
            flush(&mut bytes).unwrap();
            assert!(Advertisement::read(&mut bytes.as_slice()).is_err());
        }
    }
}
