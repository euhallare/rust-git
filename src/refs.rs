//! Loose refs take precedence over packed ones. A packed tag can have a
//! second line giving its peeled target, which belongs to the same record.
use crate::{
    Error, Result,
    object::ObjectId,
    repo::{LockedWrite, Repository, validate_ref_name},
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
};

#[derive(Default)]
pub(crate) struct Packed(BTreeMap<String, (ObjectId, Option<ObjectId>)>);

impl Packed {
    pub(crate) fn read(repo: &Repository) -> Result<Self> {
        let path = repo.git_dir().join("packed-refs");
        if path.is_symlink() {
            return Err(Error::InvalidRef("packed-refs".into()));
        }
        let data = match fs::read_to_string(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(Error::at(&path)(e)),
        };
        let invalid = || Error::InvalidRef("packed-refs".into());
        let mut result = Self::default();
        let mut lines = data.lines().peekable();
        while let Some(line) = lines.next() {
            if line.starts_with('#') {
                continue;
            }
            let (hex, name) = line.split_once(' ').ok_or_else(invalid)?;
            validate_ref_name(name)?;
            let peeled = if let Some(hex) = lines.peek().and_then(|l| l.strip_prefix('^')) {
                let id = hex.parse()?;
                lines.next();
                Some(id)
            } else {
                None
            };
            if result
                .0
                .insert(name.to_owned(), (hex.parse()?, peeled))
                .is_some()
            {
                return Err(invalid());
            }
        }
        Ok(result)
    }

    // The filesystem catches file/directory conflicts between loose refs.
    // Packed names occupy the same namespace even without a file on disk.
    pub(crate) fn check_name(&self, name: &str) -> Result<()> {
        let descendant = format!("{name}/");
        if name
            .match_indices('/')
            .any(|(i, _)| self.0.contains_key(&name[..i]))
            || self
                .0
                .range(descendant.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&descendant))
        {
            return Err(Error::InvalidRef(name.into()));
        }
        Ok(())
    }

    pub(crate) fn get(&self, name: &str) -> Option<ObjectId> {
        self.0.get(name).map(|e| e.0)
    }

    pub(crate) fn below(self, prefix: &str) -> BTreeMap<String, ObjectId> {
        let start = format!("{prefix}/");
        self.0
            .into_iter()
            .filter(|(k, _)| k.starts_with(&start))
            .map(|(k, (id, _))| (k, id))
            .collect()
    }

    // Reserve the packed file before removing the loose override. Re-read
    // under lock so updates to other branches are preserved.
    pub(crate) fn removal(repo: &Repository, name: &str) -> Result<Option<LockedWrite>> {
        let path = repo.git_dir().join("packed-refs");
        if !path.try_exists().map_err(Error::at(&path))? {
            return Ok(None);
        }
        let mut removed = false;
        let lock = LockedWrite::prepare_with(&path, |file| {
            let mut packed = Self::read(repo)?;
            if packed.0.remove(name).is_none() {
                return Ok(());
            }
            removed = true;
            for (key, (id, peeled)) in packed.0 {
                writeln!(file, "{id} {key}").map_err(Error::at(&path))?;
                if let Some(target) = peeled {
                    writeln!(file, "^{target}").map_err(Error::at(&path))?;
                }
            }
            Ok(())
        })?;
        Ok(removed.then_some(lock))
    }
}

impl Repository {
    pub(crate) fn ref_path(&self, name: &str) -> Result<std::path::PathBuf> {
        validate_ref_name(name)?;
        self.ref_path_without_symlinks(name)
    }

    pub(crate) fn ref_path_without_symlinks(&self, name: &str) -> Result<std::path::PathBuf> {
        let path = self.git_dir().join(name);
        if path
            .ancestors()
            .take_while(|p| *p != self.git_dir())
            .any(|p| p.is_symlink())
        {
            return Err(Error::InvalidRef(name.into()));
        }
        Ok(path)
    }

    /// Resolve loose and packed tips, including symbolic remote defaults.
    pub fn resolve_ref(&self, name: &str) -> Result<Option<ObjectId>> {
        let mut current = name.to_string();
        for _ in 0..8 {
            let path = self.ref_path(&current)?;
            match fs::read_to_string(&path) {
                Ok(text) => {
                    if let Some(target) = text.trim().strip_prefix("ref: ") {
                        if !current.starts_with("refs/remotes/")
                            || !target.starts_with("refs/remotes/")
                        {
                            return Err(Error::InvalidRef(current));
                        }
                        current = target.to_owned();
                    } else {
                        return text.trim().parse().map(Some);
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::IsADirectory
                            | io::ErrorKind::NotADirectory
                    ) =>
                {
                    return Ok(Packed::read(self)?.get(&current));
                }
                Err(e) => return Err(Error::at(&path)(e)),
            }
        }
        Err(Error::InvalidRef(current))
    }
}
