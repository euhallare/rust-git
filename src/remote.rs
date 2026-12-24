//! Local and SSH remotes share checkout, validation and tracking updates.
mod protocol;
mod ssh;
use crate::{
    Error, Result, checkout,
    config::Config,
    graph, history,
    object::ObjectId,
    repo::{Head, LockedWrite, RefUpdate, Repository, validate_ref_name, write_locked},
};
use ssh::{Service, Session};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const HEADS: &str = "refs/heads/";
const FETCH: &str = "+refs/heads/*:refs/remotes/origin/*";

struct Local {
    repo: Repository,
    bare: bool,
}

enum Transport {
    Local(Local),
    Ssh(Box<Session>),
}

struct Remote {
    transport: Transport,
    path: PathBuf,
    tracking: String,
}

impl Remote {
    fn open(path: &Path, tracking: String, service: Service) -> Result<Self> {
        let raw = path
            .to_str()
            .ok_or(Error::Remote("expected a UTF-8 local path"))?;
        if raw.starts_with("ssh://") {
            return Ok(Self {
                transport: Transport::Ssh(Box::new(Session::open(raw, service)?)),
                path: path.to_owned(),
                tracking,
            });
        }
        if raw.is_empty()
            || raw.contains(['\n', '\r'])
            || raw.split('/').next().is_some_and(|s| s.contains(':'))
        {
            return Err(Error::Remote("expected a local filesystem path"));
        }
        let path = fs::canonicalize(path).map_err(Error::at(path))?;
        if path.to_str().is_none_or(|s| s.contains(['\n', '\r'])) {
            return Err(Error::Remote("unsupported characters in repository path"));
        }
        let (repo, bare) = Repository::open_local(&path)?;
        repo.head()?;
        Ok(Self {
            transport: Transport::Local(Local { repo, bare }),
            path,
            tracking,
        })
    }

    fn configured(
        local: &Repository,
        name: &str,
        config: &Config,
        service: Service,
    ) -> Result<Self> {
        if name.contains('/') || name.is_empty() {
            return Err(Error::Remote("invalid remote name"));
        }
        let prefix = format!("refs/remotes/{name}/");
        validate_ref_name(&format!("{prefix}x"))?;
        let url = config
            .get(&format!("remote.{name}.url"))
            .ok_or(Error::Remote("unknown remote"))?;
        let mapping = config
            .get(&format!("remote.{name}.fetch"))
            .ok_or(Error::Remote("missing fetch mapping"))?;
        let target = mapping
            .strip_prefix("+refs/heads/*:")
            .and_then(|v| v.strip_suffix('*'))
            .filter(|v| v.starts_with(&prefix) && v.ends_with('/'))
            .ok_or(Error::Remote(
                "expected a branch wildcard mapping into this remote's tracking refs",
            ))?;
        validate_ref_name(&format!("{target}x"))?;
        if url.starts_with("ssh://") {
            return Self::open(Path::new(url), target.to_owned(), service);
        }
        if url.is_empty() || url.split('/').next().is_some_and(|s| s.contains(':')) {
            return Err(Error::Remote("expected a local filesystem path"));
        }
        Self::open(&local.work_tree().join(url), target.to_owned(), service)
    }

    fn branches(&self) -> Result<Vec<(String, ObjectId)>> {
        let local = match &self.transport {
            Transport::Ssh(session) => {
                return Ok(session
                    .ad
                    .refs
                    .iter()
                    .filter_map(|(name, id)| Some((name.strip_prefix(HEADS)?.to_owned(), *id)))
                    .collect());
            }
            Transport::Local(local) => local,
        };
        let branches = crate::branch::list(&local.repo)?;
        for (name, id) in &branches {
            checkout::branch_ref(name)?;
            local.repo.read_commit(id)?;
        }
        Ok(branches)
    }

    fn download(
        &mut self,
        local: &Repository,
        branches: &[(String, ObjectId)],
        extra: impl IntoIterator<Item = ObjectId>,
    ) -> Result<()> {
        let roots = branches.iter().map(|(_, id)| *id).chain(extra);
        match &mut self.transport {
            Transport::Local(source) => transfer(&source.repo, local, roots),
            Transport::Ssh(session) => {
                let roots: Vec<_> = roots.collect();
                session.download(local, &roots)?;
                graph::reachable(local, roots)?;
                for (_, id) in branches {
                    local.read_commit(id)?;
                }
                Ok(())
            }
        }
    }
}

// Validate even existing objects, so a damaged receiver cannot publish a
// new tip over an unreadable dependency. Unreachable objects are harmless
// if a later read or ref lock fails.
fn transfer(
    from: &Repository,
    to: &Repository,
    roots: impl IntoIterator<Item = ObjectId>,
) -> Result<()> {
    let ids = graph::reachable(from, roots)?;
    let mut missing = Vec::new();
    for id in ids {
        to.check_object_path(&id)?;
        match to.read_object(&id) {
            Ok(_) => {}
            Err(Error::ObjectNotFound(_)) => missing.push(id),
            Err(e) => return Err(e),
        }
    }
    for id in missing {
        let obj = from.read_object(&id)?;
        to.write_object(obj.kind, &obj.content)?;
    }
    Ok(())
}

fn reserve(
    repo: &Repository,
    name: &str,
    old: Option<ObjectId>,
    new: ObjectId,
) -> Result<LockedWrite> {
    let path = repo.ref_path(name)?;
    if old.is_none() {
        crate::refs::Packed::read(repo)?.check_name(name)?;
    }
    let lock = LockedWrite::prepare(&path, format!("{new}\n").as_bytes())?;
    if repo.resolve_ref(name)? != old {
        return Err(Error::Remote("ref changed during transfer"));
    }
    Ok(lock)
}

pub(crate) fn fetch(local: &Repository, name: &str) -> Result<()> {
    let config = Config::local(local.git_dir())?;
    let mut remote = Remote::configured(local, name, &config, Service::Upload)?;
    let upstream = crate::branch::current(local)?.and_then(|branch| {
        let key = format!("branch.{branch}");
        if config.get(&format!("{key}.remote")) == Some(name) {
            config.get(&format!("{key}.merge"))
        } else {
            None
        }
    });
    let upstream = upstream.and_then(|s| s.strip_prefix(HEADS));
    let mut branches = remote.branches()?;
    branches.sort_by_key(|(branch, _)| upstream != Some(branch));
    let url = remote.path.to_string_lossy();
    let display = url.strip_suffix(".git").unwrap_or(&url);
    let mut updates = Vec::new();
    let mut records = String::new();
    for (branch, id) in &branches {
        let tracking = format!("{}{branch}", remote.tracking);
        let old = local.resolve_ref(&tracking)?;
        if old != Some(*id) {
            updates.push((tracking, old, *id));
        }
        let flag = if upstream == Some(branch) {
            ""
        } else {
            "not-for-merge"
        };
        records.push_str(&format!("{id}\t{flag}\tbranch '{branch}' of {display}\n"));
    }
    let fetch_head = LockedWrite::prepare(&local.git_dir().join("FETCH_HEAD"), records.as_bytes())?;
    remote.download(local, &branches, [])?;
    let mut writes = Vec::new();
    for (tracking, old, id) in updates {
        writes.push(reserve(local, &tracking, old, id)?);
    }
    writes.push(fetch_head);
    RefUpdate(writes).commit()
}

fn ensure_pushable(remote: &Local, branch: &str, full: &str) -> Result<()> {
    if !remote.bare && remote.repo.head()? == Head::Branch(full.to_owned()) {
        return Err(Error::BranchCheckedOut(branch.to_owned()));
    }
    if remote.repo.git_dir().join("worktrees").exists() {
        return Err(Error::Unsupported(
            "push to a repository with linked worktrees",
        ));
    }
    Ok(())
}

pub(crate) fn push(local: &Repository, name: &str, branch: &str) -> Result<()> {
    let full = checkout::branch_ref(branch)?;
    let tip = local
        .resolve_ref(&full)?
        .ok_or_else(|| Error::NoSuchBranch(branch.to_owned()))?;
    local.read_commit(&tip)?;
    let config = Config::local(local.git_dir())?;
    if config.get(&format!("remote.{name}.pushurl")).is_some() {
        return Err(Error::Unsupported("separate push URLs"));
    }
    let mut remote = Remote::configured(local, name, &config, Service::Receive)?;
    let old = match &remote.transport {
        Transport::Local(dest) => {
            ensure_pushable(dest, branch, &full)?;
            dest.repo.resolve_ref(&full)?
        }
        Transport::Ssh(session) => session.ad.refs.get(&full).copied(),
    };
    if let Some(id) = old {
        local.read_commit(&id).map_err(|e| match e {
            Error::ObjectNotFound(_) => {
                Error::Remote("non-fast-forward push rejected; fetch first")
            }
            other => other,
        })?;
        if !history::is_ancestor(local, &id, &tip)? {
            return Err(Error::Remote("non-fast-forward push rejected"));
        }
    }
    let tracking = format!("{}{branch}", remote.tracking);
    let previous = local.resolve_ref(&tracking)?;
    match &mut remote.transport {
        Transport::Ssh(session) => session.push(local, &full, old, tip)?,
        Transport::Local(remote) => {
            transfer(local, &remote.repo, [tip])?;
            let lock = reserve(&remote.repo, &full, old, tip)?;
            // Hold HEAD stable while checking the worktree and publishing the tip.
            let _head = if remote.bare {
                None
            } else {
                Some(LockedWrite::prepare(
                    &remote.repo.git_dir().join("HEAD"),
                    &[],
                )?)
            };
            ensure_pushable(remote, branch, &full)?;
            if old != Some(tip) {
                lock.commit()?;
            }
        }
    }
    if previous != Some(tip) {
        reserve(local, &tracking, previous, tip)
            .and_then(LockedWrite::commit)
            .map_err(|e| Error::Tracking(Box::new(e)))?;
    }
    Ok(())
}

fn populate(remote: &mut Remote, root: &Path) -> Result<()> {
    let (local, _) = Repository::init(root)?;
    let branches = remote.branches()?;
    let (tags, head) = match &remote.transport {
        Transport::Local(source) => (source.repo.list_refs("refs/tags")?, source.repo.head()?),
        Transport::Ssh(session) => (
            session
                .ad
                .refs
                .iter()
                .filter(|(name, _)| name.starts_with("refs/tags/"))
                .map(|(name, id)| (name.clone(), *id))
                .collect(),
            session.ad.head(),
        ),
    };
    let mut config = fs::read_to_string(local.git_dir().join("config")).map_err(Error::at(root))?;
    let url = remote
        .path
        .to_str()
        .ok_or(Error::Remote("non-UTF-8 source path"))?;
    if url.contains(['"', '\\', '\r', '\n']) {
        return Err(Error::Remote("unsupported characters in repository path"));
    }
    config.push_str(&format!(
        "[remote \"origin\"]\n\turl = \"{url}\"\n\tfetch = {FETCH}\n"
    ));
    let target = match &head {
        Head::Detached(id) => Some(*id),
        Head::Branch(full) => {
            let name = full
                .strip_prefix(HEADS)
                .ok_or(Error::Remote("HEAD must name a local branch"))?;
            checkout::branch_ref(name)?;
            if name.contains(['"', ']']) {
                return Err(Error::Remote("unsupported characters in default branch"));
            }
            config.push_str(&format!(
                "[branch \"{name}\"]\n\tremote = origin\n\tmerge = \"{full}\"\n"
            ));
            branches.iter().find(|(b, _)| b == name).map(|(_, id)| *id)
        }
    };
    remote.download(
        &local,
        &branches,
        tags.iter().map(|(_, id)| *id).chain(target),
    )?;
    for (name, id) in branches {
        local.update_ref(&format!("{}{name}", remote.tracking), &id)?;
    }
    for (name, id) in tags {
        local.update_ref(&name, &id)?;
    }
    if let Some(id) = target {
        // The initial branch is still unborn so the checkout starts empty.
        checkout::update_tree(&local, id)?;
        if let Head::Branch(full) = &head {
            local.update_ref(full, &id)?;
            let symbolic = format!("ref: {}{}\n", remote.tracking, &full[HEADS.len()..]);
            write_locked(
                &local.git_dir().join("refs/remotes/origin/HEAD"),
                symbolic.as_bytes(),
            )?;
        }
    }
    checkout::prepare_head(&local, &head)?.commit()?;
    write_locked(&local.git_dir().join("config"), config.as_bytes())
}

pub(crate) fn clone(source: &Path, directory: &Path) -> Result<()> {
    let mut remote = Remote::open(source, "refs/remotes/origin/".into(), Service::Upload)?;
    let created = match fs::symlink_metadata(directory) {
        Ok(meta) => {
            if !meta.is_dir()
                || fs::read_dir(directory)
                    .map_err(Error::at(directory))?
                    .next()
                    .is_some()
            {
                return Err(Error::Remote(
                    "clone destination must be absent or an empty directory",
                ));
            }
            false
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(directory).map_err(Error::at(directory))?;
            true
        }
        Err(e) => return Err(Error::at(directory)(e)),
    };
    let result = stage_clone(&mut remote, directory);
    if created && result.is_err() {
        let _ = fs::remove_dir(directory);
    }
    result
}

// Keep the checkout private until it is complete. Preserve an existing
// empty directory (including its permissions and any open handles).
fn stage_clone(remote: &mut Remote, directory: &Path) -> Result<()> {
    let stage = tempfile::Builder::new()
        .prefix(".mini-clone-")
        .tempdir_in(directory)
        .map_err(Error::at(directory))?;
    populate(remote, stage.path())?;
    let mut entries = fs::read_dir(stage.path())
        .map_err(Error::at(directory))?
        .collect::<io::Result<Vec<_>>>()
        .map_err(Error::at(directory))?;
    entries.sort_by_key(|e| e.file_name() == ".git");
    for (i, entry) in entries.iter().enumerate() {
        let dest = directory.join(entry.file_name());
        let result = match fs::symlink_metadata(&dest) {
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(entry.path(), &dest),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            for done in &entries[..i] {
                let _ = fs::rename(directory.join(done.file_name()), done.path());
            }
            return Err(Error::at(&dest)(e));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_snapshot_cannot_replace_a_concurrent_ref_update() {
        let root = tempfile::tempdir().unwrap();
        let (repo, _) = Repository::init(root.path()).unwrap();
        let name = "refs/remotes/origin/main";
        let observed = ObjectId::from_bytes([1; 20]);
        let concurrent = ObjectId::from_bytes([2; 20]);
        repo.update_ref(name, &observed).unwrap();
        let expected = repo.resolve_ref(name).unwrap();
        repo.update_ref(name, &concurrent).unwrap();
        assert!(reserve(&repo, name, expected, ObjectId::from_bytes([3; 20])).is_err());
        assert_eq!(repo.resolve_ref(name).unwrap(), Some(concurrent));
        assert!(repo.check_lock(name).is_ok());
    }
}
