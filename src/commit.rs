//! Commit objects: signatures, messages and the text encoding.
//!
//! A commit body is plain text:
//!
//! ```text
//! tree <40 hex>
//! parent <40 hex>          (zero or more)
//! author Name <email> <unix seconds> <±HHMM>
//! committer Name <email> <unix seconds> <±HHMM>
//!
//! <message>
//! ```

use std::fmt;

use crate::date::Timestamp;
use crate::error::{Error, Result};
use crate::object::ObjectId;

/// A person plus the moment they did something (the author or committer line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    pub email: String,
    pub when: Timestamp,
}

impl Signature {
    /// Parses `Name <email> <seconds> <±HHMM>`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let open = text.find('<')?;
        let close = text.rfind('>')?;
        if close < open {
            return None;
        }
        Some(Self {
            name: text[..open].trim_end().to_owned(),
            email: text[open + 1..close].to_owned(),
            when: Timestamp::parse(&text[close + 1..])?,
        })
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} <{}> {}", self.name, self.email, self.when)
    }
}

/// A decoded commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    pub author: Signature,
    pub committer: Signature,
    /// The full message, normally ending in a newline. Must be UTF-8.
    pub message: String,
}

impl Commit {
    /// Git formats the first paragraph as a single line.
    pub(crate) fn subject(&self) -> String {
        self.message
            .lines()
            .skip_while(|line| line.trim().is_empty())
            .take_while(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Serializes the commit body (without the `commit <size>\0` object header).
    pub fn encode(&self) -> Vec<u8> {
        let mut lines = vec![format!("tree {}", self.tree)];
        for parent in &self.parents {
            lines.push(format!("parent {parent}"));
        }
        lines.push(format!("author {}", self.author));
        lines.push(format!("committer {}", self.committer));

        let mut out = lines.join("\n");
        out.push_str("\n\n");
        out.push_str(&self.message);
        out.into_bytes()
    }

    /// Parses a commit body. Unknown headers (`gpgsig`, `encoding`, ...) and
    /// their continuation lines are skipped.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let text =
            std::str::from_utf8(data).map_err(|_| Error::InvalidCommit("not valid UTF-8"))?;
        // Headers end at the first blank line. Continuation lines of multi-line
        // headers start with a space, so they can never form a blank line.
        let (headers, message) = text
            .split_once("\n\n")
            .unwrap_or((text.trim_end_matches('\n'), ""));

        let mut tree: Option<ObjectId> = None;
        let mut parents: Vec<ObjectId> = Vec::new();
        let mut author = None;
        let mut committer = None;

        for line in headers.lines() {
            if line.starts_with(' ') {
                continue; // continuation of a multi-line header
            }
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "tree" => tree = Some(value.parse()?),
                "parent" => parents.push(value.parse()?),
                "author" => {
                    author = Some(
                        Signature::parse(value).ok_or(Error::InvalidCommit("malformed author"))?,
                    );
                }
                "committer" => {
                    committer = Some(
                        Signature::parse(value)
                            .ok_or(Error::InvalidCommit("malformed committer"))?,
                    );
                }
                _ => {}
            }
        }

        Ok(Self {
            tree: tree.ok_or(Error::InvalidCommit("missing tree"))?,
            parents,
            author: author.ok_or(Error::InvalidCommit("missing author"))?,
            committer: committer.ok_or(Error::InvalidCommit("missing committer"))?,
            message: message.to_owned(),
        })
    }
}

/// Normalizes a message the way `git commit -m` does by default: trailing
/// whitespace is stripped from every line, leading and trailing blank lines are
/// dropped, runs of blank lines collapse to one, and the result ends in `\n`.
///
/// Returns `None` if nothing is left (git aborts on an empty message).
pub fn clean_message(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut pending_blank = false;
    for line in raw.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            pending_blank = !out.is_empty();
            continue;
        }
        if pending_blank {
            out.push('\n');
            pending_blank = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{ObjectKind, hash_object};

    fn sig(name: &str, email: &str, seconds: i64, offset_minutes: i32) -> Signature {
        Signature {
            name: name.to_owned(),
            email: email.to_owned(),
            when: Timestamp {
                seconds,
                offset_minutes,
            },
        }
    }

    fn sample() -> Commit {
        Commit {
            tree: hash_object(ObjectKind::Tree, &[]),
            parents: vec![hash_object(ObjectKind::Blob, b"parent")],
            author: sig("Ada Lovelace", "ada@example.com", 1_700_000_000, 0),
            committer: sig("Grace Hopper", "grace@example.com", 1_700_000_001, -330),
            message: "subject\n\nbody\n".to_owned(),
        }
    }

    #[test]
    fn cleans_messages_like_git() {
        assert_eq!(
            clean_message("  \n\nsubject   \n\n\nbody line  \n\n").as_deref(),
            Some("subject\n\nbody line\n")
        );
        assert_eq!(clean_message("one line").as_deref(), Some("one line\n"));
    }

    #[test]
    fn blank_messages_are_rejected() {
        assert_eq!(clean_message(""), None);
        assert_eq!(clean_message(" \n\t\n  "), None);
    }

    #[test]
    fn encodes_in_git_layout() {
        let commit = Commit {
            parents: vec![],
            ..sample()
        };
        let expected = "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\
                        author Ada Lovelace <ada@example.com> 1700000000 +0000\n\
                        committer Grace Hopper <grace@example.com> 1700000001 -0530\n\
                        \n\
                        subject\n\nbody\n";
        assert_eq!(String::from_utf8(commit.encode()).unwrap(), expected);
    }

    #[test]
    fn parse_round_trips() {
        let commit = sample();
        assert_eq!(Commit::parse(&commit.encode()).unwrap(), commit);
    }

    #[test]
    fn parse_skips_unknown_headers_and_continuation_lines() {
        let text = format!(
            "tree {}\nauthor A <a@x.y> 1 +0000\ncommitter B <b@x.y> 2 +0000\n\
             gpgsig -----BEGIN PGP SIGNATURE-----\n abc\n -----END PGP SIGNATURE-----\n\nmsg\n",
            hash_object(ObjectKind::Tree, &[])
        );
        let commit = Commit::parse(text.as_bytes()).unwrap();
        assert_eq!(commit.message, "msg\n");
        assert_eq!(commit.author.name, "A");
        assert!(commit.parents.is_empty());
    }

    #[test]
    fn parse_rejects_bad_input() {
        let good = String::from_utf8(sample().encode()).unwrap();
        for bad in [
            good.replace("tree ", "oops "),
            good.replace("author ", "writer "),
            good.replace("<ada@example.com>", "ada"),
        ] {
            assert!(Commit::parse(bad.as_bytes()).is_err(), "accepted {bad:?}");
        }
        assert!(Commit::parse(&[0xff, 0xfe]).is_err());
    }
}
