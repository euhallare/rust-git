//! The on-disk repository: creating, locating, and reading/writing objects.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::object::{self, Object, ObjectId, ObjectKind};
use crate::tree::{self, TreeEntry};

/// Name of the repository directory inside a working tree.
pub(crate) const GIT_DIR_NAME: &str = ".git";
const DEFAULT_BRANCH: &str = "main";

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

/// A handle to a repository's git directory.
#[derive(Debug)]
pub struct Repository {
    git_dir: PathBuf,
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
        Ok((Self { git_dir }, outcome))
    }

    /// Finds the repository containing `start` by walking up through parents.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = fs::canonicalize(start).map_err(Error::at(start))?;
        for dir in start.ancestors() {
            let candidate = dir.join(GIT_DIR_NAME);
            if candidate.join("HEAD").is_file() && candidate.join("objects").is_dir() {
                return Ok(Self { git_dir: candidate });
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

        let tmp = self
            .git_dir
            .join("objects")
            .join(format!("tmp_obj_{}", std::process::id()));
        fs::write(&tmp, &compressed).map_err(Error::at(&tmp))?;
        make_read_only(&tmp)?; // git stores objects as 0444

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(Error::at(parent))?;
        }
        if let Err(source) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp); // best-effort cleanup
            return Err(Error::at(&path)(source));
        }
        Ok(id)
    }

    /// Reads, decompresses and verifies a loose object.
    pub fn read_object(&self, id: &ObjectId) -> Result<Object> {
        let path = self.loose_path(id);
        let compressed = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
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

    /// `.git/objects/ab/cdef...`: first two hex chars are the directory.
    fn loose_path(&self, id: &ObjectId) -> PathBuf {
        let hex = id.to_hex();
        let (dir, file) = hex.split_at(2);
        self.git_dir.join("objects").join(dir).join(file)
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
