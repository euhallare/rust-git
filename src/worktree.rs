//! Snapshotting the working directory into tree objects.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::error::{Error, Result};
use crate::object::{ObjectId, ObjectKind};
use crate::repo::{GIT_DIR_NAME, Repository};
use crate::tree::{self, EntryMode, TreeEntry};

/// Hashes the whole working tree and returns the id of the root tree.
///
/// Every file becomes a blob and every non-empty directory a tree, all written
/// to the object database. Like Git, empty directories are not recorded, and
/// the root tree is always written (an empty project yields the empty tree).
/// `.git` is skipped. `.gitignore` is not honored yet.
pub fn write_tree(repo: &Repository) -> Result<ObjectId> {
    let entries = collect_entries(repo, repo.work_tree())?;
    repo.write_object(ObjectKind::Tree, &tree::encode(&entries))
}

/// Writes everything below `dir` and returns the entries for `dir` itself.
fn collect_entries(repo: &Repository, dir: &Path) -> Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();

    for item in fs::read_dir(dir).map_err(Error::at(dir))? {
        let item = item.map_err(Error::at(dir))?;
        let name = item.file_name();
        if name == GIT_DIR_NAME {
            continue;
        }

        let path = item.path();
        // DirEntry::file_type does not follow symlinks, which is what we want.
        let file_type = item.file_type().map_err(Error::at(&path))?;

        let (mode, id) = if file_type.is_dir() {
            let children = collect_entries(repo, &path)?;
            if children.is_empty() {
                continue;
            }
            let id = repo.write_object(ObjectKind::Tree, &tree::encode(&children))?;
            (EntryMode::Tree, id)
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path).map_err(Error::at(&path))?;
            let id = repo.write_object(ObjectKind::Blob, target.as_os_str().as_bytes())?;
            (EntryMode::Symlink, id)
        } else if file_type.is_file() {
            let content = fs::read(&path).map_err(Error::at(&path))?;
            let meta = item.metadata().map_err(Error::at(&path))?;
            let mode = if meta.permissions().mode() & 0o100 != 0 {
                EntryMode::Executable
            } else {
                EntryMode::File
            };
            (mode, repo.write_object(ObjectKind::Blob, &content)?)
        } else {
            continue; // sockets, FIFOs, devices: Git doesn't track them
        };

        entries.push(TreeEntry {
            mode,
            name: name.as_bytes().to_vec(),
            id,
        });
    }
    Ok(entries)
}
