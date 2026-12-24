use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path},
};

/// A pinned workspace or an in-memory snapshot. Imports never depend on the
/// process working directory.
pub struct FileLoader(Source);

/// Byte allowance shared by entry and include reads. An exact fit consumes
/// the last byte without rejecting a read.
pub struct ReadBudget {
    remaining: usize,
    exceeded: bool,
}

impl ReadBudget {
    pub fn new(bytes: usize) -> Self {
        Self {
            remaining: bytes,
            exceeded: false,
        }
    }

    pub fn remaining(&self) -> usize {
        self.remaining
    }

    pub fn exceeded(&self) -> bool {
        self.exceeded
    }

    fn reject(&mut self) -> String {
        self.exceeded = true;
        "source read budget exhausted".into()
    }

    fn check(&mut self, bytes: usize) -> Result<(), String> {
        if bytes > self.remaining {
            return Err(self.reject());
        }
        Ok(())
    }

    fn charge(&mut self, bytes: usize) -> Result<(), String> {
        self.check(bytes)?;
        self.remaining -= bytes;
        Ok(())
    }
}

enum Source {
    Workspace(Workspace),
    Memory(BTreeMap<String, String>),
}

struct Workspace {
    excluded: BTreeMap<std::path::PathBuf, same_file::Handle>,
    #[cfg(unix)]
    directory: File,
    root: std::path::PathBuf,
}

impl FileLoader {
    /// Keep host-owned files out of both entry and fragment reads, including
    /// hard links. Compare against the opened file to avoid a path check race.
    pub fn exclude_file(&mut self, path: &Path) -> Result<(), String> {
        if let Source::Workspace(root) = &mut self.0 {
            root.excluded.insert(
                path.canonicalize()
                    .map_err(|_| "cannot resolve host configuration file")?,
                same_file::Handle::from_path(path)
                    .map_err(|_| "cannot identify host configuration file")?,
            );
        }
        Ok(())
    }

    /// Withhold reserved paths from discovery even if the host replaces the file.
    pub fn is_excluded(&self, name: &str) -> bool {
        matches!(&self.0, Source::Workspace(root) if !root.excluded.is_empty()
            && root.excluded.contains_key(&root.root.join(name)))
    }

    pub fn new(root: &Path) -> Result<Self, String> {
        Workspace::new(root).map(|root| Self(Source::Workspace(root)))
    }

    /// Resolve files exclusively from this snapshot, with the same relative
    /// path checks and per-file read limit as a workspace.
    pub fn from_memory(files: BTreeMap<String, String>) -> Self {
        Self(Source::Memory(files))
    }

    /// Bounded UTF-8 read, shared by entry files and imports. No symlinks or special files.
    pub fn read(&self, name: &str) -> Result<String, String> {
        self.read_limited(name, &mut ReadBudget::new(super::LIMIT + 1))
    }

    /// A path-keyed edit cannot safely model two names for one physical file.
    /// Keep the handles open for the comparison and use the normal workspace
    /// resolver, including its no-symlink and host-file checks.
    pub fn check_distinct_sources(&self, files: &BTreeMap<String, String>) -> Result<(), String> {
        let Source::Workspace(root) = &self.0 else {
            return Ok(());
        };
        let mut seen = std::collections::HashSet::new();
        for name in files.keys() {
            if self.is_excluded(name) {
                return Err("file is unavailable".into());
            }
            let (file, _) = root.open(relative(name)?)?;
            let handle =
                same_file::Handle::from_file(file).map_err(|_| "cannot identify flow file")?;
            if !seen.insert(handle) {
                return Err(
                    "ambiguous source aliases, use one path per physical file and reread the entry"
                        .into(),
                );
            }
        }
        Ok(())
    }

    pub(super) fn read_limited(
        &self,
        name: &str,
        budget: &mut ReadBudget,
    ) -> Result<String, String> {
        let path = relative(name)?;
        if self.is_excluded(name) {
            return Err("file is unavailable".into());
        }
        match &self.0 {
            Source::Workspace(root) => root.read(path, budget),
            Source::Memory(files) => {
                let source = files.get(name).ok_or("missing virtual flow file")?;
                check_size(source.len())?;
                budget.charge(source.len())?;
                Ok(source.clone())
            }
        }
    }
}

fn check_size(len: usize) -> Result<(), String> {
    if len > super::LIMIT {
        return Err("Document exceeds 2 MiB".into());
    }
    Ok(())
}

impl Workspace {
    fn new(root: &Path) -> Result<Self, String> {
        let root = root
            .canonicalize()
            .map_err(|_| "cannot resolve workspace root")?;
        if !root.is_dir() {
            return Err("workspace root must be a directory".into());
        }
        #[cfg(unix)]
        let directory = {
            use rustix::fs::{open, Mode, OFlags};
            File::from(
                open(
                    &root,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| "cannot open workspace root")?,
            )
        };
        Ok(Self {
            excluded: BTreeMap::new(),
            #[cfg(unix)]
            directory,
            root,
        })
    }

    fn open(&self, path: &Path) -> Result<(File, u64), String> {
        #[cfg(unix)]
        let file = {
            use rustix::fs::{openat, Mode, OFlags};
            let mut dir = self
                .directory
                .try_clone()
                .map_err(|_| "cannot access workspace root")?;
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            for part in path.parent().expect("relative filename").components() {
                dir = File::from(
                    openat(
                        &dir,
                        part.as_os_str(),
                        flags | OFlags::DIRECTORY,
                        Mode::empty(),
                    )
                    .map_err(|_| "cannot open workspace directory without following symlinks")?,
                );
            }
            File::from(
                openat(
                    &dir,
                    path.file_name().expect("relative filename"),
                    flags | OFlags::NONBLOCK,
                    Mode::empty(),
                )
                .map_err(|_| "cannot open file without following symlinks")?,
            )
        };
        #[cfg(not(unix))]
        let file = {
            let mut full = self.root.clone();
            for part in path.components() {
                full.push(part);
                if std::fs::symlink_metadata(&full)
                    .map_err(|_| "cannot inspect flow path")?
                    .is_symlink()
                {
                    return Err("refusing symlinked path inside workspace".into());
                }
            }
            let full = full
                .canonicalize()
                .map_err(|_| "cannot resolve flow path")?;
            if !full.starts_with(&self.root) {
                return Err("path escaped workspace".into());
            }
            File::open(full).map_err(|_| "cannot open flow file")?
        };
        let metadata = file.metadata().map_err(|_| "cannot inspect flow file")?;
        if !metadata.is_file() {
            return Err("expected a regular flow file".into());
        }
        if !self.excluded.is_empty() {
            let handle = file
                .try_clone()
                .and_then(same_file::Handle::from_file)
                .map_err(|_| "cannot identify flow file")?;
            if self.excluded.values().any(|excluded| excluded == &handle) {
                return Err("file is unavailable".into());
            }
        }
        Ok((file, metadata.len()))
    }

    fn read(&self, path: &Path, budget: &mut ReadBudget) -> Result<String, String> {
        let (file, length) = self.open(path)?;
        let size = usize::try_from(length).unwrap_or(usize::MAX);
        check_size(size)?;
        budget.check(size)?;
        let mut bytes = Vec::new();
        let limit = budget.remaining().min(super::LIMIT + 1);
        let read = (&file).take(limit as u64).read_to_end(&mut bytes);
        budget.charge(bytes.len())?;
        read.map_err(|_| "cannot read flow file")?;
        check_size(bytes.len())?;
        if bytes.len() == limit && file.metadata().is_ok_and(|m| m.len() > limit as u64) {
            // The file grew between the size check and the bounded read.
            return Err(budget.reject());
        }
        String::from_utf8(bytes).map_err(|_| "flow file must contain UTF-8".into())
    }
}

/// Validate a workspace-relative file or directory without touching the filesystem.
pub fn relative(name: &str) -> Result<&Path, String> {
    let path = Path::new(name);
    if name.is_empty() || path.is_absolute() {
        return Err("path must be a non-empty relative path".into());
    }
    if name.contains('\0') {
        return Err("path must not contain NUL".into());
    }
    if name.contains(['\\', ':'])
        || name.split('/').any(|p| matches!(p, "." | ".." | ""))
        || path
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(
            "path must not contain dot components, backslashes or platform prefixes".into(),
        );
    }
    Ok(path)
}
