//! Host-side bounded module I/O. Compilation and domain executors never open files.
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug)]
pub struct ModuleLimits {
    pub depth: usize,
    pub files: usize,
    pub source_bytes: usize,
    pub expanded_steps: usize,
}
impl Default for ModuleLimits {
    fn default() -> Self {
        Self {
            depth: 16,
            files: 128,
            source_bytes: 8 * 1024 * 1024,
            expanded_steps: 10_000,
        }
    }
}
/// Implementations must return a stable UTF-8 snapshot, enforce `validate_path`,
/// reject symlinks and bound each file to 2 MiB before allocating its content.
pub trait ModuleResolver {
    fn read_module(&self, name: &str) -> Result<String, String>;
}
pub struct ModuleWorkspace {
    #[cfg(unix)]
    directory: File,
    #[cfg(not(unix))]
    root: PathBuf,
}
pub(super) fn validate_relative_path(name: &str) -> Result<(), String> {
    let path = Path::new(name);
    if name.is_empty()
        || name.len() > 512
        || path.is_absolute()
        || name.contains(['\\', ':', '\0'])
        || name
            .split('/')
            .any(|s| s.is_empty() || matches!(s, "." | ".."))
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(
            "expected a relative path without dot components, prefixes or backslashes".into(),
        );
    }
    Ok(())
}
pub(super) fn validate_path(name: &str) -> Result<(), String> {
    validate_relative_path(name)?;
    if ![
        ".flow.yml",
        ".flow.yaml",
        ".http.yml",
        ".http.yaml",
        ".apis.yml",
        ".apis.yaml",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
    {
        return Err("expected a relative Flow YAML path".into());
    }
    Ok(())
}
impl ModuleWorkspace {
    pub fn new(root: &Path) -> Result<Self, String> {
        let root: PathBuf = root
            .canonicalize()
            .map_err(|_| "cannot resolve module workspace")?;
        if !root.is_dir() {
            return Err("module workspace must be a directory".into());
        }
        #[cfg(unix)]
        let directory = File::open(&root).map_err(|_| "cannot open module workspace")?;
        Ok(Self {
            #[cfg(unix)]
            directory,
            #[cfg(not(unix))]
            root,
        })
    }
}
impl ModuleResolver for ModuleWorkspace {
    fn read_module(&self, name: &str) -> Result<String, String> {
        validate_path(name)?;
        self.read_entry(name)
    }
}
impl ModuleWorkspace {
    /// Read an entry through the same pinned workspace descriptor as imports.
    /// Hosts select their supported entry formats; path and size rules are shared.
    pub fn read_entry(&self, name: &str) -> Result<String, String> {
        validate_relative_path(name)?;
        #[cfg(unix)]
        let file = {
            use rustix::fs::{openat, Mode, OFlags};
            let mut directory = self
                .directory
                .try_clone()
                .map_err(|_| "cannot access module workspace")?;
            let mut components = name.split('/').peekable();
            while let Some(component) = components.next() {
                let flags = OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK
                    | if components.peek().is_some() {
                        OFlags::DIRECTORY
                    } else {
                        OFlags::empty()
                    };
                directory = File::from(
                    openat(&directory, component, flags, Mode::empty())
                        .map_err(|_| "cannot open module without following symlinks")?,
                );
            }
            directory
        };
        #[cfg(not(unix))]
        let file = {
            let mut path = self.root.clone();
            for component in name.split('/') {
                path.push(component);
                if std::fs::symlink_metadata(&path)
                    .map_err(|_| "cannot inspect module")?
                    .is_symlink()
                {
                    return Err("symlinked modules are forbidden".into());
                }
            }
            let path = path.canonicalize().map_err(|_| "cannot resolve module")?;
            if !path.starts_with(&self.root) {
                return Err("module escaped workspace".into());
            }
            File::open(path).map_err(|_| "cannot open module")?
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("module must be a regular file".into());
        }
        let mut bytes = Vec::new();
        file.take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "cannot read module")?;
        if bytes.len() > 2 * 1024 * 1024 {
            return Err("module exceeds 2 MiB".into());
        }
        String::from_utf8(bytes).map_err(|_| "module must be UTF-8".into())
    }
}
