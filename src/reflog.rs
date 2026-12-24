//! Git loose reflogs. File order, including same-tip events, determines selectors.
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::checkout::branch_ref;
use crate::commit::Signature;
use crate::config::Config;
use crate::identity::{self, Role};
use crate::object::ObjectId;
use crate::repo::{LockedWrite, Repository, validate_ref_name};
use crate::{Error, Result};

pub(crate) fn zero() -> ObjectId {
    ObjectId::from_bytes([0; 20])
}

pub(crate) fn path(repo: &Repository, name: &str) -> Result<PathBuf> {
    if name != "HEAD" {
        validate_ref_name(name)?;
    }
    let path = repo.git_dir().join("logs").join(name);
    // A nested branch must never redirect a log write outside the repository.
    for component in path.ancestors().take_while(|p| *p != repo.git_dir()) {
        if component.is_symlink() {
            return Err(Error::InvalidRef(name.into()));
        }
    }
    Ok(path)
}

pub(crate) struct Entry {
    pub(crate) old: ObjectId,
    pub(crate) new: ObjectId,
    pub(crate) message: String,
}

fn parse(line: &str) -> Option<Entry> {
    let (old, rest) = line.strip_suffix('\n')?.split_once(' ')?;
    let (new, rest) = rest.split_once(' ')?;
    let (who, message) = rest.split_once('\t').unwrap_or((rest, ""));
    let (_, date) = who.rsplit_once("> ")?;
    if date.split_whitespace().count() != 2 {
        return None;
    }
    Signature::parse(who)?;
    Some(Entry {
        old: old.parse().ok()?,
        new: new.parse().ok()?,
        message: message.to_owned(),
    })
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::at(path)(e)),
    };
    Ok(bytes)
}

pub(crate) fn entries<'a>(
    path: &'a Path,
    bytes: &'a [u8],
) -> impl Iterator<Item = Result<Entry>> + 'a {
    bytes
        .split_inclusive(|b| *b == b'\n')
        .enumerate()
        .map(move |(i, line)| {
            parse(&String::from_utf8_lossy(line))
                .ok_or_else(|| Error::InvalidReflog(path.into(), i + 1))
        })
}

// Keep the original bytes, even if an older entry has a non-UTF-8 message.
fn validated_bytes(path: &Path) -> Result<Vec<u8>> {
    let bytes = read(path)?;
    for entry in entries(path, &bytes) {
        entry?;
    }
    Ok(bytes)
}

fn history(repo: &Repository, name: &str) -> Result<Vec<Entry>> {
    let full =
        if name == "refs/stash" || (name == "stash" && repo.resolve_ref("refs/stash")?.is_some()) {
            "refs/stash".to_owned()
        } else if name == "HEAD" {
            repo.head_commit()?.ok_or(Error::NoCommits)?;
            name.to_owned()
        } else {
            let full = branch_ref(name.strip_prefix("refs/heads/").unwrap_or(name))?;
            repo.resolve_ref(&full)?
                .ok_or_else(|| Error::NoSuchBranch(name.into()))?;
            full
        };
    let file = path(repo, &full)?;
    entries(&file, &read(&file)?).collect()
}

pub(crate) fn resolve(repo: &Repository, spec: &str) -> Result<ObjectId> {
    let invalid = || Error::UnknownRevision(spec.into());
    let (name, number) = spec
        .strip_suffix('}')
        .and_then(|s| s.split_once("@{"))
        .ok_or_else(invalid)?;
    if name.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let n = number.parse::<usize>().map_err(|_| invalid())?;
    let data = history(repo, name)?;
    if data.is_empty() {
        return Err(Error::NoReflog(name.into()));
    }
    if let Some(entry) = data.iter().rev().nth(n) {
        // Git writes a deletion followed by a creation when renaming HEAD's branch.
        return Ok(if entry.new == zero() {
            entry.old
        } else {
            entry.new
        });
    }
    let count = data.len();
    if n == count
        && let Some(first) = data.first()
        && first.old != zero()
    {
        return Ok(first.old);
    }
    Err(Error::ReflogRange(name.into(), count))
}

pub(crate) fn show(repo: &Repository, args: &[String], limit: Option<usize>) -> Result<()> {
    let name = match args {
        [] => "HEAD",
        [s] if s == "show" => "HEAD",
        [s] => s,
        [cmd, s] if cmd == "show" => s,
        _ => return Err(Error::Usage("reflog [show] [-n <count>] [<ref>]")),
    };
    let data = history(repo, name)?;
    for (n, e) in data
        .iter()
        .rev()
        .enumerate()
        .filter(|(_, e)| e.new != zero())
        .take(limit.unwrap_or(usize::MAX))
    {
        println!("{} {name}@{{{n}}}: {}", e.new.short(), e.message);
    }
    Ok(())
}

pub(crate) fn action(
    repo: &Repository,
    old: Option<ObjectId>,
    new: ObjectId,
    message: &str,
) -> Result<String> {
    let who = identity::for_recovery(Role::Committer, &Config::load(repo.git_dir())?)?;
    let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(format!(
        "{} {new} {who}\t{message}\n",
        old.unwrap_or_else(zero)
    ))
}

pub(crate) fn append(repo: &Repository, name: &str, record: &str) -> Result<LockedWrite> {
    let path = path(repo, name)?;
    LockedWrite::prepare_with(&path, |file| {
        file.write_all(&validated_bytes(&path)?)
            .and_then(|_| file.write_all(record.as_bytes()))
            .map_err(Error::at(&path))
    })
}

pub(crate) fn move_log(
    repo: &Repository,
    old: &str,
    new: &str,
    record: &str,
) -> Result<LockedWrite> {
    let mut bytes = validated_bytes(&path(repo, old)?)?;
    bytes.extend_from_slice(record.as_bytes());
    LockedWrite::prepare(&path(repo, new)?, &bytes)
}
