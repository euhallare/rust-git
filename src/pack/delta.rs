//! Pack entry sizes and delta sizes are little-endian varints. Backward
//! distances instead use a biased, most-significant-group-first encoding.
use super::{Error, Result, byte, take};
const OVERFLOW: Error = Error::Pack("integer overflow");

pub(super) fn size(input: &mut &[u8], mut b: u8, mut shift: u32) -> Result<usize> {
    let mut n = usize::from(b) & ((1 << shift) - 1);
    while b & 128 != 0 {
        b = byte(input)?;
        let part = usize::from(b & 127);
        if shift >= usize::BITS || part > usize::MAX >> shift {
            return Err(OVERFLOW);
        }
        n |= part << shift;
        shift += 7;
    }
    Ok(n)
}
pub(super) fn distance(input: &mut &[u8]) -> Result<usize> {
    let mut b = byte(input)?;
    let mut n = usize::from(b & 127);
    while b & 128 != 0 {
        b = byte(input)?;
        n = n
            .checked_add(1)
            .and_then(|x| x.checked_mul(128))
            .ok_or(OVERFLOW)?
            | usize::from(b & 127);
    }
    Ok(n)
}
pub(super) fn apply(base: &[u8], code: &[u8]) -> Result<Vec<u8>> {
    apply_limited(base, code, usize::MAX)
}

pub(super) fn apply_limited(base: &[u8], mut code: &[u8], limit: usize) -> Result<Vec<u8>> {
    let first = byte(&mut code)?;
    if size(&mut code, first, 7)? != base.len() {
        return Err(Error::Pack("wrong delta base length"));
    }
    let first = byte(&mut code)?;
    let len = size(&mut code, first, 7)?;
    if len > limit {
        return Err(Error::Pack("expanded pack too large"));
    }
    let mut out = Vec::new();
    while !code.is_empty() {
        let op = byte(&mut code)?;
        let piece = match op {
            0 => return Err(Error::Pack("reserved delta instruction")),
            1..=127 => take(&mut code, op as usize)?,
            _ => {
                let mut args = [0u8; 8];
                for (i, arg) in args[..7].iter_mut().enumerate() {
                    if op & (1 << i) != 0 {
                        *arg = byte(&mut code)?;
                    }
                }
                let pos = u32::from_le_bytes(args[..4].try_into().unwrap()) as usize;
                let mut n = u32::from_le_bytes(args[4..].try_into().unwrap()) as usize;
                if n == 0 {
                    n = 65536;
                }
                base.get(pos..)
                    .and_then(|s| s.get(..n))
                    .ok_or(Error::Pack("delta copy outside base"))?
            }
        };
        if piece.len() > len - out.len() {
            return Err(Error::Pack("delta output too long"));
        }
        out.extend_from_slice(piece);
    }
    if out.len() != len {
        return Err(Error::Pack("short delta output"));
    }
    Ok(out)
}

pub(super) fn header(out: &mut Vec<u8>, kind: u8, mut n: usize) {
    let bits = if kind == 0 { 7 } else { 4 };
    let mut b = (kind << 4) | (n & ((1 << bits) - 1)) as u8;
    n >>= bits;
    while n != 0 {
        out.push(b | 128);
        b = (n & 127) as u8;
        n >>= 7;
    }
    out.push(b);
}
pub(super) fn put_distance(out: &mut Vec<u8>, mut n: usize) {
    let start = out.len();
    out.push((n & 127) as u8);
    while n >= 128 {
        n = (n >> 7) - 1;
        out.push(128 | (n & 127) as u8);
    }
    out[start..].reverse();
}
fn copy(out: &mut Vec<u8>, mut pos: usize, mut n: usize) {
    while n > 0 {
        let count = n.min(65536);
        let start = out.len();
        out.push(128);
        let args = (pos as u64) | (((count & 65535) as u64) << 32);
        for (i, b) in args.to_le_bytes().into_iter().enumerate() {
            if b != 0 {
                out[start] |= 1 << i;
                out.push(b);
            }
        }
        n -= count;
        pos += count;
    }
}

// Encode the changed middle as literals and reuse both unchanged ends.
pub(super) fn encode(base: &[u8], target: &[u8]) -> Option<Vec<u8>> {
    if base.len() > u32::MAX as usize {
        return None;
    }
    let prefix = base.iter().zip(target).take_while(|(a, b)| a == b).count();
    let suffix = base[prefix..]
        .iter()
        .rev()
        .zip(target[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if prefix + suffix < 8 {
        return None;
    }
    let mut code = Vec::new();
    header(&mut code, 0, base.len());
    header(&mut code, 0, target.len());
    copy(&mut code, 0, prefix);
    for literal in target[prefix..target.len() - suffix].chunks(127) {
        code.push(literal.len() as u8);
        code.extend_from_slice(literal);
    }
    copy(&mut code, base.len() - suffix, suffix);
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_delta_programs() {
        for code in [
            &[1, 0][..],
            &[3, 0, 0],
            &[3, 1, 2, 42],
            &[3, 1, 0x91, 3, 1],
            &[3, 4, 0x90, 3],
            &[3, 1, 0x90, 2],
            &[128; 16],
        ] {
            assert!(apply(b"abc", code).is_err());
        }
    }

    #[test]
    fn long_copies_and_literals_round_trip() {
        let base = vec![42; 200000];
        let mut target = base.clone();
        target.splice(70000..70100, vec![21; 500]);
        let code = encode(&base, &target).unwrap();
        assert_eq!(apply(&base, &code).unwrap(), target);
        for n in [1, 127, 128, 16384, usize::MAX] {
            let mut bytes = Vec::new();
            put_distance(&mut bytes, n);
            assert_eq!(distance(&mut bytes.as_slice()).unwrap(), n);
        }
    }
}
