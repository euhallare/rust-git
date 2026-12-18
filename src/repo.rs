//! The on-disk repository: creating and locating the `.git` directory.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

const GIT_DIR_NAME: &str = ".git";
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
            fs::create_dir_all(&path).map_err(io_err(&path))?;
        }

        write_new(
            &git_dir.join("HEAD"),
            &format!("ref: refs/heads/{DEFAULT_BRANCH}\n"),
        )?;
        write_new(&git_dir.join("config"), CONFIG)?;

        // Store an absolute path so later commands don't depend on the cwd.
        let git_dir = fs::canonicalize(&git_dir).map_err(io_err(&git_dir))?;
        Ok((Self { git_dir }, outcome))
    }

    /// The absolute path of the `.git` directory.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }
}

/// Builds a closure that wraps an `io::Error` with the path it concerned.
fn io_err(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Writes `contents` to `path` only if the file doesn't exist yet.
fn write_new(path: &Path, contents: &str) -> Result<()> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(contents.as_bytes()).map_err(io_err(path)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(io_err(path)(e)),
    }
}
