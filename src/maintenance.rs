//! Offline integrity checks and conservative collection for SHA-1 repositories.
mod roots;
mod storage;

use crate::{
    Error, Result,
    object::{ObjectId, ObjectKind},
    pack::write::Replacement,
    repo::{LockedWrite, Repository},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use storage::{Inventory, Snapshot, exists, stamp};

const GRACE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

fn open() -> Result<Repository> {
    for var in [
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        if std::env::var_os(var).is_some() {
            return Err(Error::Unsupported(
                "custom object, index or common directories",
            ));
        }
    }
    let cwd = fs::canonicalize(".").map_err(Error::at(Path::new(".")))?;
    for dir in cwd.ancestors() {
        if exists(&dir.join(".git"))? {
            if !dir.join(".git").is_dir() {
                return Err(Error::Unsupported(
                    "linked worktree or external git directory",
                ));
            }
            return Repository::open_local(dir).map(|(repo, _)| repo);
        }
        if dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir() {
            return Repository::open_local(dir).map(|(repo, _)| repo);
        }
    }
    Err(Error::NotARepository)
}

struct Audit {
    state: Snapshot,
    objects: Snapshot,
    db: Inventory,
    reachable: BTreeSet<ObjectId>,
}

impl Audit {
    fn scan(repo: &Repository) -> Result<Self> {
        let state = roots::snapshot(repo)?;
        let dir = repo.git_dir().join("objects");
        let objects = storage::snapshot(&dir)?;
        let db = Inventory::read(&dir, &objects)?;
        let reachable = db.walk(roots::collect(repo, &state, &db)?);
        Ok(Self {
            state,
            objects,
            db,
            reachable,
        })
    }

    fn unchanged(&self, repo: &Repository) -> Result<()> {
        if roots::snapshot(repo)? != self.state
            || storage::snapshot(&repo.git_dir().join("objects"))? != self.objects
        {
            return Err(Error::Integrity(
                "repository changed during collection".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) fn fsck() -> Result<()> {
    let repo = open()?;
    let audit = Audit::scan(&repo)?;
    for (id, node) in &audit.db.nodes {
        if !audit.reachable.contains(id) {
            println!("unreachable {} {id}", node.kind);
        }
    }
    println!(
        "checked {} objects, {} unreachable",
        audit.db.nodes.len(),
        audit.db.nodes.len() - audit.reachable.len()
    );
    Ok(())
}

struct Plan {
    replacement: Option<Replacement>,
    remove: Vec<PathBuf>,
    retain: BTreeSet<PathBuf>,
    prune: usize,
}

impl Plan {
    fn build(repo: &Repository, audit: &Audit, cutoff: SystemTime) -> Result<Self> {
        let Audit {
            objects,
            db,
            reachable,
            ..
        } = audit;
        // Stable ID order gives the same pack name on a repeated collection.
        let replacement = if reachable.is_empty() {
            None
        } else {
            let ids: Vec<_> = reachable.iter().copied().collect();
            Some(Replacement::build(repo, &ids)?)
        };
        let mut remove = Vec::new();
        let mut retain = BTreeSet::new();
        // A pack containing even one unique unreachable object stays intact.
        // Its trees and commits may in turn depend on old loose objects.
        let mut extra = Vec::new();
        for (path, ids) in &db.packs {
            if replacement.as_ref().is_some_and(|new| new.path == *path) {
                if ids != reachable {
                    return Err(Error::Integrity("replacement pack name collision".into()));
                }
                retain.insert(path.clone());
            } else if objects.contains_key(&path.with_extension("keep"))
                || objects.contains_key(&path.with_extension("mtimes"))
                || !ids.is_subset(reachable)
            {
                extra.extend(ids.iter().copied());
                retain.insert(path.clone());
            } else {
                for ext in ["bitmap", "rev", "idx", "pack"] {
                    let file = path.with_extension(ext);
                    if objects.contains_key(&file) {
                        remove.push(file);
                    }
                }
            }
        }
        for (path, &id) in &db.loose {
            if objects[path].modified >= cutoff && !reachable.contains(&id) {
                extra.push(id);
            }
        }
        let protected = db.walk(extra);
        let mut expired = BTreeMap::new();
        for (path, &id) in &db.loose {
            if reachable.contains(&id) {
                remove.push(path.clone());
            } else if protected.contains(&id) {
                retain.insert(path.clone());
            } else {
                expired.insert(id, path.clone());
            }
        }
        let prune = expired.len();
        remove.extend(db.prune_order(expired)?);
        Ok(Self {
            replacement,
            remove,
            retain,
            prune,
        })
    }

    fn report(&self, repo: &Repository, count: usize) {
        let relative = |p: &Path| {
            p.strip_prefix(repo.git_dir())
                .unwrap_or(p)
                .display()
                .to_string()
        };
        if let Some(new) = &self.replacement {
            println!("pack {count} objects into {}", relative(&new.path));
        }
        for path in &self.retain {
            println!("retain {}", relative(path));
        }
        for path in &self.remove {
            println!("remove {}", relative(path));
        }
        println!(
            "pack {count} objects, retain {} loose objects or packs, remove {} files ({} expired loose objects)",
            self.retain.len(),
            self.remove.len(),
            self.prune
        );
    }

    fn execute(self, repo: &Repository, mut audit: Audit) -> Result<()> {
        audit.unchanged(repo)?;
        if let Some(new) = self.replacement {
            let path = new.path.clone();
            if !audit.objects.contains_key(&path) {
                new.publish()?;
                for file in [path.clone(), path.with_extension("idx")] {
                    audit.objects.insert(file.clone(), stamp(&file)?);
                }
            }
            // Bypass Repository's pack cache and all loose copies. The new
            // pack alone must reconstruct every reachable object.
            let pack = storage::verify_pack(&path)?;
            if !pack.ids().eq(audit.reachable.iter().copied()) {
                return Err(Error::Integrity(
                    "replacement pack inventory mismatch".into(),
                ));
            }
            for id in &audit.reachable {
                pack.read(*id)?.ok_or(Error::ObjectNotFound(*id))?;
            }
        }
        let reopened = open()?;
        if reopened.git_dir() != repo.git_dir() {
            return Err(Error::NotARepository);
        }
        audit.unchanged(&reopened)?;
        for path in self.remove {
            if path
                .ancestors()
                .skip(1)
                .take_while(|p| *p != repo.git_dir())
                .any(Path::is_symlink)
                || stamp(&path)? != audit.objects[&path]
            {
                return Err(Error::UnsafePath(path));
            }
            fs::remove_file(&path).map_err(Error::at(&path))?;
        }
        Ok(())
    }
}

pub(crate) fn gc(dry_run: bool) -> Result<()> {
    let repo = open()?;
    let _guard = if dry_run {
        repo.check_lock("gc")?;
        None
    } else {
        Some(LockedWrite::prepare(&repo.git_dir().join("gc"), b"")?)
    };
    let cutoff = SystemTime::now() - GRACE;
    let audit = Audit::scan(&repo)?;
    let plan = Plan::build(&repo, &audit, cutoff)?;
    plan.report(&repo, audit.reachable.len());
    if !dry_run {
        plan.execute(&repo, audit)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_recovery_metadata_or_candidate_invalidates_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = Repository::init(tmp.path()).unwrap();
        let id = repo.write_object(ObjectKind::Blob, b"old").unwrap();
        let audit = Audit::scan(&repo).unwrap();
        let path = repo.git_dir().join("FETCH_HEAD");
        fs::write(&path, format!("{id}\n")).unwrap();
        assert!(audit.unchanged(&repo).is_err());
        fs::remove_file(path).unwrap();
        let loose = audit.db.loose.keys().next().unwrap();
        fs::File::open(loose)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        assert!(audit.unchanged(&repo).is_err());
    }

    #[test]
    fn interrupted_index_reservation_leaves_no_new_pack_or_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = Repository::init(tmp.path()).unwrap();
        let id = repo.write_object(ObjectKind::Blob, b"protected").unwrap();
        let new = Replacement::build(&repo, &[id]).unwrap();
        let path = new.path.clone();
        let lock = path.with_extension("idx.lock");
        fs::write(&lock, "busy").unwrap();
        assert!(new.publish().is_err());
        assert!(!path.exists() && !path.with_extension("pack.lock").exists());
        assert_eq!(fs::read(lock).unwrap(), b"busy");
        assert_eq!(repo.read_object(&id).unwrap().content, b"protected");
    }
}
