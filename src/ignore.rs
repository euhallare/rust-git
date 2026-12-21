//! `.gitignore` support: pattern parsing and matching.
//!
//! Supported: `#` comments, `!` negation, `\` escapes, trailing-`/`
//! (directories only), anchoring (a `/` at the start or in the middle),
//! `*`, `?`, `[...]` classes (ranges and `!`/`^` negation) and `**` as a whole
//! path segment. Not supported: POSIX classes such as `[[:alpha:]]`,
//! `core.excludesFile` and the global ignore file.
//!
//! Matching follows Git's precedence: patterns in a deeper `.gitignore` beat
//! shallower ones, `.git/info/exclude` is the weakest source, and within one
//! file the *last* matching pattern wins.

use std::fs;
use std::io;
use std::path::Path;

use crate::error::{Error, Result};
use crate::repo::Repository;

/// One parsed line of an ignore file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    /// The pattern split on `/`; a `**` segment is kept as `**`.
    segments: Vec<Vec<u8>>,
    negated: bool,
    dir_only: bool,
    /// Contains a `/`, so it is matched against the whole path below the
    /// ignore file's directory instead of just the file name.
    anchored: bool,
}

impl Pattern {
    /// Parses one line; `None` for blank lines and comments.
    pub fn parse(line: &[u8]) -> Option<Self> {
        // Trailing spaces are dropped unless escaped with a backslash.
        let mut line = line;
        while let [rest @ .., b' '] = line {
            if rest.last() == Some(&b'\\') {
                break;
            }
            line = rest;
        }
        if line.is_empty() || line[0] == b'#' {
            return None;
        }
        let (negated, line) = match line {
            [b'!', rest @ ..] => (true, rest),
            _ => (false, line),
        };
        let (dir_only, line) = match line {
            [rest @ .., b'/'] => (true, rest),
            _ => (false, line),
        };
        if line.is_empty() {
            return None;
        }
        let anchored = line.contains(&b'/');
        let line = line.strip_prefix(b"/").unwrap_or(line);
        Some(Self {
            segments: line.split(|&b| b == b'/').map(<[u8]>::to_vec).collect(),
            negated,
            dir_only,
            anchored,
        })
    }

    /// Does this pattern match `rel` (a `/`-separated path below the ignore
    /// file's directory)?
    fn matches(&self, rel: &[u8], is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        if self.anchored {
            let parts: Vec<&[u8]> = rel.split(|&b| b == b'/').collect();
            match_segments(&self.segments, &parts)
        } else {
            let name = rel.rsplit(|&b| b == b'/').next().unwrap_or(rel);
            fnmatch(&self.segments[0], name)
        }
    }
}

/// Matches pattern segments against path segments. A `**` segment matches any
/// number of directories (zero or more), except as the last segment, where it
/// matches everything *inside* (one or more).
fn match_segments(pats: &[Vec<u8>], path: &[&[u8]]) -> bool {
    let Some((first, rest)) = pats.split_first() else {
        return path.is_empty();
    };
    if first == b"**" {
        if rest.is_empty() {
            return !path.is_empty();
        }
        return (0..=path.len()).any(|skip| match_segments(rest, &path[skip..]));
    }
    match path.split_first() {
        Some((name, tail)) => fnmatch(first, name) && match_segments(rest, tail),
        None => false,
    }
}

/// Shell-style match of one path component (it never contains `/`).
///
/// Iterative with a single backtrack point for the most recent `*`, so it is
/// O(pattern x text) in the worst case and cannot blow the stack.
fn fnmatch(pat: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None; // (pattern after '*', text position)
    while p < pat.len() || t < text.len() {
        if p < pat.len() && pat[p] == b'*' {
            star = Some((p + 1, t));
            p += 1;
            continue;
        }
        if p < pat.len() && t < text.len() {
            let (ok, used) = match_atom(&pat[p..], text[t]);
            if ok {
                p += used;
                t += 1;
                continue;
            }
        }
        match star {
            Some((after, at)) if at < text.len() => {
                star = Some((after, at + 1)); // let the '*' swallow one more byte
                p = after;
                t = at + 1;
            }
            _ => return false,
        }
    }
    true
}

/// Matches one non-`*` pattern atom against `byte`; returns whether it matched
/// and how many pattern bytes the atom used.
fn match_atom(pat: &[u8], byte: u8) -> (bool, usize) {
    match pat {
        [b'?', ..] => (true, 1),
        [b'\\', escaped, ..] => (*escaped == byte, 2),
        [b'[', ..] => match_class(pat, byte).unwrap_or((byte == b'[', 1)),
        [literal, ..] => (*literal == byte, 1),
        [] => (false, 0),
    }
}

/// Matches `[...]`. `None` if the bracket is never closed (then `[` is literal).
fn match_class(pat: &[u8], byte: u8) -> Option<(bool, usize)> {
    let mut i = 1;
    let negate = matches!(pat.get(i), Some(b'!' | b'^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let &c = pat.get(i)?;
        if c == b']' && !first {
            return Some((matched != negate, i + 1));
        }
        first = false;
        if pat.get(i + 1) == Some(&b'-') && pat.get(i + 2).is_some_and(|&hi| hi != b']') {
            matched |= (c..=pat[i + 2]).contains(&byte);
            i += 3;
        } else {
            matched |= c == byte;
            i += 1;
        }
    }
}

/// The patterns of one ignore file and the directory they apply below.
struct Layer {
    /// Directory of the ignore file relative to the work tree (empty = root).
    base: Vec<u8>,
    patterns: Vec<Pattern>,
}

/// A stack of ignore files, from `.git/info/exclude` up to the deepest
/// `.gitignore` of the directory currently being walked.
pub struct Ignore {
    layers: Vec<Layer>,
}

impl Ignore {
    /// Starts with `.git/info/exclude` (if any).
    pub fn new(repo: &Repository) -> Result<Self> {
        let patterns = read_patterns(&repo.git_dir().join("info").join("exclude"))?;
        Ok(Self {
            layers: vec![Layer {
                base: Vec::new(),
                patterns,
            }],
        })
    }

    /// Loads `abs_dir/.gitignore` (whose directory is `rel` below the work
    /// tree) and pushes it. Returns whether a layer was pushed, so the caller
    /// knows whether to [`pop`](Self::pop) when leaving the directory.
    pub fn push_dir(&mut self, abs_dir: &Path, rel: &[u8]) -> Result<bool> {
        let patterns = read_patterns(&abs_dir.join(".gitignore"))?;
        if patterns.is_empty() {
            return Ok(false);
        }
        self.layers.push(Layer {
            base: rel.to_vec(),
            patterns,
        });
        Ok(true)
    }

    /// Removes the layer added by the matching [`push_dir`](Self::push_dir).
    pub fn pop(&mut self) {
        self.layers.pop();
    }

    /// Is the work-tree-relative path `rel` ignored?
    ///
    /// Only the path itself is tested; callers skip ignored directories instead
    /// of descending, which is how "a file can't be re-included if its parent
    /// directory is excluded" falls out naturally.
    pub fn is_ignored(&self, rel: &[u8], is_dir: bool) -> bool {
        for layer in self.layers.iter().rev() {
            let below = if layer.base.is_empty() {
                Some(rel)
            } else {
                rel.strip_prefix(layer.base.as_slice())
                    .and_then(|r| r.strip_prefix(b"/"))
            };
            let Some(below) = below else { continue };
            if let Some(pattern) = layer
                .patterns
                .iter()
                .rev()
                .find(|p| p.matches(below, is_dir))
            {
                return !pattern.negated;
            }
        }
        false
    }
}

fn read_patterns(path: &Path) -> Result<Vec<Pattern>> {
    match fs::read(path) {
        Ok(data) => Ok(data
            .split(|&b| b == b'\n')
            .filter_map(Pattern::parse)
            .collect()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::IsADirectory
            ) =>
        {
            Ok(Vec::new())
        }
        Err(e) => Err(Error::at(path)(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One-pattern check of a (non-negated) pattern against a path.
    fn hits(pattern: &str, path: &str, is_dir: bool) -> bool {
        Pattern::parse(pattern.as_bytes())
            .unwrap()
            .matches(path.as_bytes(), is_dir)
    }

    #[test]
    fn unanchored_patterns_match_names_at_any_depth() {
        assert!(hits("*.log", "a.log", false));
        assert!(hits("*.log", "x/y/a.log", false));
        assert!(!hits("*.log", "a.logx", false));
        assert!(hits("target", "crates/x/target", true));
    }

    #[test]
    fn slashes_anchor_a_pattern() {
        assert!(hits("/build", "build", true));
        assert!(!hits("/build", "src/build", true));
        assert!(hits("doc/*.txt", "doc/a.txt", false));
        assert!(!hits("doc/*.txt", "x/doc/a.txt", false));
        assert!(!hits("doc/*.txt", "doc/sub/a.txt", false));
    }

    #[test]
    fn trailing_slash_means_directories_only() {
        assert!(hits("cache/", "cache", true));
        assert!(!hits("cache/", "cache", false));
    }

    #[test]
    fn double_star_segments() {
        assert!(hits("**/foo", "foo", false));
        assert!(hits("**/foo", "a/b/foo", false));
        assert!(hits("a/**/b", "a/b", false));
        assert!(hits("a/**/b", "a/x/y/b", false));
        assert!(!hits("a/**/b", "a/x/c", false));
        assert!(hits("abc/**", "abc/x", false));
        assert!(hits("abc/**", "abc/x/y", false));
        assert!(!hits("abc/**", "abc", true));
    }

    #[test]
    fn wildcards_and_classes() {
        assert!(hits("f?o", "foo", false));
        assert!(!hits("f?o", "fo", false));
        assert!(hits("[abc].txt", "b.txt", false));
        assert!(!hits("[!abc].txt", "b.txt", false));
        assert!(hits("[a-c]x", "bx", false));
        assert!(hits("[]]x", "]x", false));
        assert!(hits("a[", "a[", false)); // unclosed bracket is literal
        assert!(hits("a*b*c", "aXXbYYc", false));
        assert!(!hits("a*b*c", "aXXbYY", false));
        assert!(hits("*", "anything", false));
    }

    #[test]
    fn escapes_and_special_first_characters() {
        assert!(hits(r"\#file", "#file", false));
        assert!(hits(r"\!file", "!file", false));
        assert!(hits(r"a\ ", "a ", false)); // escaped trailing space is kept
        assert!(hits("a  ", "a", false)); // unescaped trailing spaces are not
        assert_eq!(Pattern::parse(b"# comment"), None);
        assert_eq!(Pattern::parse(b""), None);
        assert_eq!(Pattern::parse(b"   "), None);
        assert!(Pattern::parse(b"!keep").unwrap().negated);
    }

    #[test]
    fn last_match_and_deeper_files_win() {
        let mut ignore = Ignore { layers: vec![] };
        let layer = |base: &str, text: &str| Layer {
            base: base.as_bytes().to_vec(),
            patterns: text
                .lines()
                .filter_map(|l| Pattern::parse(l.as_bytes()))
                .collect(),
        };
        ignore.layers.push(layer("", "*.log\n!keep.log\n"));
        assert!(ignore.is_ignored(b"a.log", false));
        assert!(!ignore.is_ignored(b"keep.log", false));
        assert!(!ignore.is_ignored(b"a.txt", false));

        // A deeper file overrides the root one, and only applies below itself.
        ignore.layers.push(layer("sub", "!*.log\nlocal\n"));
        assert!(!ignore.is_ignored(b"sub/a.log", false));
        assert!(ignore.is_ignored(b"a.log", false));
        assert!(ignore.is_ignored(b"sub/x/local", false));
        assert!(!ignore.is_ignored(b"other/local", false));
        assert!(!ignore.is_ignored(b"subway/a.log.txt", false));
    }
}
