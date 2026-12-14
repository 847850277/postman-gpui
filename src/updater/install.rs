//! Prepare everything that can fail before requesting a normal, save-aware quit.
//! Only hand off ownership of staging files after the helper has started.
use super::{Package, Progress, Release, VerifiedPackage};
use anyhow::{bail, ensure, Context, Result};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
};
use tempfile::TempDir;

#[derive(Clone, Debug)]
pub(crate) enum InstallPlan {
    Mac(PathBuf),
    Windows,
    #[cfg(unix)]
    AppImage(super::appimage::AppImage),
    Manual(Package),
    Unsupported,
}

pub(crate) enum Prepared {
    Downloaded(PathBuf),
    Helper(Box<Command>, TempDir),
    #[cfg(unix)]
    AppImage(super::appimage::AppImage, VerifiedPackage),
}

fn mac_bundle(exe: &Path) -> Option<&Path> {
    let bundle = exe.ancestors().nth(3)?;
    let packaged = bundle.extension()? == "app" && exe.ends_with("Contents/MacOS/postman-gpui");
    packaged.then_some(bundle)
}

#[cfg(unix)]
fn running_image() -> Option<super::appimage::AppImage> {
    let image = super::appimage::AppImage::detect(
        &env::current_exe().ok()?,
        Path::new(&env::var_os("APPDIR")?),
        Path::new(&env::var_os("APPIMAGE")?),
    )?;
    // The runtime preserves the original invocation, which can be a symlink
    // or a relative path based on OWD. A bare name was resolved via PATH.
    if let Some(argv) = env::var_os("ARGV0").map(PathBuf::from) {
        let invoked = if argv.is_absolute() {
            argv
        } else if argv.components().count() > 1 {
            PathBuf::from(env::var_os("OWD")?).join(argv)
        } else {
            return Some(image);
        };
        if invoked.canonicalize().ok()? != image.path {
            return None;
        }
    }
    Some(image)
}

impl InstallPlan {
    pub fn detect() -> Self {
        match (env::consts::OS, env::consts::ARCH) {
            ("macos", _) => env::current_exe()
                .ok()
                .as_deref()
                .and_then(mac_bundle)
                .map(|path| Self::Mac(path.to_owned()))
                .unwrap_or(Self::Manual(Package::MacApp)),
            ("windows", "x86_64") => Self::Windows,
            ("linux", "x86_64") => {
                #[cfg(unix)]
                if let Some(image) = running_image() {
                    return Self::AppImage(image);
                }
                Self::Manual(Package::Deb)
            }
            _ => Self::Unsupported,
        }
    }

    pub async fn prepare(
        self,
        release: &Release,
        mut report: impl FnMut(Progress),
    ) -> Result<Prepared> {
        ensure!(release.is_newer(), "This version is already installed");
        let (kind, parent) = match &self {
            Self::Mac(path) => (Package::MacApp, parent_of(path)?),
            Self::Windows => (Package::Windows, env::temp_dir()),
            #[cfg(unix)]
            Self::AppImage(image) => (Package::AppImage, parent_of(&image.path)?),
            Self::Manual(kind) => {
                let dirs = directories::UserDirs::new().context("Home directory unavailable")?;
                let path = dirs
                    .download_dir()
                    .map(Path::to_owned)
                    .unwrap_or_else(|| dirs.home_dir().join("Downloads"));
                fs::create_dir_all(&path)?;
                (*kind, path)
            }
            Self::Unsupported => bail!("No desktop package for this architecture"),
        };
        let package = release.download(kind, &parent, &mut report).await?;
        report(Progress::Preparing);
        let helper = match self {
            Self::Mac(target) => mac_helper(&target, &package)?,
            Self::Windows => windows_helper(&package)?,
            #[cfg(unix)]
            Self::AppImage(image) => return Ok(Prepared::AppImage(image, package)),
            Self::Manual(_) => {
                let _ = package.directory.keep();
                return Ok(Prepared::Downloaded(package.path));
            }
            Self::Unsupported => unreachable!(),
        };
        Ok(Prepared::Helper(Box::new(helper), package.directory))
    }
}

fn parent_of(path: &Path) -> Result<PathBuf> {
    Ok(path.parent().context("Invalid install path")?.to_owned())
}

impl Prepared {
    pub fn install(self) -> Result<()> {
        match self {
            Self::Downloaded(_) => bail!("Install this download manually"),
            Self::Helper(mut command, directory) => {
                command.spawn().context("Cannot start the update helper")?;
                let _ = directory.keep();
            }
            #[cfg(unix)]
            Self::AppImage(image, package) => {
                if let Err(error) = image.restart(package.path()) {
                    // A failed rollback must not drop the last copy of the original.
                    let backup = super::appimage::backup(package.path());
                    if !package.path.exists() && backup.exists() {
                        let _ = package.directory.keep();
                        bail!("Restart failed ({error}). Restore {}", backup.display());
                    }
                    return Err(error.into());
                }
            }
        }
        Ok(())
    }
}

fn validate_bundle(bundle: &Path) -> Result<()> {
    let exe = bundle.join("Contents/MacOS/postman-gpui");
    let plist = bundle.join("Contents/Info.plist");
    for path in [
        bundle.to_owned(),
        bundle.join("Contents"),
        bundle.join("Contents/MacOS"),
        exe.clone(),
        plist.clone(),
    ] {
        ensure!(!path.is_symlink(), "Unexpected symbolic link in app bundle");
    }
    ensure!(exe.is_file(), "Missing application executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            exe.metadata()?.permissions().mode() & 0o111 != 0,
            "The application binary is not executable"
        );
    }
    let output = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :CFBundleIdentifier"])
        .arg(plist)
        .output()?;
    let identifier = String::from_utf8_lossy(&output.stdout);
    ensure!(
        output.status.success() && identifier.trim() == "io.github.847850277.postman-gpui",
        "Unexpected application identifier"
    );
    Ok(())
}

fn mac_helper(target: &Path, package: &VerifiedPackage) -> Result<Command> {
    validate_bundle(target)?;
    let work = package.directory.path();
    let unpacked = work.join("unpacked");
    fs::create_dir(&unpacked)?;
    // macOS ships bsdtar. Its default extraction rejects .. and symlink traversal.
    let output = Command::new("/usr/bin/tar")
        .arg("-xf")
        .arg(package.path())
        .arg("-C")
        .arg(&unpacked)
        .output()?;
    ensure!(
        output.status.success(),
        "Cannot unpack application: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut apps = fs::read_dir(unpacked)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    apps.retain(|p| p.extension().is_some_and(|ext| ext == "app"));
    ensure!(apps.len() == 1, "Expected one application in the archive");
    let staged = &apps[0];
    validate_bundle(staged)?;
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", include_str!("macos.sh"), "postman-gpui-update"])
        .arg(process::id().to_string())
        .arg(target)
        .arg(staged)
        .arg(work);
    Ok(command)
}

fn windows_helper(package: &VerifiedPackage) -> Result<Command> {
    let root = env::var_os("SystemRoot").context("Cannot locate Windows PowerShell")?;
    let shell = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(shell);
    // Paths are data even when they contain spaces, quotes or PowerShell syntax.
    command
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
        .arg(include_str!("windows.ps1"))
        .env("POSTMAN_UPDATE_PID", process::id().to_string())
        .env("POSTMAN_UPDATE_INSTALLER", package.path())
        .env("POSTMAN_UPDATE_SHA256", &package.digest);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_packaged_macos_executable_can_replace_a_bundle() {
        let path = Path::new("/Applications/Postman GPUI.app/Contents/MacOS/postman-gpui");
        let bundle = Path::new("/Applications/Postman GPUI.app");
        assert_eq!(mac_bundle(path), Some(bundle));
        assert!(mac_bundle(Path::new("/target/debug/postman-gpui")).is_none());
        assert!(mac_bundle(&bundle.join("Contents/MacOS/other")).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn mac_helper_handles_spaces_and_quotes_and_rolls_back_a_failed_open() {
        for (open, expected) in [("true", "new"), ("false", "old")] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("User's app $(false).app");
            let work = dir.path().join("private stage");
            let staged = work.join("Postman GPUI.app");
            for (path, content) in [(&target, "old"), (&staged, "new")] {
                fs::create_dir_all(path).unwrap();
                fs::write(path.join("version"), content).unwrap();
            }
            let script = include_str!("macos.sh")
                .replace("/usr/bin/open", open)
                .replace("/usr/bin/osascript", "true");
            let status = Command::new("/bin/sh")
                .args(["-c", &script, "test", "99999999"])
                .arg(&target)
                .arg(staged)
                .arg(&work)
                .status()
                .unwrap();
            assert_eq!(status.success(), open == "true");
            assert_eq!(
                fs::read_to_string(target.join("version")).unwrap(),
                expected
            );
            assert!(!work.exists());
        }
    }

    #[test]
    fn windows_waits_for_exit_then_verifies_installs_and_restarts() {
        let script = include_str!("windows.ps1");
        let mut rest = script;
        for step in [
            "WaitForExit()",
            "Get-FileHash -Algorithm SHA256 -LiteralPath $installer",
            "Start-Process -FilePath $installer -ArgumentList '/S' -Wait -PassThru",
            "$process.ExitCode -ne 0",
            r"Postman GPUI\postman-gpui.exe",
            "Start-Process -FilePath $application",
        ] {
            rest = rest.split_once(step).expect(step).1;
        }
    }
}
