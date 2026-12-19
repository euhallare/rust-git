//! Staging: reading files from the working directory into the index.

use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};
use crate::index::{Index, IndexEntry, Stat};
use crate::object::{self, ID_LEN, ObjectId, ObjectKind};
use crate::repo::{GIT_DIR_NAME, Repository};
use crate::tree::EntryMode;

/// Turns a command-line path into a path relative to the working tree root.
///
/// `.` and `..` are resolved lexically (symlinks are *not* followed, so a
/// symlink can still be staged as a symlink). Paths outside the working tree,
/// or inside `.git`, are rejected.
pub fn relative_path(repo: &Repository, cwd: &Path, arg: &Path) -> Result<PathBuf> {
    let mut normal = PathBuf::new();
    for component in cwd.join(arg).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other.as_os_str()),
        }
    }
    let outside = || Error::PathOutsideRepository(arg.to_path_buf());
    let rel = normal
        .strip_prefix(repo.work_tree())
        .map_err(|_| outside())?;
    if rel
        .components()
        .next()
        .is_some_and(|c| c.as_os_str() == GIT_DIR_NAME)
    {
        return Err(outside());
    }
    Ok(rel.to_path_buf())
}

/// Stages one path (relative to the working tree root) into `index`.
///
/// - a file or symlink is hashed and staged;
/// - a directory is staged recursively, and tracked files that vanished from
///   it are dropped (like `git add -A <dir>`);
/// - a path that no longer exists stages its deletion, if it was tracked.
///
/// An empty `rel` means the whole working tree.
pub fn stage_path(repo: &Repository, index: &mut Index, rel: &Path) -> Result<()> {
    let abs = if rel.as_os_str().is_empty() {
        repo.work_tree().to_path_buf()
    } else {
        repo.work_tree().join(rel)
    };
    let rel_bytes = rel.as_os_str().as_bytes();

    match fs::symlink_metadata(&abs) {
        Ok(meta) if meta.is_dir() => {
            index.remove_dir(rel_bytes);
            stage_dir(repo, index, &abs, rel_bytes)
        }
        Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
            stage_file(repo, index, &abs, rel_bytes.to_vec(), &meta)
        }
        Ok(_) => Ok(()), // sockets, FIFOs, devices: Git doesn't track them
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let removed_file = index.remove(rel_bytes);
            let removed_dir = index.remove_dir(rel_bytes) > 0;
            if removed_file || removed_dir {
                Ok(())
            } else {
                Err(Error::PathspecNoMatch(rel.to_path_buf()))
            }
        }
        Err(e) => Err(Error::at(&abs)(e)),
    }
}

/// What a path currently is on disk, in the form the index would record it.
///
/// `None` if it doesn't exist. A directory (or other non-file) is reported as
/// `EntryMode::Tree` with a zero id, which never equals a tracked file.
pub fn working_entry(abs: &Path) -> Result<Option<(EntryMode, ObjectId)>> {
    match fs::symlink_metadata(abs) {
        Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
            let (mode, content) = read_working_file(abs, &meta)?;
            let id = object::hash_object(ObjectKind::Blob, &content);
            Ok(Some((mode, id)))
        }
        Ok(_) => Ok(Some((EntryMode::Tree, ObjectId::from_bytes([0; ID_LEN])))),
        // `NotADirectory` means a parent component is a file (`x/inner.txt`
        // while `x` is a file), so nothing can exist at this path either.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(Error::at(abs)(e)),
    }
}

fn stage_dir(repo: &Repository, index: &mut Index, abs: &Path, rel: &[u8]) -> Result<()> {
    for item in fs::read_dir(abs).map_err(Error::at(abs))? {
        let item = item.map_err(Error::at(abs))?;
        let name = item.file_name();
        if name == GIT_DIR_NAME {
            continue;
        }
        let path = item.path();
        // DirEntry::file_type does not follow symlinks, which is what we want.
        let file_type = item.file_type().map_err(Error::at(&path))?;
        let child_rel = join_rel(rel, name.as_bytes());

        if file_type.is_dir() {
            stage_dir(repo, index, &path, &child_rel)?;
        } else if file_type.is_file() || file_type.is_symlink() {
            let meta = fs::symlink_metadata(&path).map_err(Error::at(&path))?;
            stage_file(repo, index, &path, child_rel, &meta)?;
        }
    }
    Ok(())
}

fn stage_file(
    repo: &Repository,
    index: &mut Index,
    abs: &Path,
    rel: Vec<u8>,
    meta: &fs::Metadata,
) -> Result<()> {
    let (mode, content) = read_working_file(abs, meta)?;
    let id = repo.write_object(ObjectKind::Blob, &content)?;
    index.insert(
        rel,
        IndexEntry {
            stat: Stat::from_metadata(meta),
            mode,
            id,
        },
    );
    Ok(())
}

/// A file's mode and blob content. A symlink's content is its target path.
fn read_working_file(abs: &Path, meta: &fs::Metadata) -> Result<(EntryMode, Vec<u8>)> {
    if meta.file_type().is_symlink() {
        let target = fs::read_link(abs).map_err(Error::at(abs))?;
        Ok((EntryMode::Symlink, target.as_os_str().as_bytes().to_vec()))
    } else {
        let content = fs::read(abs).map_err(Error::at(abs))?;
        let mode = if meta.permissions().mode() & 0o100 != 0 {
            EntryMode::Executable
        } else {
            EntryMode::File
        };
        Ok((mode, content))
    }
}

fn join_rel(prefix: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = prefix.to_vec();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}
