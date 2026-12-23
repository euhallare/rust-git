//! Line diffs: Myers' O(ND) algorithm, plus the clean-up steps Git wraps around it.
//!
//! The pipeline mirrors Git's `xdiff` library so that output is byte-identical
//! to `git diff --no-indent-heuristic`:
//!
//! 1. **Classify** every line into an integer id, so comparing lines is
//!    comparing integers.
//! 2. **Trim** the common prefix and suffix.
//! 3. **Discard** lines that can't be part of a useful match: lines absent from
//!    the other file, and very frequent lines surrounded by such lines.
//! 4. **Myers**, divide-and-conquer variant: find the *middle snake* of the
//!    shortest edit script, then recurse on both halves. Linear space.
//! 5. **Compact**: slide each group of changed lines as far down as it goes
//!    (and line it up with a change in the other file where possible), so that
//!    equal diffs always have one canonical shape.
//! 6. **Format** the groups as unified-diff hunks.
//!
//! Differences from Git: Git's *indent heuristic* (on by default) is not
//! implemented, and neither are the speed heuristics Git switches on once an
//! edit script needs 256+ changes, so we always find a minimal script.

use std::collections::HashMap;

/// A run of changed lines: `len_a` lines of the old file starting at `start_a`
/// were replaced by `len_b` lines of the new file starting at `start_b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub start_a: usize,
    pub len_a: usize,
    pub start_b: usize,
    pub len_b: usize,
}

/// Splits into lines, keeping each line's `\n`. A last line without one is
/// kept as is, which is how a missing final newline stays visible.
pub fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|&b| b == b'\n').collect()
}

/// Git's binary check: a NUL byte in the first 8000 bytes.
pub fn is_binary(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

/// Upper bound on the "too frequent" threshold (Git's `XDL_MAX_EQLIMIT`).
const MAX_EQLIMIT: usize = 1024;
/// How far the "similar lines" scan looks around a line (`XDL_SIMSCAN_WINDOW`).
const SIMSCAN_WINDOW: isize = 100;
/// Multimatch lines survive if they are at least this dense (`XDL_KPDIS_RUN`).
const KPDIS_RUN: isize = 4;

/// Computes the changes that turn `a` into `b`, in file order.
pub fn diff_lines<'x>(a: &[&'x [u8]], b: &[&'x [u8]]) -> Vec<Change> {
    let (na, nb) = (a.len(), b.len());

    // 1. classify
    let (ids_a, ids_b, freq) = classify_lines(a, b);

    // 2. trim common prefix and suffix
    let lim = na.min(nb);
    let start = (0..lim).take_while(|&i| ids_a[i] == ids_b[i]).count();
    let suffix = (0..lim - start)
        .take_while(|&i| ids_a[na - 1 - i] == ids_b[nb - 1 - i])
        .count();
    let (end_a, end_b) = (na - suffix, nb - suffix);

    // 3. discard hopeless lines (they are changes by definition)
    let mlim = bogosqrt(na).min(MAX_EQLIMIT);
    let dis_a = discard_levels(&ids_a, &freq, 1, start, end_a, mlim);
    let dis_b = discard_levels(&ids_b, &freq, 0, start, end_b, mlim);
    let mut chg_a = vec![false; na];
    let mut chg_b = vec![false; nb];
    let (red_a, idx_a) = reduce(&ids_a, &dis_a, start, end_a, &mut chg_a);
    let (red_b, idx_b) = reduce(&ids_b, &dis_b, start, end_b, &mut chg_b);

    // 4. Myers on what is left
    let diagonals = red_a.len() + red_b.len() + 3;
    let mut myers = Myers {
        a: &red_a,
        b: &red_b,
        idx_a: &idx_a,
        idx_b: &idx_b,
        chg_a: &mut chg_a,
        chg_b: &mut chg_b,
        kvdf: vec![0; diagonals],
        kvdb: vec![0; diagonals],
        base: red_b.len() as isize + 1,
    };
    myers.recs_cmp(0, red_a.len(), 0, red_b.len());

    // 5. canonical placement of every change group
    compact_changes(&ids_a, &ids_b, &mut chg_a, &mut chg_b)
}

/// Shared by the Myers diff and the merge algorithm.
pub(crate) fn compact_changes(
    ids_a: &[u32],
    ids_b: &[u32],
    chg_a: &mut [bool],
    chg_b: &mut [bool],
) -> Vec<Change> {
    compact(chg_a, ids_a, chg_b);
    compact(chg_b, ids_b, chg_a);
    changes_from_marks(chg_a, chg_b)
}

pub(crate) fn classify_lines<'x>(
    a: &[&'x [u8]],
    b: &[&'x [u8]],
) -> (Vec<u32>, Vec<u32>, Vec<[u32; 2]>) {
    let mut classes: HashMap<&'x [u8], u32> = HashMap::new();
    let mut freq: Vec<[u32; 2]> = Vec::new(); // occurrences per class in (a, b)
    let ids_a = classify(a, 0, &mut classes, &mut freq);
    let ids_b = classify(b, 1, &mut classes, &mut freq);
    (ids_a, ids_b, freq)
}

fn classify<'x>(
    lines: &[&'x [u8]],
    side: usize,
    classes: &mut HashMap<&'x [u8], u32>,
    freq: &mut Vec<[u32; 2]>,
) -> Vec<u32> {
    lines
        .iter()
        .map(|&line| {
            let next = classes.len() as u32;
            let id = *classes.entry(line).or_insert(next);
            if id as usize == freq.len() {
                freq.push([0, 0]);
            }
            freq[id as usize][side] += 1;
            id
        })
        .collect()
}

/// Git's "bogus square root": a cheap power-of-two estimate of `sqrt(n)`.
fn bogosqrt(mut n: usize) -> usize {
    let mut i = 1;
    while n > 0 {
        i <<= 1;
        n >>= 2;
    }
    i
}

/// For each line in `start..end`: 0 = no match in the other file, 1 = a few
/// matches, 2 = many matches (at least `mlim`). Lines outside the range are 0.
fn discard_levels(
    ids: &[u32],
    freq: &[[u32; 2]],
    other: usize,
    start: usize,
    end: usize,
    mlim: usize,
) -> Vec<u8> {
    let mut levels = vec![0; ids.len()];
    for i in start..end {
        let matches = freq[ids[i] as usize][other] as usize;
        levels[i] = match matches {
            0 => 0,
            m if m >= mlim => 2,
            _ => 1,
        };
    }
    levels
}

/// Drops hopeless lines (marking them changed) and returns the survivors'
/// class ids plus their positions in the original file.
fn reduce(
    ids: &[u32],
    dis: &[u8],
    start: usize,
    end: usize,
    chg: &mut [bool],
) -> (Vec<u32>, Vec<usize>) {
    let mut reduced = Vec::new();
    let mut index = Vec::new();
    for i in start..end {
        let keep = dis[i] == 1
            || (dis[i] == 2 && !is_noise(dis, i as isize, start as isize, end as isize - 1));
        if keep {
            reduced.push(ids[i]);
            index.push(i);
        } else {
            chg[i] = true;
        }
    }
    (reduced, index)
}

/// A frequent line (`dis[i] == 2`) is noise when it sits in a run made of
/// unmatched lines and other frequent lines, and unmatched lines dominate.
/// `s..=e` is the range being diffed.
fn is_noise(dis: &[u8], i: isize, mut s: isize, mut e: isize) -> bool {
    if i - s > SIMSCAN_WINDOW {
        s = i - SIMSCAN_WINDOW;
    }
    if e - i > SIMSCAN_WINDOW {
        e = i + SIMSCAN_WINDOW;
    }
    let (mut unmatched_before, mut frequent_before) = (0isize, 1isize);
    let mut r = 1;
    while i - r >= s {
        match dis[(i - r) as usize] {
            0 => unmatched_before += 1,
            2 => frequent_before += 1,
            _ => break,
        }
        r += 1;
    }
    if unmatched_before == 0 {
        return false;
    }
    let (mut unmatched_after, mut frequent_after) = (0isize, 1isize);
    r = 1;
    while i + r <= e {
        match dis[(i + r) as usize] {
            0 => unmatched_after += 1,
            2 => frequent_after += 1,
            _ => break,
        }
        r += 1;
    }
    if unmatched_after == 0 {
        return false;
    }
    let unmatched = unmatched_before + unmatched_after;
    let frequent = frequent_before + frequent_after;
    frequent * KPDIS_RUN < frequent + unmatched
}

/// State for the divide-and-conquer Myers search.
///
/// `a`/`b` are the reduced class-id sequences; `idx_*` map a reduced position
/// back to the real line so results can be written into `chg_*`.
struct Myers<'a> {
    a: &'a [u32],
    b: &'a [u32],
    idx_a: &'a [usize],
    idx_b: &'a [usize],
    chg_a: &'a mut [bool],
    chg_b: &'a mut [bool],
    /// Furthest-reaching x per diagonal, forward and backward. Diagonal `d`
    /// (`x - y`) lives at index `base + d`.
    kvdf: Vec<isize>,
    kvdb: Vec<isize>,
    base: isize,
}

impl Myers<'_> {
    /// Marks the lines of `a[off1..lim1]` and `b[off2..lim2]` that are not part
    /// of a shortest common subsequence.
    fn recs_cmp(&mut self, mut off1: usize, mut lim1: usize, mut off2: usize, mut lim2: usize) {
        while off1 < lim1 && off2 < lim2 && self.a[off1] == self.b[off2] {
            off1 += 1;
            off2 += 1;
        }
        while off1 < lim1 && off2 < lim2 && self.a[lim1 - 1] == self.b[lim2 - 1] {
            lim1 -= 1;
            lim2 -= 1;
        }
        if off1 == lim1 {
            for i in off2..lim2 {
                self.chg_b[self.idx_b[i]] = true;
            }
        } else if off2 == lim2 {
            for i in off1..lim1 {
                self.chg_a[self.idx_a[i]] = true;
            }
        } else {
            let (i1, i2) = self.split(off1 as isize, lim1 as isize, off2 as isize, lim2 as isize);
            let (i1, i2) = (i1 as usize, i2 as usize);
            self.recs_cmp(off1, i1, off2, i2);
            self.recs_cmp(i1, lim1, i2, lim2);
        }
    }

    fn ix(&self, d: isize) -> usize {
        (self.base + d) as usize
    }

    /// Finds the middle snake: runs the forward search from the top-left and
    /// the backward search from the bottom-right, one edit at a time, until
    /// they overlap on a diagonal. Returns a point `(i1, i2)` on a shortest
    /// path that splits the problem in two.
    fn split(&mut self, off1: isize, lim1: isize, off2: isize, lim2: isize) -> (isize, isize) {
        let dmin = off1 - lim2;
        let dmax = lim1 - off2;
        let fmid = off1 - off2;
        let bmid = lim1 - lim2;
        let odd = (fmid - bmid) & 1 != 0;
        let (mut fmin, mut fmax) = (fmid, fmid);
        let (mut bmin, mut bmax) = (bmid, bmid);

        let at = self.ix(fmid);
        self.kvdf[at] = off1;
        let at = self.ix(bmid);
        self.kvdb[at] = lim1;

        loop {
            // Forward: extend every diagonal by one more edit.
            if fmin > dmin {
                fmin -= 1;
                let at = self.ix(fmin - 1);
                self.kvdf[at] = -1;
            } else {
                fmin += 1;
            }
            if fmax < dmax {
                fmax += 1;
                let at = self.ix(fmax + 1);
                self.kvdf[at] = -1;
            } else {
                fmax -= 1;
            }
            let mut d = fmax;
            while d >= fmin {
                let (lo, hi) = (self.kvdf[self.ix(d - 1)], self.kvdf[self.ix(d + 1)]);
                let mut i1 = if lo >= hi { lo + 1 } else { hi };
                let mut i2 = i1 - d;
                while i1 < lim1 && i2 < lim2 && self.a[i1 as usize] == self.b[i2 as usize] {
                    i1 += 1;
                    i2 += 1;
                }
                let at = self.ix(d);
                self.kvdf[at] = i1;
                if odd && bmin <= d && d <= bmax && self.kvdb[at] <= i1 {
                    return (i1, i2);
                }
                d -= 2;
            }

            // Backward: the same from the far corner.
            if bmin > dmin {
                bmin -= 1;
                let at = self.ix(bmin - 1);
                self.kvdb[at] = isize::MAX;
            } else {
                bmin += 1;
            }
            if bmax < dmax {
                bmax += 1;
                let at = self.ix(bmax + 1);
                self.kvdb[at] = isize::MAX;
            } else {
                bmax -= 1;
            }
            d = bmax;
            while d >= bmin {
                let (lo, hi) = (self.kvdb[self.ix(d - 1)], self.kvdb[self.ix(d + 1)]);
                let mut i1 = if lo < hi { lo } else { hi - 1 };
                let mut i2 = i1 - d;
                while i1 > off1
                    && i2 > off2
                    && self.a[(i1 - 1) as usize] == self.b[(i2 - 1) as usize]
                {
                    i1 -= 1;
                    i2 -= 1;
                }
                let at = self.ix(d);
                self.kvdb[at] = i1;
                if !odd && fmin <= d && d <= fmax && i1 <= self.kvdf[at] {
                    return (i1, i2);
                }
                d -= 2;
            }
        }
    }
}

/// A maximal run `start..end` of changed lines (empty runs are valid: they
/// mark the spot in this file that lines up with a change in the other file).
#[derive(Debug, Clone, Copy)]
struct Group {
    start: isize,
    end: isize,
}

fn marked(chg: &[bool], i: isize) -> bool {
    i >= 0 && (i as usize) < chg.len() && chg[i as usize]
}

fn group_init(chg: &[bool]) -> Group {
    let mut end = 0;
    while marked(chg, end) {
        end += 1;
    }
    Group { start: 0, end }
}

/// Moves to the next group; `false` at the end of the file.
fn group_next(g: &mut Group, chg: &[bool]) -> bool {
    if g.end == chg.len() as isize {
        return false;
    }
    g.start = g.end + 1;
    g.end = g.start;
    while marked(chg, g.end) {
        g.end += 1;
    }
    true
}

fn group_previous(g: &mut Group, chg: &[bool]) -> bool {
    if g.start == 0 {
        return false;
    }
    g.end = g.start - 1;
    g.start = g.end;
    while marked(chg, g.start - 1) {
        g.start -= 1;
    }
    true
}

/// Shifts the group down one line if the line below equals its first line
/// (the change is the same text either way). Absorbs a group it touches.
fn slide_down(g: &mut Group, chg: &mut [bool], ids: &[u32]) -> bool {
    if (g.end as usize) < ids.len() && ids[g.start as usize] == ids[g.end as usize] {
        chg[g.start as usize] = false;
        g.start += 1;
        chg[g.end as usize] = true;
        g.end += 1;
        while marked(chg, g.end) {
            g.end += 1;
        }
        true
    } else {
        false
    }
}

fn slide_up(g: &mut Group, chg: &mut [bool], ids: &[u32]) -> bool {
    if g.start > 0 && ids[(g.start - 1) as usize] == ids[(g.end - 1) as usize] {
        g.start -= 1;
        chg[g.start as usize] = true;
        g.end -= 1;
        chg[g.end as usize] = false;
        while marked(chg, g.start - 1) {
            g.start -= 1;
        }
        true
    } else {
        false
    }
}

/// Git's `xdl_change_compact` without the indent heuristic.
///
/// Many equally short scripts exist when a change can slide (inserting `a`
/// next to another `a`). This picks one canonical form: the group is slid as
/// far down as possible, except that if it can line up with a change in the
/// other file along the way, it rests at the last such spot, which turns an
/// unrelated delete + insert pair into one replacement.
fn compact(chg: &mut [bool], ids: &[u32], other: &[bool]) {
    let mut g = group_init(chg);
    let mut go = group_init(other);
    loop {
        if g.end != g.start {
            let mut earliest_end;
            let mut end_matching_other;
            loop {
                let group_size = g.end - g.start;
                end_matching_other = -1;
                while slide_up(&mut g, chg, ids) {
                    group_previous(&mut go, other);
                }
                earliest_end = g.end;
                if go.end > go.start {
                    end_matching_other = g.end;
                }
                while slide_down(&mut g, chg, ids) {
                    group_next(&mut go, other);
                    if go.end > go.start {
                        end_matching_other = g.end;
                    }
                }
                if group_size == g.end - g.start {
                    break;
                }
            }
            if g.end != earliest_end && end_matching_other != -1 {
                while go.end == go.start {
                    slide_up(&mut g, chg, ids);
                    group_previous(&mut go, other);
                }
            }
        }
        if !group_next(&mut g, chg) {
            break;
        }
        group_next(&mut go, other);
    }
}

/// Reads the change list off the two mark arrays: unmarked lines pair up
/// one-to-one, and each run of marks between them is one [`Change`].
fn changes_from_marks(chg_a: &[bool], chg_b: &[bool]) -> Vec<Change> {
    let (na, nb) = (chg_a.len(), chg_b.len());
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < na || j < nb {
        if !(i < na && chg_a[i]) && !(j < nb && chg_b[j]) {
            i += 1;
            j += 1;
            continue;
        }
        let (si, sj) = (i, j);
        while i < na && chg_a[i] {
            i += 1;
        }
        while j < nb && chg_b[j] {
            j += 1;
        }
        changes.push(Change {
            start_a: si,
            len_a: i - si,
            start_b: sj,
            len_b: j - sj,
        });
    }
    changes
}

/// Diffs two byte buffers and renders the hunks (no file header). Empty when
/// the inputs have identical lines.
pub fn unified(a: &[u8], b: &[u8], context: usize) -> Vec<u8> {
    let (lines_a, lines_b) = (split_lines(a), split_lines(b));
    let changes = diff_lines(&lines_a, &lines_b);
    write_hunks(&lines_a, &lines_b, &changes, context)
}

/// Renders `changes` as unified-diff hunks with `context` lines around each.
///
/// Changes closer than `2 * context` unchanged lines share one hunk. The text
/// after `@@` is the nearest earlier line of the *old* file that starts with a
/// letter, `_` or `$` (Git's default "function name" rule).
pub fn write_hunks(a: &[&[u8]], b: &[&[u8]], changes: &[Change], context: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut func_line: Vec<u8> = Vec::new();
    let mut searched_to: isize = -1;
    let mut first = 0;
    while first < changes.len() {
        let mut last = first;
        while last + 1 < changes.len() {
            let gap = changes[last + 1].start_a - (changes[last].start_a + changes[last].len_a);
            if gap > 2 * context {
                break;
            }
            last += 1;
        }
        let (head, tail) = (&changes[first], &changes[last]);
        let s1 = head.start_a.saturating_sub(context);
        let s2 = head.start_b.saturating_sub(context);
        let e1 = a.len().min(tail.start_a + tail.len_a + context);
        let e2 = b.len().min(tail.start_b + tail.len_b + context);

        // Look upward from the line before the hunk, stopping where the
        // previous hunk's search began; keep the old name if nothing is found.
        let mut line = s1 as isize - 1;
        while line > searched_to && line >= 0 {
            if let Some(name) = function_name(a[line as usize]) {
                func_line = name;
                break;
            }
            line -= 1;
        }
        searched_to = s1 as isize - 1;

        out.extend_from_slice(
            format!("@@ -{} +{} @@", range(s1, e1 - s1), range(s2, e2 - s2)).as_bytes(),
        );
        if !func_line.is_empty() {
            out.push(b' ');
            out.extend_from_slice(&func_line);
        }
        out.push(b'\n');

        let mut pos = s1;
        for change in &changes[first..=last] {
            for line in &a[pos..change.start_a] {
                emit(&mut out, b' ', line);
            }
            for line in &a[change.start_a..change.start_a + change.len_a] {
                emit(&mut out, b'-', line);
            }
            for line in &b[change.start_b..change.start_b + change.len_b] {
                emit(&mut out, b'+', line);
            }
            pos = change.start_a + change.len_a;
        }
        for line in &a[pos..e1] {
            emit(&mut out, b' ', line);
        }
        first = last + 1;
    }
    out
}

/// `start,count` as in a hunk header: a count of 1 is implicit, and an empty
/// range names the line *before* it.
fn range(start: usize, count: usize) -> String {
    let shown = if count == 0 { start } else { start + 1 };
    if count == 1 {
        shown.to_string()
    } else {
        format!("{shown},{count}")
    }
}

fn emit(out: &mut Vec<u8>, prefix: u8, line: &[u8]) {
    out.push(prefix);
    out.extend_from_slice(line);
    if !line.ends_with(b"\n") {
        out.extend_from_slice(b"\n\\ No newline at end of file\n");
    }
}

/// Git's default function-name rule: lines starting with a letter, `_` or `$`,
/// cut to 80 bytes with trailing whitespace removed.
fn function_name(line: &[u8]) -> Option<Vec<u8>> {
    let first = *line.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return None;
    }
    let mut len = line.len().min(80);
    while len > 0 && matches!(line[len - 1], b' ' | b'\t'..=b'\r') {
        len -= 1;
    }
    Some(line[..len].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(a: &str, b: &str, context: usize) -> String {
        String::from_utf8(unified(a.as_bytes(), b.as_bytes(), context)).unwrap()
    }

    /// Replays `changes` on `a` and checks the result is `b`.
    fn applies(a: &[&[u8]], b: &[&[u8]], changes: &[Change]) -> bool {
        let mut out: Vec<&[u8]> = Vec::new();
        let mut pos = 0;
        for c in changes {
            out.extend_from_slice(&a[pos..c.start_a]);
            out.extend_from_slice(&b[c.start_b..c.start_b + c.len_b]);
            pos = c.start_a + c.len_a;
        }
        out.extend_from_slice(&a[pos..]);
        out == b
    }

    /// Tiny deterministic generator so tests need no extra crate.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn identical_inputs_produce_no_hunks() {
        assert_eq!(text("a\nb\n", "a\nb\n", 3), "");
        assert_eq!(text("", "", 3), "");
    }

    #[test]
    fn simple_delete_insert_and_replace() {
        assert_eq!(
            text("a\nb\nc\n", "a\nc\n", 3),
            "@@ -1,3 +1,2 @@\n a\n-b\n c\n"
        );
        assert_eq!(
            text("a\nc\n", "a\nb\nc\n", 3),
            "@@ -1,2 +1,3 @@\n a\n+b\n c\n"
        );
        assert_eq!(
            text("a\nb\nc\n", "a\nX\nc\n", 3),
            "@@ -1,3 +1,3 @@\n a\n-b\n+X\n c\n"
        );
    }

    #[test]
    fn whole_file_added_and_removed() {
        assert_eq!(text("", "x\ny\n", 3), "@@ -0,0 +1,2 @@\n+x\n+y\n");
        assert_eq!(text("x\n", "", 3), "@@ -1 +0,0 @@\n-x\n");
    }

    #[test]
    fn a_missing_final_newline_is_reported() {
        assert_eq!(
            text("a\nb", "a\nb\n", 3),
            "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+b\n"
        );
    }

    #[test]
    fn sliding_changes_settle_on_the_lowest_position() {
        // The inserted "a" could go before or after the existing one.
        assert_eq!(
            text("a\nb\n", "a\na\nb\n", 3),
            "@@ -1,2 +1,3 @@\n a\n+a\n b\n"
        );
    }

    #[test]
    fn nearby_changes_share_a_hunk_and_distant_ones_split() {
        let old: String = (1..=20).map(|i| format!("{i}\n")).collect();
        let near = old
            .replacen("5\n", "five\n", 1)
            .replacen("12\n", "twelve\n", 1);
        assert_eq!(text(&old, &near, 3).matches("@@ -").count(), 1);
        let far = old
            .replacen("2\n", "two\n", 1)
            .replacen("19\n", "nineteen\n", 1);
        assert_eq!(text(&old, &far, 3).matches("@@ -").count(), 2);
    }

    #[test]
    fn hunk_headers_name_the_enclosing_function() {
        let old =
            "fn first() {\n    1;\n}\n\nfn second() {\n    a;\n    b;\n    c;\n    d;\n    e;\n}\n";
        let new = old.replace("    d;\n", "    D;\n");
        let out = text(old, &new, 1);
        assert!(out.starts_with("@@ -8,3 +8,3 @@ fn second() {\n"), "{out}");
    }

    #[test]
    fn the_paper_example_needs_five_edits() {
        let old: Vec<String> = "ABCABBA".chars().map(|c| format!("{c}\n")).collect();
        let new: Vec<String> = "CBABAC".chars().map(|c| format!("{c}\n")).collect();
        let a: Vec<&[u8]> = old.iter().map(|s| s.as_bytes()).collect();
        let b: Vec<&[u8]> = new.iter().map(|s| s.as_bytes()).collect();
        let changes = diff_lines(&a, &b);
        let edits: usize = changes.iter().map(|c| c.len_a + c.len_b).sum();
        assert_eq!(edits, 5);
        assert!(applies(&a, &b, &changes));
    }

    #[test]
    fn random_diffs_always_replay_correctly() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..2000 {
            let alphabet = [2, 3, 6, 20][round % 4];
            let make = |rng: &mut Rng| -> Vec<String> {
                let n = rng.below(40);
                (0..n)
                    .map(|_| format!("line{}\n", rng.below(alphabet)))
                    .collect()
            };
            let (old, new) = (make(&mut rng), make(&mut rng));
            let a: Vec<&[u8]> = old.iter().map(|s| s.as_bytes()).collect();
            let b: Vec<&[u8]> = new.iter().map(|s| s.as_bytes()).collect();
            let changes = diff_lines(&a, &b);
            assert!(
                applies(&a, &b, &changes),
                "round {round}: {old:?} -> {new:?}"
            );
        }
    }

    #[test]
    fn scripts_are_minimal_when_lines_are_mostly_distinct() {
        // The discard step may trade minimality for readability on files full
        // of repeated lines; with a wide alphabet it never triggers.
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for round in 0..500 {
            let make = |rng: &mut Rng| -> Vec<String> {
                let n = rng.below(12);
                (0..n).map(|_| format!("line{}\n", rng.below(40))).collect()
            };
            let (old, new) = (make(&mut rng), make(&mut rng));
            let a: Vec<&[u8]> = old.iter().map(|s| s.as_bytes()).collect();
            let b: Vec<&[u8]> = new.iter().map(|s| s.as_bytes()).collect();
            let edits: usize = diff_lines(&a, &b).iter().map(|c| c.len_a + c.len_b).sum();
            let lcs = lcs_len(&a, &b);
            assert_eq!(
                edits,
                a.len() + b.len() - 2 * lcs,
                "round {round}: {old:?} -> {new:?}"
            );
        }
    }

    /// Textbook dynamic-programming LCS, as an independent oracle.
    fn lcs_len(a: &[&[u8]], b: &[&[u8]]) -> usize {
        let mut table = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in 0..a.len() {
            for j in 0..b.len() {
                table[i + 1][j + 1] = if a[i] == b[j] {
                    table[i][j] + 1
                } else {
                    table[i][j + 1].max(table[i + 1][j])
                };
            }
        }
        table[a.len()][b.len()]
    }
}
