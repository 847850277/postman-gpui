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
                let result = image.replace(package.path(), |target| {
                    let mut helper = unix_helper("appimage", target, package.directory.path());
                    for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "LD_LIBRARY_PATH"] {
                        helper.env_remove(key);
                    }
                    helper.spawn().map(|_| ())
                });
                if let Err(error) = result {
                    // A failed rollback must not drop the last copy of the original.
                    let backup = super::appimage::backup(package.path());
                    if !package.path.exists() && backup.exists() {
                        let _ = package.directory.keep();
                        bail!("Restart failed ({error}). Restore {}", backup.display());
                    }
                    return Err(error.into());
                }
                let _ = package.directory.keep();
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
    let mut command = unix_helper("macos", target, work);
    command.arg(staged);
    Ok(command)
}

fn unix_helper(kind: &str, target: &Path, work: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", include_str!("unix.sh"), "postman-gpui-update", kind])
        .arg(process::id().to_string())
        .arg(target)
        .arg(work);
    command
}

/// Only the replacement launched by the Unix helper receives a staging name.
/// Resolve it next to this installation, never accept an arbitrary path.
#[cfg(unix)]
pub fn confirm_startup() -> Result<()> {
    let mut args = env::args_os().skip(1);
    if !args
        .next()
        .is_some_and(|arg| arg == "--postman-update-startup")
    {
        return Ok(());
    }
    let name = args
        .next()
        .and_then(|s| s.into_string().ok())
        .context("Missing staging name")?;
    let target = match InstallPlan::detect() {
        InstallPlan::Mac(path) => path,
        InstallPlan::AppImage(image) => image.path,
        _ => bail!("Cannot confirm startup outside an installed application"),
    };
    acknowledge(&target, &name)
}

#[cfg(unix)]
fn acknowledge(target: &Path, name: &str) -> Result<()> {
    ensure!(
        name.strip_prefix(super::STAGING_PREFIX)
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())),
        "Invalid staging name"
    );
    let work = parent_of(target)?.join(name);
    ensure!(!work.is_symlink(), "Unexpected staging symlink");
    // The helper removes 'pending' on timeout, so exactly one side can claim it.
    fs::rename(work.join("pending"), work.join("ready"))?;
    Ok(())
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
    fn startup_can_only_claim_a_pending_update_next_to_the_installation() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Postman GPUI.app");
        let name = "postman-gpui-update-A1B2C3";
        let work = dir.path().join(name);
        fs::create_dir(&work).unwrap();
        assert!(acknowledge(&target, name).is_err()); // Timeout already claimed pending.
        fs::write(work.join("pending"), []).unwrap();
        assert!(acknowledge(&target, "postman-gpui-update-A1B2C3/.").is_err());
        assert!(acknowledge(&target, work.to_str().unwrap()).is_err());
        acknowledge(&target, name).unwrap();
        assert!(work.join("ready").exists());
        assert!(acknowledge(&target, name).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mac_helper_waits_for_startup_and_stops_unconfirmed_app_before_rollback() {
        for outcome in ["ready", "open-failed", "crash", "timeout", "stubborn"] {
            run_unix_helper("macos", outcome);
        }
    }

    #[cfg(unix)]
    #[test]
    fn appimage_helper_keeps_backup_until_ready_and_restores_on_exit_or_timeout() {
        for outcome in ["ready", "crash", "timeout", "stubborn"] {
            run_unix_helper("appimage", outcome);
        }
        #[cfg(target_os = "linux")]
        run_unix_helper("appimage", "fork");
    }

    #[cfg(unix)]
    fn run_unix_helper(kind: &str, outcome: &str) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        // macOS can terminate a standalone script with a .app bundle suffix.
        let target = dir.path().join(if kind == "macos" {
            "User's app $(false).app"
        } else {
            "User's app $(false).AppImage"
        });
        let work = tempfile::Builder::new()
            .prefix(super::super::STAGING_PREFIX)
            .tempdir_in(dir.path())
            .unwrap()
            .keep();
        let staged = work.join("Postman GPUI.app");
        let old = r#"#!/bin/sh
            if [ -f hung ]; then
                state=$(/bin/ps -p "$(cat hung)" -o stat=)
                case "$state" in ''|Z*) ;; *) echo running > overlap ;; esac
            fi
            echo old > reopened
        "#;
        let new = r#"#!/bin/sh
            [ "$1" = --postman-update-startup ] && [ -f "$2/pending" ] || exit 2
            [ -e "$2/previous.app" ] || [ -e "$2/previous.AppImage" ] || exit 3
            echo started > launched
            case "$OUTCOME" in
                ready) mv "$2/pending" "$2/ready" ;;
                crash) exit 1 ;;
                timeout|stubborn|fork)
                    if [ "$OUTCOME" = fork ] && [ -z "$3" ]; then
                        # Runtime exits, leaving a worker without the startup argument suffix.
                        "$0" "$@" worker &
                        exit 0
                    fi
                    echo $$ > hung
                    trap '
                        if [ -e "$2/previous.app" ] || [ -e "$2/previous.AppImage" ]; then
                            echo TERM > terminated
                        fi
                        if [ "$OUTCOME" = timeout ]; then exit 0; fi
                    ' TERM
                    # Ignore pending. Bound a broken helper test without masking a missed kill.
                    n=100
                    while [ "$n" -gt 0 ]; do sleep 0.1; n=$((n - 1)); done
                    echo missed > survived
                    ;;
            esac
        "#;
        let executable = |path: &Path, body| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let installed = if kind == "macos" {
            fs::create_dir(&target).unwrap();
            fs::create_dir(&staged).unwrap();
            executable(&target.join("postman-gpui"), old);
            executable(&staged.join("postman-gpui"), new);
            target.join("postman-gpui")
        } else {
            executable(&work.join("previous.AppImage"), old);
            executable(&target, new);
            target.clone()
        };
        // Like Launch Services, open succeeds even if the application then crashes.
        let open = r#"open_app() {
            if [ "$#" = 2 ]; then "$2/postman-gpui"; return; fi
            [ "$OUTCOME" != open-failed ] || return 1
            "$2/postman-gpui" "$4" "$5" &
        }
        "#;
        let script = include_str!("unix.sh")
            .replace("/usr/bin/open", "open_app")
            .replace("/usr/bin/osascript", "true")
            // Allow three seconds for the fixture to start under load, well
            // below the ten-second lifetime of a deliberately hung process.
            .replace("remaining=60", "remaining=15")
            .replace("sleep 1", "sleep 0.2");
        // Even a process with the same startup arguments is not our application.
        let mut unrelated = Command::new("/bin/sh")
            .args([
                "-c",
                "read line || exit 0",
                "unrelated",
                "--postman-update-startup",
            ])
            .arg(work.file_name().unwrap())
            .stdin(process::Stdio::piped())
            .spawn()
            .unwrap();
        let output = Command::new("/bin/sh")
            .current_dir(dir.path())
            .env("OUTCOME", outcome)
            .args(["-c", &format!("{open}{script}"), "test", kind, "99999999"])
            .arg(&target)
            .arg(&work)
            .arg(staged)
            .output()
            .unwrap();
        assert!(unrelated.wait().unwrap().success()); // wait closes the pipe
        let success = outcome == "ready";
        assert_eq!(output.status.success(), success, "{outcome}: {output:?}");
        assert_eq!(
            dir.path().join("launched").exists(),
            outcome != "open-failed"
        );
        assert_eq!(dir.path().join("reopened").exists(), !success);
        if matches!(outcome, "timeout" | "stubborn" | "fork") {
            assert!(
                dir.path().join("terminated").exists(),
                "{outcome}: {output:?}"
            );
            assert!(!dir.path().join("overlap").exists(), "{outcome}");
            assert!(!dir.path().join("survived").exists(), "{outcome}");
        }
        assert_eq!(
            fs::read_to_string(installed).unwrap(),
            if success { new } else { old }
        );
        assert!(!work.exists());
    }

    #[test]
    fn windows_checks_all_instances_before_silent_install_and_uses_installer_restart() {
        let script = include_str!("windows.ps1");
        let mut rest = script;
        for step in [
            "$parent.WaitForExit()",
            "Get-FileHash -Algorithm SHA256 -LiteralPath $installer",
            "GetProcessesByName('postman-gpui').Length -gt 0",
            "throw 'Another Postman GPUI instance",
            "Start-Process -FilePath $installer -ArgumentList '/S', '/R' -PassThru",
            "$process.WaitForExit()",
            "$process.ExitCode -ne 0",
        ] {
            rest = rest.split_once(step).expect(step).1;
        }
        assert!(!script.contains("LOCALAPPDATA"));
        assert!(!script.contains("Stop-Process"));
        assert_eq!(script.matches("Start-Process -FilePath").count(), 1);
    }
}
