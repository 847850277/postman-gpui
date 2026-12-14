//! Stage beside the running AppImage so rename is atomic even when /tmp is
//! mounted on another device. Keep a hard link until the new process starts.
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug)]
pub(crate) struct AppImage {
    pub path: PathBuf,
    identity: (u64, u64),
}

pub(super) fn backup(package: &Path) -> PathBuf {
    package.with_file_name("previous.AppImage")
}

fn metadata(path: &Path) -> io::Result<Metadata> {
    let info = path.symlink_metadata()?;
    if info.is_file() {
        let mut header = [0; 11];
        File::open(path)?.read_exact(&mut header)?;
        if header.starts_with(b"\x7fELF") && header[8..] == *b"AI\x02" {
            return Ok(info);
        }
    }
    Err(io::Error::other("Expected a type 2 AppImage"))
}

impl AppImage {
    pub fn detect(exe: &Path, appdir: &Path, image: &Path) -> Option<Self> {
        // A process started from another AppImage can inherit both variables.
        // Check the packaged entry point as well as the outer runtime.
        if !appdir.is_absolute()
            || !image.is_absolute()
            || exe.canonicalize().ok()? != appdir.canonicalize().ok()?.join("usr/bin/postman-gpui")
        {
            return None;
        }
        let path = image.canonicalize().ok()?;
        let info = metadata(&path).ok()?;
        (info.mode() & 0o111 != 0).then_some(Self {
            path,
            identity: (info.dev(), info.ino()),
        })
    }

    pub fn restart(&self, package: &Path) -> io::Result<()> {
        self.replace(package, |path| {
            let mut command = Command::new(path);
            for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "LD_LIBRARY_PATH"] {
                command.env_remove(key);
            }
            command.spawn().map(|_| ())
        })
    }

    fn replace(
        &self,
        package: &Path,
        launch: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let original = metadata(&self.path)?;
        if (original.dev(), original.ino()) != self.identity {
            return Err(io::Error::other(
                "AppImage changed. Check for updates again.",
            ));
        }
        metadata(package)?;
        fs::set_permissions(package, fs::Permissions::from_mode(original.mode() & 0o777))?;
        let backup = backup(package);
        fs::hard_link(&self.path, &backup)?;
        fs::rename(package, &self.path)?;
        if let Err(error) = launch(&self.path) {
            fs::rename(backup, &self.path)?;
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let image = root.join("Postman's test.AppImage");
        let mount = root.join(".mount-test");
        let exe = mount.join("usr/bin/postman-gpui");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "binary").unwrap();
        fs::write(&image, b"\x7fELF1234AI\x02-old").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o751)).unwrap();
        (image, mount, exe)
    }

    #[test]
    fn inherited_environment_and_invalid_images_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (image, mount, exe) = fixture(dir.path());
        assert!(AppImage::detect(&exe, &mount, &image).is_some());
        assert!(AppImage::detect(&image, &mount, &image).is_none());
        assert!(AppImage::detect(&exe, dir.path(), &image).is_none());
        fs::write(&image, b"not an AppImage").unwrap();
        assert!(AppImage::detect(&exe, &mount, &image).is_none());
    }

    #[test]
    fn atomic_replacement_preserves_permissions_and_refuses_a_stale_target() {
        let dir = tempfile::tempdir().unwrap();
        let (image, mount, exe) = fixture(dir.path());
        let target = AppImage::detect(&exe, &mount, &image).unwrap();
        let new = dir.path().join("new.AppImage");
        let bytes = b"\x7fELF1234AI\x02-new";
        fs::write(&new, bytes).unwrap();
        target
            .replace(&new, |path| {
                assert_eq!(fs::read(path)?, bytes);
                assert_eq!(path.metadata()?.mode() & 0o777, 0o751);
                Ok(())
            })
            .unwrap();
        assert!(!new.exists());
        fs::write(&new, b"\x7fELF1234AI\x02-other").unwrap();
        assert!(target.replace(&new, |_| panic!()).is_err());
        assert_eq!(fs::read(image).unwrap(), bytes);
    }

    #[test]
    fn failed_restart_restores_the_previous_image() {
        let dir = tempfile::tempdir().unwrap();
        let (image, mount, exe) = fixture(dir.path());
        let target = AppImage::detect(&exe, &mount, &image).unwrap();
        let new = dir.path().join("new.AppImage");
        fs::write(&new, b"\x7fELF1234AI\x02-new").unwrap();
        let error = target
            .replace(&new, |_| Err(io::Error::other("failed launch")))
            .unwrap_err();
        assert_eq!(error.to_string(), "failed launch");
        assert_eq!(fs::read(image).unwrap(), b"\x7fELF1234AI\x02-old");
    }
}
