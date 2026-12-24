use std::{
    fs,
    path::{Component, Path, PathBuf},
};

#[cfg(not(unix))]
use std::io::Write;
mod scan;
#[cfg(unix)]
mod unix;
pub(crate) use scan::MAX_PATH;

pub(crate) const FLOW_SUFFIXES: &[&str] = &[".http.yml", ".http.yaml", ".flow.yml", ".flow.yaml"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteMode {
    CreateOnly,
    CreateOrReplace,
    ReplaceExisting,
}

pub(crate) struct Workspace {
    #[cfg(unix)]
    directory: fs::File,
    root: PathBuf,
    publication: std::sync::Mutex<()>,
    pub loader: postman_flow::files::FileLoader,
}
impl Workspace {
    pub fn new(path: &Path) -> Result<Self, String> {
        let root = path
            .canonicalize()
            .map_err(|_| "cannot resolve MCP workspace root")?;
        if !root.is_dir() {
            return Err("MCP workspace root must be a directory".into());
        }
        #[cfg(unix)]
        let directory = fs::File::open(&root).map_err(|_| "cannot open workspace root")?;
        let loader = postman_flow::files::FileLoader::new(&root)?;
        Ok(Self {
            loader,
            root,
            publication: std::sync::Mutex::new(()),
            #[cfg(unix)]
            directory,
        })
    }
    fn path(&self, name: &str) -> Result<PathBuf, String> {
        let relative = Path::new(name);
        if name.is_empty() || relative.is_absolute() {
            return Err("path must be a non-empty relative path".into());
        }
        // Components normalizes interior '.' on some platforms. Check the spelling too.
        if (!cfg!(windows) && name.contains('\\'))
            || name
                .split(['/', '\\'])
                .any(|s| matches!(s, "." | "..") || s.contains(':'))
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(
                "path must not contain dot components, backslashes or platform prefixes".into(),
            );
        }
        if !FLOW_SUFFIXES.iter().any(|ext| name.ends_with(ext)) {
            return Err("path must end in .http.yml, .http.yaml, .flow.yml or .flow.yaml".into());
        }
        Ok(self.root.join(relative))
    }
    fn check_ancestors(&self, path: &Path) -> Result<(), String> {
        let mut current = self.root.clone();
        for part in path
            .strip_prefix(&self.root)
            .map_err(|_| "path escaped workspace")?
            .components()
        {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(m) if m.is_symlink() => {
                    return Err("refusing symlinked path inside MCP workspace".into())
                }
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) => return Err("cannot inspect flow path".into()),
            }
        }
        Ok(())
    }
    pub fn read(&self, name: &str) -> Result<String, String> {
        self.path(name)?;
        self.loader.read(name)
    }
    pub fn snapshot(
        &self,
        name: &str,
        budget: &mut postman_flow::files::ReadBudget,
    ) -> Result<postman_flow::files::SourceSnapshot, String> {
        self.path(name)?;
        self.loader.snapshot(name, budget)
    }
    pub fn write(&self, name: &str, yaml: &str, overwrite: bool) -> Result<(), String> {
        let path = self.path(name)?;
        let mode = if overwrite {
            WriteMode::CreateOrReplace
        } else {
            WriteMode::CreateOnly
        };
        self.publish(&path, yaml, mode, || Ok(()))
    }

    /// A patch may address a loaded .yml fragment. Never create a destination
    /// or its parents, and revalidate the snapshot after staging the new file.
    pub fn replace(
        &self,
        name: &str,
        yaml: &str,
        verify: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        let relative = postman_flow::files::relative_path(name)?;
        if self.loader.is_excluded(name) || !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            return Err("invalid patch destination".into());
        }
        let path = self.root.join(relative);
        self.publish(&path, yaml, WriteMode::ReplaceExisting, || {
            let metadata = fs::symlink_metadata(&path).map_err(|_| "patch target disappeared")?;
            if !metadata.is_file() || metadata.permissions().readonly() {
                return Err("patch requires a writable regular file".into());
            }
            verify()
        })
    }

    // Hold a stable object across both verification and rename. Locking the
    // destination itself would leave later writers locking a different inode.
    fn lock_publication(&self) -> Result<fs::File, String> {
        #[cfg(unix)]
        let lock = {
            use rustix::fs::{openat, Mode, OFlags};
            // Open a fresh description so dropping this file releases the lock
            // independently of our long-lived workspace descriptor.
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
            fs::File::from(
                openat(&self.directory, ".", flags, Mode::empty())
                    .map_err(|_| "cannot open workspace for locking")?,
            )
        };
        #[cfg(not(unix))]
        let lock = {
            use sha2::{Digest, Sha256};
            // Windows file locks need a regular file. Never unlink a lock
            // file while another process might still have its handle open.
            let key = Sha256::digest(self.root.to_string_lossy().to_lowercase().as_bytes());
            let path = std::env::temp_dir().join(format!("postman-flow-mcp-{key:x}.lock"));
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .map_err(|_| "cannot open workspace lock")?
        };
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => "workspace is busy, reread the source before retrying",
            fs::TryLockError::Error(_) => "cannot lock workspace for publication",
        })?;
        Ok(lock)
    }

    fn publish(
        &self,
        path: &Path,
        yaml: &str,
        mode: WriteMode,
        verify: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        // Serialize the final comparison and rename across concurrent tool calls.
        let _guard = self
            .publication
            .lock()
            .map_err(|_| "workspace writer unavailable")?;
        let _writer = self.lock_publication()?;
        self.check_ancestors(path)?;
        let recheck = || {
            self.check_ancestors(path)?;
            verify()
        };
        #[cfg(unix)]
        {
            unix::write(
                &self.directory,
                path.strip_prefix(&self.root).expect("validated path"),
                yaml,
                mode,
                recheck,
            )
        }
        #[cfg(not(unix))]
        {
            self.persist(path, yaml, mode, recheck)
        }
    }
    #[cfg(not(unix))]
    fn persist(
        &self,
        path: &Path,
        yaml: &str,
        mode: WriteMode,
        recheck: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        let parent = path.parent().expect("validated flow filename");
        if mode != WriteMode::ReplaceExisting {
            fs::create_dir_all(parent).map_err(|_| "cannot create workspace directory")?;
        }
        self.check_ancestors(path)?;
        if path.exists() && !path.is_file() {
            return Err("expected a regular flow file".into());
        }
        let mut file =
            tempfile::NamedTempFile::new_in(parent).map_err(|_| "cannot create flow file")?;
        file.write_all(yaml.as_bytes())
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| "cannot save flow file")?;
        recheck()?;
        // Publish a complete file atomically, including for concurrent create-only callers.
        let result = if mode != WriteMode::CreateOnly {
            file.persist(path)
        } else {
            file.persist_noclobber(path)
        };
        result.map(|_| ()).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                "flow already exists; pass overwrite=true to replace it".into()
            } else {
                "cannot persist flow file".into()
            }
        })
    }
}
