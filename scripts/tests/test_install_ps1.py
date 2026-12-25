"""Offline tests for the PowerShell installer, including its piped invocation."""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

INSTALLER = Path(__file__).resolve().parents[2] / "install.ps1"
PWSH = shutil.which("pwsh")
WINDOWS_POWERSHELL = shutil.which("powershell.exe") if os.name == "nt" else None
ASSET = "postman-g-windows-x86_64.zip"
LATEST = "https://api.github.com/repos/847850277/postman-gpui/releases/latest"
DOWNLOAD = "https://github.com/847850277/postman-gpui/releases/download"
TAG = "v1.2.3-rc.1"

# Only substitute the two network calls. The actual PowerShell parser, hashing,
# ZIP reader, staging, replacement and cleanup all run against temporary files.
HARNESS = r"""
$ErrorActionPreference = 'Stop'
$WarningPreference = 'Stop'
$calls = [IO.Path]::Combine($PWD.Path, 'calls.txt')
function Invoke-RestMethod {
    param($Uri, [switch]$UseBasicParsing)
    [IO.File]::AppendAllText($calls, $Uri + [Environment]::NewLine)
    return @{tag_name = $env:LATEST_TAG}
}
function Invoke-WebRequest {
    param($Uri, $OutFile, [switch]$UseBasicParsing)
    [IO.File]::AppendAllText($calls, $Uri + [Environment]::NewLine)
    $name = ($Uri -split '/')[-1]
    if ($name -eq $env:FAIL_DOWNLOAD) { throw 'Download failed' }
    [IO.File]::Copy([IO.Path]::Combine($PWD.Path, $name), $OutFile)
}
if ($env:TEST_NO_AUTOLOAD -eq '1') {
    $env:PSModulePath = ''
    $PSModuleAutoLoadingPreference = 'None'
    & ([scriptblock]::Create([IO.File]::ReadAllText($env:INSTALLER)))
} else {
    Get-Content -Raw -LiteralPath $env:INSTALLER | Invoke-Expression
}
"""


class PowerShellContractTests(unittest.TestCase):
    def test_release_and_integrity_checks_precede_installation(self):
        source = INSTALLER.read_text(encoding="utf-8")
        self.assertEqual(source.count("/latest"), 1)
        self.assertIn("$env:POSTMAN_VERSION", source)
        self.assertIn("$env:POSTMAN_INSTALL_DIR", source)
        self.assertIn(ASSET, source)
        self.assertNotIn("Get-FileHash", source)
        self.assertIn("[System.Security.Cryptography.SHA256]::Create()", source)
        self.assertIn("[System.IO.File]::OpenRead($archive)", source)
        self.assertLess(source.index("ComputeHash($stream)"), source.index("$stream.Dispose()"))
        self.assertLess(source.index("$stream.Dispose()"), source.index("SHA256 mismatch"))
        self.assertLess(source.index("$sha256.Dispose()"), source.index("SHA256 mismatch"))
        self.assertLess(source.index("SHA256 mismatch"), source.index("ZipFile]::OpenRead("))
        self.assertLess(source.index("::ExtractToFile("), source.index("::Replace("))
        self.assertNotIn("Expand-Archive", source)


@unittest.skipUnless(PWSH or WINDOWS_POWERSHELL, "PowerShell is required for Windows installer integration tests")
class PowerShellInstallerTests(unittest.TestCase):
    shell = PWSH or WINDOWS_POWERSHELL

    @classmethod
    def setUpClass(cls):
        version = subprocess.check_output(
            [cls.shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "$PSVersionTable.PSVersion.ToString()"],
            text=True, timeout=30,
        )
        print(f"Testing {Path(cls.shell).name} {version.strip()}", flush=True)

    def run_installer(self, *, version=TAG, latest=TAG, checksum=None, fail="", in_path=False,
                      member="postman-g.exe", extra=False, symlink=False, existing=True,
                      blocked=False, cleanup_error=False, no_autoload=False):
        temp = tempfile.TemporaryDirectory(prefix="postman windows ")
        self.addCleanup(temp.cleanup)
        root = Path(temp.name).resolve()
        work = root / "tmp"
        work.mkdir()
        dest = root / "CLI [tools]" if existing else root / "postman-g" / "bin"
        target = dest / "postman-g.exe"
        if existing:
            dest.mkdir()
            if blocked:
                target.mkdir()
            else:
                target.write_bytes(b"old")

        with zipfile.ZipFile(root / ASSET, "w") as archive:
            entry = zipfile.ZipInfo(member)
            if symlink:
                entry.external_attr = 0o120777 << 16
            archive.writestr(entry, b"new")
            if extra:
                archive.writestr("../escaped.exe", b"unexpected")
        digest = hashlib.sha256((root / ASSET).read_bytes()).hexdigest()
        manifest = checksum(digest) if checksum else f"{digest}  ./{ASSET}\r\n"
        (root / "SHA256SUMS").write_bytes(manifest.encode("ascii"))

        installer = INSTALLER
        if cleanup_error:
            # Inject just the two I/O failures. Open handles do not prevent unlinking on Unix.
            installer = root / "install.ps1"
            script = INSTALLER.read_text(encoding="utf-8")
            script = script.replace("[IO.File]::Delete($staged)", "throw 'staging file locked'")
            script = script.replace("[IO.Directory]::Delete($work, $true)", "throw 'work directory locked'")
            installer.write_text(script, encoding="utf-8")

        # Keep SystemRoot and let each engine build its own module search path.
        # The parent CI shell may be a different PowerShell version.
        env = {key: value for key, value in os.environ.items() if key.upper() != "PSMODULEPATH"}
        env.update(INSTALLER=str(installer), LATEST_TAG=latest, FAIL_DOWNLOAD=fail,
                   TEST_NO_AUTOLOAD="1" if no_autoload else "0",
                   PROCESSOR_ARCHITECTURE="AMD64", LOCALAPPDATA=str(root), TMPDIR=str(work),
                   TMP=str(work), TEMP=str(work), POSTMAN_VERSION=version,
                   POSTMAN_INSTALL_DIR=dest.name if existing else "")
        if in_path:
            env["PATH"] = str(dest) + os.pathsep + env["PATH"]
        result = subprocess.run(
            [self.shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", HARNESS],
            env=env, cwd=root, capture_output=True, text=True, timeout=30,
        )
        log = root / "calls.txt"
        calls = log.read_text(encoding="utf-8-sig").splitlines() if log.exists() else []
        self.assertEqual(len(list(work.glob("postman-g-*"))), int(cleanup_error), result.stderr)
        self.assertEqual(len(list(dest.glob(".postman-g.*"))), int(cleanup_error and blocked), result.stderr)
        self.assertFalse((root / "escaped.exe").exists())
        if result.returncode:
            self.assertNotIn("Successfully installed", result.stdout)
            if blocked:
                self.assertTrue(target.is_dir())
            elif existing:
                self.assertEqual(target.read_bytes(), b"old")
            else:
                self.assertFalse(target.exists())
        else:
            self.assertEqual(target.read_bytes(), b"new")
            self.assertIn(str(target), result.stdout)
        return result, calls

    def test_latest_once_and_default_directory(self):
        result, calls = self.run_installer(version="", existing=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls, [LATEST, f"{DOWNLOAD}/{TAG}/{ASSET}", f"{DOWNLOAD}/{TAG}/SHA256SUMS"])
        self.assertIn("user PATH", result.stdout)

    def test_install_without_module_autoload_or_search_path(self):
        result, _ = self.run_installer(version="", existing=False, no_autoload=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified SHA256", result.stdout, result.stderr)
        self.assertIn("Successfully installed", result.stdout)

    def test_pinned_prerelease_replaces_existing_binary_in_literal_relative_path(self):
        result, calls = self.run_installer(in_path=True, checksum=lambda h: f"{h.upper()} *{ASSET}\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls, [f"{DOWNLOAD}/{TAG}/{ASSET}", f"{DOWNLOAD}/{TAG}/SHA256SUMS"])
        self.assertNotIn("user PATH", result.stdout)

    def test_invalid_tags_stop_before_asset_requests(self):
        for version, latest in [("1.2.3", TAG), ("v1.2.3/other", TAG), ("", "v1.2.3\n")]:
            with self.subTest(version=version, latest=latest):
                result, calls = self.run_installer(version=version, latest=latest)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [] if version else [LATEST])

    def test_rejects_missing_malformed_duplicate_and_mismatched_checksums(self):
        for template in (
            "{h}  other.zip", "{h}  ./{a}\n{h} *{a}", "{h}  {a}\nbad  {a}",
            "Z" * 64 + "  {a}", "a" * 63 + "  {a}", "0" * 64 + "  {a}", "{h}  {a} extra",
        ):
            with self.subTest(template=template):
                result, _ = self.run_installer(checksum=lambda h: template.format(h=h, a=ASSET))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("SHA256", result.stderr)
                self.assertNotIn("Verified SHA256", result.stdout)

    def test_download_errors_preserve_existing_executable(self):
        for failure in (ASSET, "SHA256SUMS"):
            with self.subTest(failure=failure):
                result, _ = self.run_installer(fail=failure)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Download failed", result.stderr)

    def test_staging_is_cleaned_up_if_destination_is_a_directory(self):
        result, _ = self.run_installer(blocked=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Verified SHA256", result.stdout, result.stderr)

    def test_cleanup_warning_preserves_success_and_path_hint(self):
        result, _ = self.run_installer(cleanup_error=True, no_autoload=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Could not remove temporary directory", result.stdout)
        self.assertIn("Successfully installed", result.stdout)
        self.assertIn("user PATH", result.stdout)

    def test_cleanup_warnings_preserve_original_error(self):
        result, _ = self.run_installer(blocked=True, cleanup_error=True, no_autoload=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Could not remove staging file", result.stdout)
        self.assertIn("Could not remove temporary directory", result.stdout)
        self.assertIn("Move", result.stderr)

    def test_rejects_non_root_extra_and_link_entries_after_verification(self):
        for options in ({"member": "../postman-g.exe"}, {"extra": True}, {"symlink": True}):
            with self.subTest(options=options):
                result, _ = self.run_installer(**options)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Verified SHA256", result.stdout, result.stderr)


# Exercise Windows PowerShell 5.1 as well when PowerShell 7 is on the runner.
if PWSH and WINDOWS_POWERSHELL:
    class WindowsPowerShell51InstallerTests(PowerShellInstallerTests):
        shell = WINDOWS_POWERSHELL
