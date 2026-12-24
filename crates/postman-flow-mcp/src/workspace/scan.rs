//! Bound directory work independently of the number of matching flow files.
use super::{Path, Workspace};
use postman_flow::files::relative_path;

const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 12;
pub(crate) const MAX_PATH: usize = 1024;

#[derive(Default)]
pub(crate) struct Scan {
    pub paths: Vec<String>,
    pub truncated: bool,
    pub inaccessible: usize,
    visited: usize,
}

impl Workspace {
    pub fn scan(&self, directory: Option<&str>) -> Result<Scan, String> {
        let base = match directory {
            Some(value) if value.len() <= MAX_PATH => relative_path(value)?,
            Some(_) => return Err("directory is too long".into()),
            None => Path::new(""),
        };
        if base.components().count() > MAX_DEPTH {
            return Err("directory exceeds the workspace depth limit".into());
        }
        let mut scan = Scan::default();
        let mut pending = vec![directory.unwrap_or_default().to_owned()];
        while let Some(parent) = pending.pop() {
            if scan.visited == MAX_ENTRIES {
                scan.truncated = true;
                break;
            }
            let path = Path::new(&parent);
            let children = match self.children(path, &mut scan) {
                Ok(entries) => entries,
                Err(_) if path == base => return Err("cannot open workspace directory".into()),
                Err(_) => {
                    scan.inaccessible += 1;
                    continue;
                }
            };
            let mut dirs = Vec::new();
            for (name, is_dir) in children {
                let child = if parent.is_empty() {
                    name
                } else {
                    format!("{parent}/{name}")
                };
                if child.len() > MAX_PATH || relative_path(&child).is_err() {
                    scan.truncated = true;
                } else if is_dir {
                    if path.components().count() >= MAX_DEPTH {
                        scan.truncated = true;
                    } else {
                        dirs.push(child);
                    }
                } else if self.path(&child).is_ok() && !self.loader.is_excluded(&child) {
                    scan.paths.push(child);
                }
            }
            dirs.sort_unstable_by(|a, b| b.cmp(a));
            pending.extend(dirs);
        }
        scan.paths.sort_unstable();
        Ok(scan)
    }

    #[cfg(unix)]
    fn children(&self, path: &Path, scan: &mut Scan) -> Result<Vec<(String, bool)>, String> {
        use rustix::fs::{statat, AtFlags, Dir, FileType};
        let dir = super::unix::directory(&self.directory, path, false)?;
        let entries = Dir::read_from(&dir).map_err(|_| "cannot list workspace directory")?;
        let mut children = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| "cannot read directory entry")?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            if !scan.visit() {
                break;
            }
            let Ok(name) = name.to_str() else { continue };
            // d_type may be unknown. Never follow a link to classify a child.
            match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)
                .map(|s| FileType::from_raw_mode(s.st_mode))
            {
                Ok(FileType::Directory) => children.push((name.into(), true)),
                Ok(FileType::RegularFile) => children.push((name.into(), false)),
                Err(_) => scan.inaccessible += 1,
                _ => (),
            }
        }
        Ok(children)
    }

    #[cfg(not(unix))]
    fn children(&self, path: &Path, scan: &mut Scan) -> Result<Vec<(String, bool)>, String> {
        let full = self.root.join(path);
        self.check_ancestors(&full)?;
        let full = full
            .canonicalize()
            .map_err(|_| "cannot resolve directory")?;
        if !full.starts_with(&self.root) {
            return Err("directory escaped workspace".into());
        }
        let mut children = Vec::new();
        for entry in std::fs::read_dir(full).map_err(|_| "cannot list workspace directory")? {
            if !scan.visit() {
                break;
            }
            let Ok((name, ty)) = entry.and_then(|e| Ok((e.file_name(), e.file_type()?))) else {
                scan.inaccessible += 1;
                continue;
            };
            if ty.is_file() || ty.is_dir() {
                if let Ok(name) = name.into_string() {
                    children.push((name, ty.is_dir()));
                }
            }
        }
        Ok(children)
    }
}

impl Scan {
    fn visit(&mut self) -> bool {
        if self.visited == MAX_ENTRIES {
            self.truncated = true;
            return false;
        }
        self.visited += 1;
        true
    }
}
