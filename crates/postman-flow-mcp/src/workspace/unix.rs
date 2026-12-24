//! Resolve each component relative to a pinned directory descriptor. A rename
//! between validation and open cannot redirect a later open through a symlink.
use super::WriteMode;
use rustix::{
    fs::{linkat, mkdirat, openat, renameat, statat, unlinkat, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use std::{
    fs::File,
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) fn directory(root: &File, path: &Path, create: bool) -> Result<File, String> {
    let mut dir = root
        .try_clone()
        .map_err(|_| "cannot access workspace root")?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for component in path.components() {
        let name = component.as_os_str();
        let mut child = openat(&dir, name, flags, Mode::empty());
        if matches!(child, Err(Errno::NOENT)) && create {
            match mkdirat(&dir, name, Mode::from_bits_truncate(0o755)) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(_) => return Err("cannot create workspace directory".into()),
            }
            child = openat(&dir, name, flags, Mode::empty());
        }
        dir = child
            .map(File::from)
            .map_err(|_| "cannot open workspace directory without following symlinks")?;
    }
    Ok(dir)
}

pub(super) fn write(
    root: &File,
    path: &Path,
    yaml: &str,
    mode: WriteMode,
    recheck: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let overwrite = mode != WriteMode::CreateOnly;
    let create = mode != WriteMode::ReplaceExisting;
    let dir = directory(root, path.parent().expect("relative filename"), create)?;
    let name = path.file_name().expect("relative filename");
    let permissions = match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile => {
            return Err("expected a regular flow file".into())
        }
        Err(e) if !create || e != Errno::NOENT => return Err("cannot inspect destination".into()),
        Ok(stat) if mode == WriteMode::ReplaceExisting => {
            Some(Mode::from_raw_mode(stat.st_mode & 0o777))
        }
        _ => None,
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stage = format!(
        ".flow-mcp-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let mut file = File::from(
        openat(
            &dir,
            stage.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(|_| "cannot create staged flow file")?,
    );
    let result = (|| -> Result<(), String> {
        file.write_all(yaml.as_bytes())
            .map_err(|_| "cannot save flow file")?;
        if let Some(permissions) = permissions {
            rustix::fs::fchmod(&file, permissions)
                .map_err(|_| "cannot preserve flow file permissions")?;
        }
        file.sync_all().map_err(|_| "cannot save flow file")?;
        recheck()?;
        if overwrite {
            renameat(&dir, stage.as_str(), &dir, name)
        } else {
            linkat(&dir, stage.as_str(), &dir, name, AtFlags::empty())
        }
        .map_err(|e| {
            if e == Errno::EXIST {
                "flow already exists; pass overwrite=true to replace it"
            } else {
                "cannot persist flow file"
            }
        })?;
        Ok(())
    })();
    if !overwrite || result.is_err() {
        let _ = unlinkat(&dir, stage.as_str(), AtFlags::empty());
    }
    result
}
