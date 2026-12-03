//! Resolve each component relative to a pinned directory descriptor. A rename
//! between validation and open cannot redirect a later open through a symlink.
use rustix::{
    fs::{linkat, mkdirat, openat, renameat, statat, unlinkat, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

fn parent<'a>(root: &File, path: &'a Path, create: bool) -> Result<(File, &'a OsStr), String> {
    let mut dir = root
        .try_clone()
        .map_err(|_| "cannot access workspace root")?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for component in path.parent().expect("relative filename").components() {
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
    Ok((dir, path.file_name().expect("relative filename")))
}

pub(super) fn read(root: &File, path: &Path) -> Result<File, String> {
    let (dir, name) = parent(root, path, false)?;
    let file = File::from(
        openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| "cannot open flow file")?,
    );
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("expected a regular flow file".into());
    }
    Ok(file)
}

pub(super) fn write(
    root: &File,
    path: &Path,
    yaml: &str,
    overwrite: bool,
    recheck: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let (dir, name) = parent(root, path, true)?;
    recheck()?;
    match statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile => {
            return Err("expected a regular flow file".into())
        }
        Err(e) if e != Errno::NOENT => return Err("cannot inspect destination".into()),
        _ => (),
    }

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
            .and_then(|_| file.sync_all())
            .map_err(|_| "cannot save flow file")?;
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
