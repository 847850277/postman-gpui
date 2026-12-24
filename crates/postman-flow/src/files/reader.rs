use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path},
};

/// A pinned workspace or an in-memory snapshot. Imports never depend on the
/// process working directory.
pub struct FileLoader(Source);

enum Source {
    Workspace(Workspace),
    Memory(BTreeMap<String, String>),
}

struct Workspace {
    #[cfg(unix)]
    directory: File,
    #[cfg(not(unix))]
    root: std::path::PathBuf,
}

impl FileLoader {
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
        let path = relative(name)?;
        match &self.0 {
            Source::Workspace(root) => root.read(path),
            Source::Memory(files) => {
                let source = files.get(name).ok_or("missing virtual flow file")?;
                check_size(source.len())?;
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
            #[cfg(unix)]
            directory,
            #[cfg(not(unix))]
            root,
        })
    }

    fn read(&self, path: &Path) -> Result<String, String> {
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
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("expected a regular flow file".into());
        }
        let mut bytes = Vec::new();
        file.take(super::LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "cannot read flow file")?;
        check_size(bytes.len())?;
        String::from_utf8(bytes).map_err(|_| "flow file must contain UTF-8".into())
    }
}

pub(super) fn relative(name: &str) -> Result<&Path, String> {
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
