//! A tiny reader for Git's INI-style config files.
//!
//! Supports `[section]` and `[section "subsection"]` headers, `key = value`
//! lines, `#`/`;` comment lines and double-quoted values. Inline comments,
//! escapes, includes and multi-line values are not supported.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Config entries in load order; later entries override earlier ones.
#[derive(Debug, Default)]
pub struct Config {
    entries: Vec<(String, String)>,
}

impl Config {
    /// Loads the global config, then the repository's, so the repository wins.
    ///
    /// The global file is `$GIT_CONFIG_GLOBAL` if set, else `~/.gitconfig`.
    /// Missing files are treated as empty.
    pub fn load(git_dir: &Path) -> Result<Self> {
        let global = match global_path() {
            Some(path) => read_optional(&path)?,
            None => String::new(),
        };
        let local = read_optional(&git_dir.join("config"))?;
        Ok(Self::from_texts(&[global.as_str(), local.as_str()]))
    }

    pub(crate) fn local(git_dir: &Path) -> Result<Self> {
        let text = read_optional(&git_dir.join("config"))?;
        Ok(Self::from_texts(&[&text]))
    }

    fn from_texts(texts: &[&str]) -> Self {
        let mut entries = Vec::new();
        for text in texts {
            parse_into(text, &mut entries);
        }
        Self { entries }
    }

    /// Looks up a key such as `user.name`.
    ///
    /// The section and the key name are case-insensitive; a subsection (the
    /// middle part of `remote.Origin.url`) is case-sensitive, like in Git.
    pub fn get(&self, key: &str) -> Option<&str> {
        let key = normalize_key(key);
        self.entries
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Lowercases the first and last dot-separated parts of `key`, leaving any
/// subsection in between untouched. This matches how `parse_into` stores keys.
fn normalize_key(key: &str) -> String {
    match (key.find('.'), key.rfind('.')) {
        (Some(first), Some(last)) if first < last => format!(
            "{}{}{}",
            key[..first].to_lowercase(),
            &key[first..=last],
            key[last + 1..].to_lowercase()
        ),
        _ => key.to_lowercase(),
    }
}

fn global_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return Some(PathBuf::from(path));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".gitconfig"))
}

fn read_optional(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(Error::at(path)(e)),
    }
}

fn parse_into(text: &str, entries: &mut Vec<(String, String)>) {
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            section = parse_section(header.split_once(']').map_or(header, |(name, _)| name));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue; // a bare key (boolean true) is not needed by anything here
        };
        if section.is_empty() {
            continue;
        }
        entries.push((
            format!("{section}.{}", key.trim().to_lowercase()),
            unquote(value.trim()).to_owned(),
        ));
    }
}

/// `remote "origin"` becomes `remote.origin`; `User` becomes `user`.
fn parse_section(header: &str) -> String {
    match header.split_once(char::is_whitespace) {
        Some((name, sub)) => format!("{}.{}", name.to_lowercase(), sub.trim().trim_matches('"')),
        None => header.trim().to_lowercase(),
    }
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sections_keys_and_quotes() {
        let config = Config::from_texts(&[
            "[User]\n\tName = Ada\n\temail = \"ada@x.y\"\n[remote \"origin\"]\n\turl = u\n",
        ]);
        assert_eq!(config.get("user.name"), Some("Ada"));
        assert_eq!(config.get("user.email"), Some("ada@x.y"));
        assert_eq!(config.get("remote.origin.url"), Some("u"));
        assert_eq!(config.get("user.missing"), None);
    }

    #[test]
    fn lookups_ignore_case_except_in_subsections() {
        let config =
            Config::from_texts(&["[remote \"Origin\"]\n\tURL = u\n[User]\n\tName = Ada\n"]);
        assert_eq!(config.get("User.NAME"), Some("Ada"));
        assert_eq!(config.get("REMOTE.Origin.Url"), Some("u"));
        assert_eq!(config.get("remote.origin.url"), None);
    }

    #[test]
    fn later_text_overrides_earlier_text() {
        let config = Config::from_texts(&["[user]\nname = Global\n", "[user]\nname = Local\n"]);
        assert_eq!(config.get("user.name"), Some("Local"));
    }

    #[test]
    fn skips_comments_and_bare_keys() {
        let config = Config::from_texts(&["# c\n; c\n[user]\nflag\nname = X\n"]);
        assert_eq!(config.get("user.flag"), None);
        assert_eq!(config.get("user.name"), Some("X"));
    }
}
