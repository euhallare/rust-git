//! Who is committing: author and committer identity from the environment and config.

use crate::commit::Signature;
use crate::config::Config;
use crate::date::Timestamp;
use crate::error::{Error, Result};

/// Which signature is being built.
#[derive(Debug, Clone, Copy)]
pub enum Role {
    Author,
    Committer,
}

impl Role {
    fn env_prefix(self) -> &'static str {
        match self {
            Self::Author => "GIT_AUTHOR",
            Self::Committer => "GIT_COMMITTER",
        }
    }
}

/// Builds a signature for `role`.
///
/// Name and email come from `GIT_<ROLE>_NAME` / `_EMAIL`, falling back to
/// `user.name` / `user.email` in the config. The date comes from
/// `GIT_<ROLE>_DATE` (raw `<seconds> <±HHMM>` form) or defaults to now.
pub fn resolve(role: Role, config: &Config) -> Result<Signature> {
    let prefix = role.env_prefix();

    let name = env_non_empty(&format!("{prefix}_NAME"))
        .or_else(|| config.get("user.name").map(str::to_owned))
        .map(|n| sanitize(&n))
        .filter(|n| !n.is_empty());
    let email = env_non_empty(&format!("{prefix}_EMAIL"))
        .or_else(|| config.get("user.email").map(str::to_owned))
        .map(|e| sanitize(&e))
        .filter(|e| !e.is_empty());
    let (Some(name), Some(email)) = (name, email) else {
        return Err(Error::MissingIdentity);
    };

    let when = match env_non_empty(&format!("{prefix}_DATE")) {
        Some(raw) => Timestamp::parse(&raw).ok_or(Error::InvalidDate(raw))?,
        None => Timestamp::now()?,
    };

    Ok(Signature { name, email, when })
}

/// Local recovery records can be created before the user configures Git.
pub(crate) fn for_recovery(role: Role, config: &Config) -> Result<Signature> {
    match resolve(role, config) {
        Err(Error::MissingIdentity) => Ok(Signature {
            name: "mini-git".into(),
            email: "mini-git@localhost".into(),
            when: Timestamp::now()?,
        }),
        result => result,
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

/// Removes characters that would break the `Name <email>` line.
fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '<' | '>' | '\n'))
        .collect::<String>()
        .trim()
        .to_owned()
}
