//! Line-based three-way merge. All coordinates used to group edits refer to
//! the common ancestor, so insertions on one side never shift the other side.

use std::collections::HashMap;

use crate::diff::{self, Change, split_lines};

pub(super) struct Merged {
    pub data: Vec<u8>,
    pub conflicted: bool,
    eol: &'static [u8],
}

pub(super) fn merge(base: &[u8], ours: &[u8], theirs: &[u8], labels: [&str; 2]) -> Merged {
    let base = split_lines(base);
    let ours = split_lines(ours);
    let theirs = split_lines(theirs);
    let mut left = histogram(&base, &ours).into_iter().peekable();
    let mut right = histogram(&base, &theirs).into_iter().peekable();
    // Use CRLF markers when the ancestor and both sides agree. A side
    // without a line ending inherits the ancestor's convention.
    let crlf = base.first().is_some_and(|s| s.ends_with(b"\r\n"))
        && [&ours, &theirs].into_iter().all(|lines| {
            lines
                .first()
                .is_none_or(|s| !s.ends_with(b"\n") || s.ends_with(b"\r\n"))
        });
    let mut out = Merged {
        eol: if crlf { b"\r\n" } else { b"\n" },
        data: Vec::new(),
        conflicted: false,
    };
    let mut pos = 0;
    let mut overlaps = Vec::new();
    let (mut ours_pos, mut theirs_pos) = (0, 0);

    while let Some(start) = [left.peek(), right.peek()]
        .into_iter()
        .flatten()
        .map(|c| c.start_a)
        .min()
    {
        // Git treats touching edits as overlapping, including insertions at
        // either boundary. Grow the region until neither side extends it.
        let mut end = start;
        let mut a = None;
        let mut b = None;
        loop {
            if let Some(c) = left.next_if(|c| c.start_a <= end) {
                end = end.max(c.start_a + c.len_a);
                a = Some(c);
            } else if let Some(c) = right.next_if(|c| c.start_a <= end) {
                end = end.max(c.start_a + c.len_a);
                b = Some(c);
            } else {
                break;
            }
        }
        // From the last edit on each side, count unchanged lines up to
        // the region's end. A side with no edits advances just like the base.
        let advance = |last: Option<Change>, cursor: usize| match last {
            Some(c) => c.start_b + c.len_b + (end - c.start_a - c.len_a),
            None => cursor + (end - pos),
        };
        let x = advance(a, ours_pos);
        let y = advance(b, theirs_pos);
        if a.is_some() && b.is_some() {
            // Refine each overlap independently, then simplify nearby
            // markers together. Re-aligning across the gap could move a
            // repeated line from one conflict into a different conflict.
            if overlaps.is_empty() {
                append(&mut out.data, &base[pos..start]);
            }
            overlaps.push((ours_pos + (start - pos)..x, theirs_pos + (start - pos)..y));
        } else {
            out.refine(&ours, &theirs, &mut overlaps, labels);
            if a.is_some() {
                append(&mut out.data, &ours[ours_pos..x]);
            } else {
                append(&mut out.data, &theirs[theirs_pos..y]);
            }
        }
        pos = end;
        ours_pos = x;
        theirs_pos = y;
    }
    out.refine(&ours, &theirs, &mut overlaps, labels);
    append(&mut out.data, &base[pos..]);
    out
}

fn append(out: &mut Vec<u8>, lines: &[&[u8]]) {
    for line in lines {
        out.extend_from_slice(line);
    }
}

type Overlap = (std::ops::Range<usize>, std::ops::Range<usize>);

impl Merged {
    /// Diff the overlapping versions again to pull identical lines outside
    /// markers. Like Git, group conflicts separated by at most three lines.
    fn refine(
        &mut self,
        left: &[&[u8]],
        right: &[&[u8]],
        overlaps: &mut Vec<Overlap>,
        labels: [&str; 2],
    ) {
        let (Some(first), Some(last)) = (overlaps.first(), overlaps.last()) else {
            return;
        };
        let mut pos = first.0.start;
        let end = last.0.end;
        let mut edits = overlaps
            .drain(..)
            .flat_map(|(l, r)| {
                let (x, y) = (l.start, r.start);
                histogram(&left[l], &right[r])
                    .into_iter()
                    .map(move |c| Change {
                        start_a: x + c.start_a,
                        start_b: y + c.start_b,
                        ..c
                    })
            })
            .peekable();
        while let Some(c) = edits.next() {
            let mut a = c.start_a + c.len_a;
            let mut b = c.start_b + c.len_b;
            while let Some(next) = edits.next_if(|n| n.start_a <= a + 3) {
                a = next.start_a + next.len_a;
                b = next.start_b + next.len_b;
            }
            append(&mut self.data, &left[pos..c.start_a]);
            self.conflicted = true;
            self.data.extend_from_slice(b"<<<<<<< ");
            self.data.extend_from_slice(labels[0].as_bytes());
            self.data.extend_from_slice(self.eol);
            self.side(&left[c.start_a..a]);
            self.data.extend_from_slice(b"=======");
            self.data.extend_from_slice(self.eol);
            self.side(&right[c.start_b..b]);
            self.data.extend_from_slice(b">>>>>>> ");
            self.data.extend_from_slice(labels[1].as_bytes());
            self.data.extend_from_slice(self.eol);
            pos = a;
        }
        append(&mut self.data, &left[pos..end]);
    }

    fn side(&mut self, lines: &[&[u8]]) {
        append(&mut self.data, lines);
        if !self.data.ends_with(b"\n") {
            self.data.extend_from_slice(self.eol);
        }
    }
}

/// Git's default merge strategy uses histogram alignment. Split the region
/// around a long, uncommon matching run, then align the two remaining gaps.
/// Use an explicit stack so deeply nested splits don't consume call frames.
fn histogram(a: &[&[u8]], b: &[&[u8]]) -> Vec<Change> {
    let (left, right, _) = diff::classify_lines(a, b);
    let mut changed_a = vec![true; a.len()];
    let mut changed_b = vec![true; b.len()];
    let mut gaps = vec![(0..a.len(), 0..b.len())];
    while let Some((x, y)) = gaps.pop() {
        if x.is_empty() || y.is_empty() {
            continue;
        }
        let Some((i, j, len)) = anchor(&left[x.clone()], &right[y.clone()]) else {
            // No low-frequency anchor. Fall back to Myers for this gap.
            changed_a[x.clone()].fill(false);
            changed_b[y.clone()].fill(false);
            for c in diff::diff_lines(&a[x.clone()], &b[y.clone()]) {
                let i = x.start + c.start_a;
                let j = y.start + c.start_b;
                changed_a[i..i + c.len_a].fill(true);
                changed_b[j..j + c.len_b].fill(true);
            }
            continue;
        };
        if len > 0 {
            let (i, j) = (x.start + i, y.start + j);
            changed_a[i..i + len].fill(false);
            changed_b[j..j + len].fill(false);
            gaps.push((i + len..x.end, j + len..y.end));
            gaps.push((x.start..i, y.start..j));
        }
    }
    diff::compact_changes(&left, &right, &mut changed_a, &mut changed_b)
}

/// Start on each side and length. A zero-length match means no common
/// lines. None means the only common lines occur too often to be useful.
fn anchor(a: &[u32], b: &[u32]) -> Option<(usize, usize, usize)> {
    const MAX_OCCURRENCES: usize = 64;
    let mut positions: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, &line) in a.iter().enumerate() {
        positions.entry(line).or_default().push(i);
    }
    let mut best = (0, 0, 0);
    let mut rarity = MAX_OCCURRENCES + 1;
    let mut common = false;
    let mut j = 0;
    while j < b.len() {
        let mut next = j + 1;
        if let Some(matches) = positions.get(&b[j]) {
            common = true;
            if matches.len() <= rarity {
                let mut skip = 0;
                for &i in matches {
                    if i < skip {
                        continue;
                    }
                    let (mut x, mut y) = (i, j);
                    let mut count = matches.len();
                    while x > 0 && y > 0 && a[x - 1] == b[y - 1] {
                        x -= 1;
                        y -= 1;
                        count = count.min(positions[&a[x]].len());
                    }
                    let mut len = i - x + 1;
                    while x + len < a.len() && y + len < b.len() && a[x + len] == b[y + len] {
                        count = count.min(positions[&a[x + len]].len());
                        len += 1;
                    }
                    next = next.max(y + len);
                    skip = x + len;
                    if len > best.2 || count < rarity {
                        best = (x, y, len);
                        rarity = count;
                    }
                }
            }
        }
        j = next;
    }
    (!common || rarity <= MAX_OCCURRENCES).then_some(best)
}
