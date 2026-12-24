//! The on-disk repository: objects, references and HEAD.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::commit::Commit;
use crate::error::{Error, Result};
use crate::object::{self, Object, ObjectId, ObjectKind};
use crate::refs::Packed;
use crate::tree::{self, TreeEntry};

/// Name of the repository directory inside a working tree.
pub(crate) const GIT_DIR_NAME: &str = ".git";
const DEFAULT_BRANCH: &str = "main";

/// Distinguishes temp files written by different threads of one process.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Directories every repository needs (relative to the git dir).
const SKELETON_DIRS: [&str; 4] = ["objects/info", "objects/pack", "refs/heads", "refs/tags"];

/// Minimal config so the real `git` accepts our repository as valid.
const CONFIG: &str = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tlogallrefupdates = true\n";

/// Whether `init` made a new repository or found an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitOutcome {
    Created,
    Reinitialized,
}

/// What `HEAD` points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    /// Attached to a branch; holds the full ref name, e.g. `refs/heads/main`.
    Branch(String),
    /// Detached: `HEAD` holds a commit id directly.
    Detached(ObjectId),
}

/// A handle to a repository's git directory.
#[derive(Debug)]
pub struct Repository {
    git_dir: PathBuf,
    packs: std::sync::OnceLock<Vec<crate::pack::Pack>>,
}

impl Repository {
    /// Creates (or re-initializes) a repository in `work_tree/.git`.
    ///
    /// Safe to run repeatedly: existing files such as `HEAD` are never overwritten.
    pub fn init(work_tree: &Path) -> Result<(Self, InitOutcome)> {
        let git_dir = work_tree.join(GIT_DIR_NAME);

        let outcome = if git_dir.join("HEAD").is_file() {
            InitOutcome::Reinitialized
        } else {
            InitOutcome::Created
        };

        for dir in SKELETON_DIRS {
            let path = git_dir.join(dir);
            fs::create_dir_all(&path).map_err(Error::at(&path))?;
        }

        write_new(
            &git_dir.join("HEAD"),
            &format!("ref: refs/heads/{DEFAULT_BRANCH}\n"),
        )?;
        write_new(&git_dir.join("config"), CONFIG)?;

        // Store an absolute path so later commands don't depend on the cwd.
        let git_dir = fs::canonicalize(&git_dir).map_err(Error::at(&git_dir))?;
        Ok((
            Self {
                git_dir,
                packs: Default::default(),
            },
            outcome,
        ))
    }

    /// Open an exact local remote, without walking into a parent repository.
    pub(crate) fn open_local(root: &Path) -> Result<(Self, bool)> {
        let nested = root.join(GIT_DIR_NAME);
        let git_dir = if nested.is_dir() {
            nested
        } else {
            root.to_owned()
        };
        if git_dir.is_symlink()
            || !git_dir.join("HEAD").is_file()
            || !git_dir.join("objects").is_dir()
            || !git_dir.join("refs").is_dir()
        {
            return Err(Error::NotARepository);
        }
        for item in [
            "config",
            "HEAD",
            "refs",
            "objects",
            "objects/pack",
            "packed-refs",
        ] {
            if git_dir.join(item).is_symlink() {
                return Err(Error::Remote("symlink in remote metadata"));
            }
        }
        let config = crate::config::Config::local(&git_dir)?;
        if config
            .get("extensions.objectformat")
            .is_some_and(|v| v != "sha1")
            || config
                .get("extensions.refstorage")
                .is_some_and(|v| v != "files")
        {
            return Err(Error::Unsupported("local repository format"));
        }
        let bare = config.get("core.bare") == Some("true");
        Ok((
            Self {
                git_dir,
                packs: Default::default(),
            },
            bare,
        ))
    }

    /// Finds the repository containing `start` by walking up through parents.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = fs::canonicalize(start).map_err(Error::at(start))?;
        for dir in start.ancestors() {
            let candidate = dir.join(GIT_DIR_NAME);
            if candidate.join("HEAD").is_file() && candidate.join("objects").is_dir() {
                return Ok(Self {
                    git_dir: candidate,
                    packs: Default::default(),
                });
            }
        }
        Err(Error::NotARepository)
    }

    /// The absolute path of the `.git` directory.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The working tree: the directory that contains `.git`.
    pub fn work_tree(&self) -> &Path {
        self.git_dir.parent().unwrap_or(&self.git_dir)
    }

    /// Object paths used for transfers must stay inside the repository.
    pub(crate) fn check_object_path(&self, id: &ObjectId) -> Result<()> {
        let path = self.loose_path(id);
        if path
            .ancestors()
            .take_while(|p| *p != self.git_dir())
            .any(|p| p.is_symlink())
        {
            return Err(Error::Remote("symlink in object path"));
        }
        Ok(())
    }

    /// Stores an object as a loose file and returns its id.
    ///
    /// Idempotent: writing identical content twice is a no-op the second time.
    /// The file is written to a temporary name and renamed into place, so a
    /// crash can never leave a half-written object under its real name.
    pub fn write_object(&self, kind: ObjectKind, content: &[u8]) -> Result<ObjectId> {
        let id = object::hash_object(kind, content);
        let path = self.loose_path(&id);
        if path.is_file() {
            return Ok(id);
        }

        let compressed = object::to_loose(kind, content).map_err(Error::at(&path))?;

        // pid separates processes, the counter separates threads; `create_new`
        // turns any remaining collision into an error instead of corruption.
        let tmp = self.git_dir.join("objects").join(format!(
            "tmp_obj_{}_{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut file| file.write_all(&compressed))
            .map_err(Error::at(&tmp));
        if let Err(err) = written.and_then(|()| make_read_only(&tmp)) {
            let _ = fs::remove_file(&tmp); // best-effort cleanup
            return Err(err);
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(Error::at(parent))?;
        }
        if let Err(source) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp); // best-effort cleanup
            return Err(Error::at(&path)(source));
        }
        Ok(id)
    }

    fn packs(&self) -> Result<&[crate::pack::Pack]> {
        if self.packs.get().is_none() {
            let packs = crate::pack::discover(&self.git_dir.join("objects/pack"))?;
            let _ = self.packs.set(packs);
        }
        Ok(self.packs.get().unwrap())
    }

    /// Reads and verifies a loose or packed object.
    pub fn read_object(&self, id: &ObjectId) -> Result<Object> {
        let path = self.loose_path(id);
        let compressed = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                for pack in self.packs()? {
                    if let Some(obj) = pack.read(*id)? {
                        return Ok(obj);
                    }
                }
                return Err(Error::ObjectNotFound(*id));
            }
            Err(e) => return Err(Error::at(&path)(e)),
        };
        object::from_loose(*id, &compressed)
    }

    /// Reads an object and parses it as a tree.
    pub fn read_tree(&self, id: &ObjectId) -> Result<Vec<TreeEntry>> {
        let obj = self.read_object(id)?;
        if obj.kind != ObjectKind::Tree {
            return Err(Error::NotATree(*id));
        }
        tree::parse(&obj.content)
    }

    /// Reads an object and parses it as a commit.
    pub fn read_commit(&self, id: &ObjectId) -> Result<Commit> {
        let obj = self.read_object(id)?;
        if obj.kind != ObjectKind::Commit {
            return Err(Error::NotACommit(*id));
        }
        Commit::parse(&obj.content)
    }

    /// Reads `HEAD`: either `ref: <name>` or a bare commit id.
    pub fn head(&self) -> Result<Head> {
        let path = self.git_dir.join("HEAD");
        let text = fs::read_to_string(&path).map_err(Error::at(&path))?;
        let text = text.trim();
        if let Some(name) = text.strip_prefix("ref:") {
            let name = name.trim();
            validate_ref_name(name)?;
            return Ok(Head::Branch(name.to_owned()));
        }
        text.parse().map(Head::Detached)
    }

    /// The commit `HEAD` resolves to, or `None` on an unborn branch.
    pub fn head_commit(&self) -> Result<Option<ObjectId>> {
        match self.head()? {
            Head::Branch(name) => self.resolve_ref(&name),
            Head::Detached(id) => Ok(Some(id)),
        }
    }

    /// Fail before changing files if another writer already holds the lock.
    /// Actual writes still use the repository's exclusive lock and rename.
    pub(crate) fn check_lock(&self, name: &str) -> Result<()> {
        let lock = self.git_dir().join(format!("{name}.lock"));
        match lock.symlink_metadata() {
            Ok(_) => Err(Error::at(&lock)(io::ErrorKind::AlreadyExists.into())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::at(&lock)(e)),
        }
    }

    /// Read single-commit merge/reset metadata. Malformed contents must
    /// never be echoed to the terminal as part of a parse error.
    pub(crate) fn read_pseudoref(&self, name: &str) -> Result<Option<ObjectId>> {
        let path = self.git_dir.join(name);
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => return Err(Error::InvalidRef(name.to_owned())),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::at(&path)(e)),
        }
        let text = fs::read_to_string(&path).map_err(Error::at(&path))?;
        text.trim()
            .parse()
            .map(Some)
            .map_err(|_| Error::InvalidRef(name.to_owned()))
    }

    pub(crate) fn prepare_orig_head(&self, id: ObjectId) -> Result<LockedWrite> {
        LockedWrite::prepare(
            &self.git_dir.join("ORIG_HEAD"),
            format!("{id}\n").as_bytes(),
        )
    }

    /// List refs in name order, with loose records overriding packed ones.
    pub fn list_refs(&self, prefix: &str) -> Result<Vec<(String, ObjectId)>> {
        validate_ref_name(&format!("{prefix}/x"))?;
        let dir = self.ref_path_without_symlinks(prefix)?;
        let mut found = Packed::read(self)?.below(prefix);
        collect_refs(self, &dir, prefix, &mut found)?;
        Ok(found.into_iter().collect())
    }

    /// Remove both copies so a packed tip cannot reappear.
    pub fn delete_ref(&self, name: &str) -> Result<bool> {
        let path = self.ref_path(name)?;
        if self.resolve_ref(name)?.is_none() {
            return Ok(false);
        }
        let lock = LockedWrite::prepare(&path, &[])?;
        if let Some(packed) = Packed::removal(self, name)? {
            packed.commit()?;
        }
        if path.try_exists().map_err(Error::at(&path))? {
            fs::remove_file(&path).map_err(Error::at(&path))?;
        }
        drop(lock);
        // `refs/heads/feature/x` leaves `refs/heads/feature/` behind; tidy up,
        // but never remove the standard `refs/heads` and `refs/tags`.
        let keep = [
            self.git_dir.join("refs"),
            self.git_dir.join("refs/heads"),
            self.git_dir.join("refs/tags"),
        ];
        let mut dir = path.parent();
        while let Some(d) = dir {
            if keep.iter().any(|k| k == d) || fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
        Ok(true)
    }

    /// Loose and packed objects whose hex id starts with `prefix` (at least 4 hex digits).
    pub fn find_by_prefix(&self, prefix: &str) -> Result<Vec<ObjectId>> {
        let prefix = prefix.to_ascii_lowercase();
        if prefix.len() < 4 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Vec::new());
        }
        let (dir_name, rest) = prefix.split_at(2);
        let dir = self.git_dir.join("objects").join(dir_name);
        let mut ids = Vec::new();
        for pack in self.packs()? {
            pack.prefix(&prefix, &mut ids);
        }
        ids.sort_unstable();
        ids.dedup();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ids),
            Err(e) => return Err(Error::at(&dir)(e)),
        };
        for entry in entries {
            let entry = entry.map_err(Error::at(&dir))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            // Skip temp files and anything that isn't a 38-digit object name.
            if name.len() == 38
                && name.starts_with(rest)
                && let Ok(id) = format!("{dir_name}{name}").parse()
            {
                ids.push(id);
            }
        }
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    /// Reserve the tip and all its logs before changing the index or worktree.
    pub(crate) fn prepare_tip(&self, id: ObjectId, message: &str) -> Result<RefUpdate> {
        let head = self.head()?;
        let name = match &head {
            Head::Branch(name) => name.as_str(),
            Head::Detached(_) => "HEAD",
        };
        let tip = LockedWrite::prepare(&self.git_dir.join(name), format!("{id}\n").as_bytes())?;
        let old = self.head_commit()?;
        if name == "HEAD" && old == Some(id) {
            return Ok(RefUpdate(vec![tip]));
        }
        let record = crate::reflog::action(self, old, id, message)?;
        let mut writes = vec![tip, crate::reflog::append(self, "HEAD", &record)?];
        if name != "HEAD" && old != Some(id) {
            writes.push(crate::reflog::append(self, name, &record)?);
        }
        Ok(RefUpdate(writes))
    }

    pub(crate) fn prepare_branch(
        &self,
        name: &str,
        id: ObjectId,
        start: &str,
    ) -> Result<RefUpdate> {
        Packed::read(self)?.check_name(name)?;
        let tip = LockedWrite::prepare(&self.ref_path(name)?, format!("{id}\n").as_bytes())?;
        let record =
            crate::reflog::action(self, None, id, &format!("branch: Created from {start}"))?;
        Ok(RefUpdate(vec![
            tip,
            crate::reflog::append(self, name, &record)?,
        ]))
    }

    /// Points a ref (e.g. `refs/heads/main`) at `id`, creating it if needed.
    pub fn update_ref(&self, name: &str, id: &ObjectId) -> Result<()> {
        let path = self.ref_path(name)?;
        Packed::read(self)?.check_name(name)?;
        write_ref_file(&path, id)
    }

    /// Moves whatever `HEAD` points at: the current branch, or `HEAD` itself
    /// when detached.
    pub fn update_head(&self, id: &ObjectId) -> Result<()> {
        self.prepare_tip(*id, "update HEAD")?.commit()
    }

    /// `.git/objects/ab/cdef...`: first two hex chars are the directory.
    fn loose_path(&self, id: &ObjectId) -> PathBuf {
        let hex = id.to_hex();
        let (dir, file) = hex.split_at(2);
        self.git_dir.join("objects").join(dir).join(file)
    }
}

/// Recursively reads the ref files below `dir`, whose ref name is `name`.
fn collect_refs(
    repo: &Repository,
    dir: &Path,
    name: &str,
    out: &mut std::collections::BTreeMap<String, ObjectId>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::at(dir)(e)),
    };
    for entry in entries {
        let entry = entry.map_err(Error::at(dir))?;
        let path = entry.path();
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.ends_with(".lock") {
            continue;
        }
        let ref_name = format!("{name}/{file_name}");
        let file_type = entry.file_type().map_err(Error::at(&path))?;
        if file_type.is_dir() {
            collect_refs(repo, &path, &ref_name, out)?;
        } else if file_type.is_file() {
            if let Some(id) = repo.resolve_ref(&ref_name)? {
                out.insert(ref_name, id);
            }
        } else {
            return Err(Error::InvalidRef(ref_name));
        }
    }
    Ok(())
}

/// Accepts only `refs/<non-empty components>` with no `.` or `..` parts, so a
/// crafted `HEAD` can't make us read or write outside `.git`.
pub(crate) fn validate_ref_name(name: &str) -> Result<()> {
    let valid = name.starts_with("refs/")
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('.')
        && !name
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"));
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidRef(name.to_owned()))
    }
}

/// Writes `<id>\n` to a ref file using Git's lock-file protocol.
///
/// The content goes to `<path>.lock`, created with `create_new` so concurrent
/// writers exclude each other, then is renamed over the ref. Readers see the
/// old value or the new one, never a partial file.
fn write_ref_file(path: &Path, id: &ObjectId) -> Result<()> {
    write_locked(path, format!("{id}\n").as_bytes())
}

/// Atomically replaces the file at `path` with `contents` (lock file + rename).
pub(crate) fn write_locked(path: &Path, contents: &[u8]) -> Result<()> {
    LockedWrite::prepare(path, contents)?.commit()
}

pub(crate) struct RefUpdate(pub(crate) Vec<LockedWrite>);
impl RefUpdate {
    pub(crate) fn commit(self) -> Result<()> {
        for write in self.0 {
            write.commit()?;
        }
        Ok(())
    }
}

/// A complete replacement held under an exclusive lock. Reset reserves all
/// its destinations before touching working files. Dropping cancels a write.
pub(crate) struct LockedWrite {
    path: PathBuf,
    lock: PathBuf,
    committed: bool,
}

impl LockedWrite {
    pub(crate) fn prepare(path: &Path, contents: &[u8]) -> Result<Self> {
        Self::prepare_with(path, |file| {
            file.write_all(contents).map_err(Error::at(path))
        })
    }

    // Hold the lock while reading the previous contents of a reflog.
    pub(crate) fn prepare_with(
        path: &Path,
        build: impl FnOnce(&mut fs::File) -> Result<()>,
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(Error::at(parent))?;
        }
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => {
                return Err(Error::Unsupported("non-file write destination"));
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::at(path)(e)),
        }
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let lock = PathBuf::from(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(Error::at(&lock))?;
        let write = Self {
            path: path.to_owned(),
            lock,
            committed: false,
        };
        build(&mut file)?;
        Ok(write)
    }

    pub(crate) fn remove(self, root: &Path) -> Result<()> {
        fs::remove_file(&self.path).map_err(Error::at(&self.path))?;
        let path = self.path.clone();
        drop(self); // Release the lock before pruning empty branch directories.
        for dir in path.ancestors().skip(1) {
            if dir == root || fs::remove_dir(dir).is_err() {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn commit(mut self) -> Result<()> {
        fs::rename(&self.lock, &self.path).map_err(Error::at(&self.path))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for LockedWrite {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

fn make_read_only(path: &Path) -> Result<()> {
    let mut perms = fs::metadata(path).map_err(Error::at(path))?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms).map_err(Error::at(path))
}

/// Writes `contents` to `path` only if the file doesn't exist yet.
fn write_new(path: &Path, contents: &str) -> Result<()> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(contents.as_bytes()).map_err(Error::at(path)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(Error::at(path)(e)),
    }
}
