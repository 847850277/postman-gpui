use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

#[cfg(not(unix))]
use std::io::Write;
#[cfg(unix)]
mod unix;

pub(crate) struct Workspace {
    #[cfg(unix)]
    directory: fs::File,
    root: PathBuf,
    modules: postman_flow::multi::ModuleWorkspace,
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
        let modules = postman_flow::multi::ModuleWorkspace::new(&root)?;
        Ok(Self {
            modules,
            root,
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
        if ![".http.yml", ".http.yaml", ".flow.yml", ".flow.yaml"]
            .iter()
            .any(|ext| name.ends_with(ext))
        {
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
        let path = self.path(name)?;
        self.check_ancestors(&path)?;
        #[cfg(unix)]
        let file = unix::read(
            &self.directory,
            path.strip_prefix(&self.root).expect("validated path"),
        )?;
        #[cfg(not(unix))]
        let file = {
            let path = path
                .canonicalize()
                .map_err(|_| "cannot resolve flow path")?;
            if !path.starts_with(&self.root) || !path.is_file() {
                return Err("expected a regular file in the workspace".into());
            }
            fs::File::open(path).map_err(|_| "cannot open flow file")?
        };
        let mut bytes = vec![];
        file.take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "cannot read flow file")?;
        String::from_utf8(bytes).map_err(|_| "flow file must contain UTF-8".into())
    }
    pub fn write(&self, name: &str, yaml: &str, overwrite: bool) -> Result<(), String> {
        let path = self.path(name)?;
        self.check_ancestors(&path)?;
        #[cfg(unix)]
        {
            unix::write(
                &self.directory,
                path.strip_prefix(&self.root).expect("validated path"),
                yaml,
                overwrite,
                || self.check_ancestors(&path),
            )
        }
        #[cfg(not(unix))]
        {
            self.publish(&path, yaml, overwrite)
        }
    }
    #[cfg(not(unix))]
    fn publish(&self, path: &Path, yaml: &str, overwrite: bool) -> Result<(), String> {
        let parent = path.parent().expect("validated flow filename");
        fs::create_dir_all(parent).map_err(|_| "cannot create workspace directory")?;
        self.check_ancestors(&path)?;
        if path.exists() && !path.is_file() {
            return Err("expected a regular flow file".into());
        }
        let mut file =
            tempfile::NamedTempFile::new_in(parent).map_err(|_| "cannot create flow file")?;
        file.write_all(yaml.as_bytes())
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| "cannot save flow file")?;
        self.check_ancestors(&path)?;
        // Publish a complete file atomically, including for concurrent create-only callers.
        let result = if overwrite {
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

impl postman_flow::multi::ModuleResolver for Workspace {
    fn read_module(&self, name: &str) -> Result<String, String> {
        postman_flow::multi::ModuleResolver::read_module(&self.modules, name)
    }
}
