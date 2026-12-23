//! Stage tracked deletions, optionally leaving the working files in place.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::checkout;
use crate::error::{Error, Result};
use crate::index::Index;
use crate::repo::{LockedWrite, Repository};
use crate::tree::EntryMode;
use crate::worktree;

pub(crate) fn run(
    repo: &Repository,
    cached: bool,
    recursive: bool,
    force: bool,
    args: &[PathBuf],
) -> Result<()> {
    let mut index = Index::load(repo)?;
    let selected = worktree::select_paths(repo, args, index.paths(), recursive)?;
    let head = if force {
        Default::default()
    } else {
        checkout::snapshot_of_head(repo)?
    };
    let root = repo.work_tree();
    let mut remove = Vec::new();
    for path in &selected {
        let rel = Path::new(OsStr::from_bytes(path));
        let abs = root.join(rel);
        let staged = index.get(path).map(|e| (e.mode, e.id));
        if matches!(staged, Some((EntryMode::Submodule, _))) {
            return Err(Error::Unsupported("removing submodules"));
        }
        // Never follow a parent link, even under --force. A directory
        // replacing a tracked file is not itself a tracked file to delete.
        let present = match worktree::inspect_parents(root, path, &BTreeSet::new())? {
            worktree::Parents::Present => true,
            worktree::Parents::Missing => false,
            worktree::Parents::File(prefix) => {
                return Err(Error::UnsafePath(OsStr::from_bytes(prefix).into()));
            }
        };
        if present
            && let Some(disk) = worktree::working_entry(&abs)?
            && disk.0 != EntryMode::Tree
        {
            // An unmerged path has no stage zero entry. Removing it is an
            // explicit choice of deletion as the conflict resolution.
            if !force && let Some(entry) = staged {
                let staged_change = head.get(path) != Some(&entry);
                let local_change = disk != entry;
                let reason = match (staged_change, local_change, cached) {
                    (true, true, _) => {
                        Some("staged content differs from both HEAD and the working file")
                    }
                    (true, false, false) => {
                        Some("changes are staged; use --cached to keep the file")
                    }
                    (false, true, false) => Some("local modifications would be lost"),
                    _ => None,
                };
                if let Some(reason) = reason {
                    return Err(Error::UnsafeRemoval {
                        path: rel.to_owned(),
                        reason,
                    });
                }
            }
            if !cached {
                remove.push(abs);
            }
        }
        index.remove(path);
    }
    let lock = LockedWrite::prepare(&repo.git_dir().join("index"), &index.encode()?)?;
    for abs in remove {
        checkout::remove_tracked(root, &abs)?;
    }
    lock.commit()?;

    let mut out = io::stdout().lock();
    for path in selected {
        out.write_all(b"rm '").map_err(crate::stdout_err)?;
        out.write_all(&path).map_err(crate::stdout_err)?;
        out.write_all(b"'\n").map_err(crate::stdout_err)?;
    }
    Ok(())
}
