from __future__ import annotations

import argparse
import hashlib
import importlib.util
import io
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import tarfile
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock
from urllib.parse import unquote, urlsplit


SCRIPT_PATH = Path(__file__).resolve().parents[1] / "release.py"
SPEC = importlib.util.spec_from_file_location("postman_gpui_release", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)


def markdown_lines(path: Path):
    """Skip fenced examples, including shell comments that resemble headings."""
    fenced = False
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if line.lstrip().startswith("```"):
            fenced = not fenced
        elif not fenced:
            yield number, line


def heading_slugs(path: Path) -> set[str]:
    """GitHub slugs for the plain ATX headings used by the documentation."""
    slugs = set()
    for _, line in markdown_lines(path):
        if heading := re.match(r"^#{1,6}\s+(.+)", line):
            # Removing '&' leaves two spaces in "macOS & Linux". Keep both hyphens.
            title = re.sub(r"[^\w -]", "", heading[1].strip().lower())
            slugs.add(title.replace(" ", "-"))
    return slugs


def broken_links(root: Path) -> list[str]:
    """Local links in the documentation whose target or heading is missing."""
    docs = root / "docs"
    contributing = root / "CONTRIBUTING.md"
    workflow = root / ".github/workflows/release.yml"
    crate_readmes = sorted(root.glob("crates/*/README.md"))
    sources = [
        root / "README.md", root / "README-zh.md", contributing, root / "CHANGELOG.md", workflow,
        *crate_readmes, *sorted(docs.glob("*.md")),
    ]
    broken = []
    for source in sources:
        for number, line in markdown_lines(source):
            if source == workflow:
                line = line.replace("https://github.com/${GITHUB_REPOSITORY}/blob/${RELEASE_TAG}/", "../../")
            for href in re.findall(r"\]\(([^)\s]+)\)", line):
                url = urlsplit(href)
                if url.scheme or url.netloc:
                    continue
                target = (source.parent / unquote(url.path)).resolve() if url.path else source
                if (
                    source.parent != docs
                    and source not in crate_readmes
                    and not target.is_relative_to(docs)
                    and contributing not in (source, target)
                ):
                    continue
                link = f"{source.relative_to(root).as_posix()}:{number}: {href}"
                if not target.exists():
                    broken.append(f"{link}: missing target")
                elif (
                    url.fragment
                    and target.is_file()
                    and target.suffix.lower() in {".md", ".markdown"}
                    and unquote(url.fragment) not in heading_slugs(target)
                ):
                    broken.append(f"{link}: missing heading")
    return broken


class ReleaseDocumentationTests(unittest.TestCase):
    def test_documentation_links(self) -> None:
        broken = broken_links(release.ROOT)
        if broken:
            self.fail("\n".join(broken))

    def test_documentation_links_in_crate_readmes(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name, text in {
                "README.md": "", "README-zh.md": "", "CONTRIBUTING.md": "", "CHANGELOG.md": "",
                ".github/workflows/release.yml": "",
                "crates/a/README.md": """\
                    # Crate a
                    [flow](examples/my%20flow.yaml) [source](../b/src/lib.rs#L1) [guide](GUIDE.md#set-up)
                    [here](#crate-a) [other crate](../b/README.md#crate-b)
                    [site](https://example.invalid/missing#gone) [resource](flow://protocol) [mail](mailto:a@b.invalid)
                    ```
                    [in a code block](missing.md)
                    ```
                    [flow](examples/gone.yaml) and [guide](GONE.md)
                    [here](#gone)
                    [other crate](../b/README.md#gone)
                    [directory](notes.md#any) [upper case](OLD.MD#gone) [long suffix](old.markdown#gone)
                """,
                "crates/a/GUIDE.md": "## Set up\n",
                "crates/a/OLD.MD": "",
                "crates/a/old.markdown": "",
                "crates/a/notes.md/keep.txt": "",
                "crates/a/examples/my flow.yaml": "",
                "crates/b/README.md": "# Crate b\n",
                "crates/b/src/lib.rs": "",
            }.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(textwrap.dedent(text), encoding="utf-8")
            self.assertEqual(broken_links(root), [
                "crates/a/README.md:8: examples/gone.yaml: missing target",
                "crates/a/README.md:8: GONE.md: missing target",
                "crates/a/README.md:9: #gone: missing heading",
                "crates/a/README.md:10: ../b/README.md#gone: missing heading",
                "crates/a/README.md:11: OLD.MD#gone: missing heading",
                "crates/a/README.md:11: old.markdown#gone: missing heading",
            ])


class ReleaseConfigurationTests(unittest.TestCase):
    def test_release_and_prerelease_tags_match_manifest_version(self) -> None:
        self.assertEqual(release.parse_release_tag("v0.1.0", "0.1.0"), (False, "0.1.0"))
        self.assertEqual(
            release.parse_release_tag("v0.1.0-rc.1", "0.1.0"),
            (True, "0.1.0"),
        )

    def test_mismatched_or_unsafe_tags_are_rejected(self) -> None:
        for tag in ("0.1.0", "v0.1.1", "v0.2.0", "v0.1.0;echo-bad"):
            with self.subTest(tag=tag), self.assertRaises(release.ReleaseError):
                release.parse_release_tag(tag, "0.1.0")

    def test_fuzz_lockfile_must_track_the_workspace_version(self) -> None:
        tag = "v1.2.3-rc.1"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest = root / "Cargo.toml"
            fuzz = root / "fuzz"
            fuzz_manifest = fuzz / "Cargo.toml"
            for directory in (root, fuzz):
                (directory / "src").mkdir(parents=True)
                (directory / "src/lib.rs").write_text("")
            manifest.write_text(textwrap.dedent('''\
                [workspace]
                exclude = ["fuzz"]
                [workspace.package]
                version = "1.2.3"
                [package]
                name = "local-crate"
                version.workspace = true
                edition = "2021"
                '''))
            fuzz_manifest.write_text(textwrap.dedent('''\
                [workspace]
                [package]
                name = "fuzz"
                version = "0.0.0"
                edition = "2021"
                [dependencies]
                local-crate = { path = ".." }
                '''))
            with mock.patch.object(release, "MANIFEST_PATH", manifest):
                with self.assertRaisesRegex(release.ReleaseError, r"fuzz/Cargo\.lock"):
                    release.verify_release(tag)

                subprocess.run(
                    ["cargo", "generate-lockfile", "--offline", "--manifest-path", str(fuzz_manifest)],
                    check=True, capture_output=True, text=True,
                )
                release.verify_fuzz_lockfile("1.2.3")
                with self.assertRaisesRegex(release.ReleaseError, r"fuzz/Cargo\.lock.*local-crate"):
                    release.verify_fuzz_lockfile("1.2.4")

                lockfile = fuzz / "Cargo.lock"
                stale = lockfile.read_text().replace('version = "1.2.3"', 'version = "1.2.2"')
                lockfile.write_text(stale)
                with self.assertRaisesRegex(release.ReleaseError, r"fuzz/Cargo\.lock"):
                    release.verify_release(tag)
                self.assertEqual(lockfile.read_text(), stale)

    def test_each_platform_has_native_configuration(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cases = {
                "macos": ("aarch64-apple-darwin", "macos"),
                "windows": ("x86_64-pc-windows-msvc", "nsis"),
                "linux": ("x86_64-unknown-linux-gnu", "deb"),
            }
            for platform_name, (target, expected_section) in cases.items():
                with self.subTest(platform=platform_name):
                    config = release.packager_config(
                        platform_name,
                        target,
                        root / "bin",
                        root / "dist",
                    )
                    self.assertEqual(config["version"], release.load_manifest()["version"])
                    self.assertEqual(config["identifier"], release.IDENTIFIER)
                    self.assertEqual(config["targetTriple"], target)
                    self.assertIn(expected_section, config)
                    self.assertTrue(all(Path(icon).is_file() for icon in config["icons"]))
                    self.assertEqual(len(config["resources"]), 3)
                    self.assertTrue(
                        all(
                            Path(resource["src"]).is_file()
                            and resource["target"].startswith("licenses/")
                            for resource in config["resources"]
                        )
                    )
                    if platform_name == "windows":
                        self.assertEqual(config["binaries"], [
                            {"path": "postman-gpui", "main": True},
                            {"path": "postman-g", "main": False},
                        ])
                        self.assertEqual(sum(binary["main"] for binary in config["binaries"]), 1)
                        self.assertTrue(config["windows"]["tsp"])
                        nsis = config["nsis"]
                        self.assertEqual(nsis["installMode"], "currentUser")
                        self.assertEqual(Path(nsis["installerIcon"]), release.ROOT / "assets/icons/icon.ico")
                        template = Path(nsis["template"])
                        self.assertEqual(template, release.ROOT / "scripts/nsis/installer.nsi")
                        self.assertTrue(template.is_file())
                    else:
                        self.assertNotIn("nsis", config)
                        self.assertNotIn("windows", config)
                        self.assertEqual(config["binaries"], [{"path": "postman-gpui", "main": True}])
                    if platform_name == "linux":
                        self.assertEqual(config["deb"]["files"], {
                            str((root / "bin/postman-g").resolve()): "usr/bin/postman-g",
                        })
                        self.assertNotIn("files", config["appimage"])
                    else:
                        self.assertNotIn("deb", config)

    def test_windows_builds_both_executables_before_packaging(self) -> None:
        target = "x86_64-pc-windows-msvc"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binaries = root / "target" / target / "release"
            binaries.mkdir(parents=True)
            (binaries / "postman-gpui.exe").touch()
            (binaries / "postman-g.exe").touch()
            args = release.create_parser().parse_args([
                "package", "--platform", "windows", "--target", target,
                "--formats", "nsis", "--out-dir", str(root / "dist"),
            ])
            with (
                mock.patch.object(release, "ROOT", root),
                mock.patch.object(release.shutil, "which", return_value="cargo-packager.exe"),
                mock.patch.object(release, "run") as run,
            ):
                release.package_release(args)
            commands = [call.args[0] for call in run.call_args_list]
            self.assertEqual(commands[:-1], [
                ["cargo", "build", "--locked", "--release", "--target", target],
                ["cargo", "build", "--locked", "--release", "-p", "postman-cli",
                 "--bin", "postman-g", "--target", target],
            ])
            self.assertEqual(commands[-1][:3], ["cargo", "packager", "--config"])
            self.assertEqual(commands[-1][-2:], ["--formats", "nsis"])

    def test_windows_skip_build_requires_both_executables(self) -> None:
        target = "x86_64-pc-windows-msvc"
        for missing in ("postman-gpui.exe", "postman-g.exe"):
            with self.subTest(missing=missing), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                binaries = root / "target" / target / "release"
                binaries.mkdir(parents=True)
                for name in ("postman-gpui.exe", "postman-g.exe"):
                    if name != missing:
                        (binaries / name).touch()
                args = release.create_parser().parse_args([
                    "package", "--platform", "windows", "--target", target,
                    "--skip-build", "--out-dir", str(root / "dist"),
                ])
                with (
                    mock.patch.object(release, "ROOT", root),
                    mock.patch.object(release, "run") as run,
                    self.assertRaisesRegex(release.ReleaseError, re.escape(str(binaries / missing))),
                ):
                    release.package_release(args)
                run.assert_not_called()
                self.assertFalse((root / "dist").exists())

    def test_windows_skip_build_reuses_resolved_target_unless_overridden(self) -> None:
        target = "x86_64-pc-windows-msvc"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            resolved = root / "target" / target / "release"
            native = root / "target/release"
            for binaries in (native, resolved):
                binaries.mkdir(parents=True)
                for name in ("postman-gpui.exe", "postman-g.exe"):
                    (binaries / name).touch()
            parser = release.create_parser()
            package = [
                "package", "--platform", "windows", "--formats", "nsis",
                "--out-dir", str(root / "dist"),
            ]
            packaged = []

            def check_packager(command, **kwargs):
                if command[:2] == ["cargo", "build"]:
                    self.assertEqual(command[-2:], ["--target", target])
                    return
                self.assertEqual(command[:3], ["cargo", "packager", "--config"])
                config = json.loads(Path(command[3]).read_text(encoding="utf-8"))
                packaged.append(Path(config["binariesDir"]))
                self.assertEqual(config["targetTriple"], target)

            with (
                mock.patch.object(release, "ROOT", root),
                mock.patch.object(release.platform, "system", return_value="Windows"),
                mock.patch.object(release, "rust_host_target", return_value=target),
                mock.patch.object(release.shutil, "which", return_value="cargo-packager.exe"),
                mock.patch.object(release, "run", side_effect=check_packager) as run,
            ):
                release.package_release(parser.parse_args(package))
                run.reset_mock()
                release.package_release(parser.parse_args([*package, "--skip-build"]))
                release.package_release(parser.parse_args([
                    *package, "--skip-build", "--binaries-dir", str(native),
                ]))
                self.assertEqual(packaged, [resolved, resolved, native])
                self.assertEqual(run.call_count, 2)

                (resolved / "postman-g.exe").unlink()
                with self.assertRaisesRegex(release.ReleaseError, re.escape(target)):
                    release.package_release(parser.parse_args([*package, "--skip-build"]))
                with self.assertRaisesRegex(release.ReleaseError, "--binaries-dir requires --skip-build"):
                    release.package_release(parser.parse_args([*package, "--binaries-dir", str(native)]))
                self.assertEqual(run.call_count, 2)

    def test_nsis_upgrade_preflights_before_removing_the_old_version(self) -> None:
        template = release.NSIS_TEMPLATE.read_text(encoding="utf-8")
        install = template.split("Section Install\n", 1)[1].split("SectionEnd", 1)[0]
        maintenance = template.split("Function PageLeaveReinstall\n", 1)[1].split("FunctionEnd", 1)[0]
        self.assertNotIn("ExecWait", maintenance)
        removal = "Call RemovePreviousInstallation"
        self.assertLess(maintenance.index("StrCmp $R5 2 0 reinst_done"), maintenance.index(removal))
        self.assertEqual(install.count(removal), 1)
        before, after = install.split(removal)
        self.assertLess(before.index("Call PrepareUserPath"), before.index("Call RollbackUserPath"))
        self.assertRegex(after, r'^\s*IfErrors 0 previous_removed\s+SetErrorLevel 1\s+Abort ')
        self.assertLess(after.index("previous_removed:"), after.index("Call PrepareUserPath"))
        self.assertLess(after.index("Call PrepareUserPath"), after.index("Call StagePayload"))
        self.assertLess(after.index("Call StagePayload"), after.index("Call CommitUserPath"))

    def test_nsis_checks_payload_targets_and_surfaces_cleanup_failures(self) -> None:
        template = release.NSIS_TEMPLATE.read_text(encoding="utf-8")
        check = template.split("!macro CheckPayloadFile ", 1)[1].split("!macroend", 1)[0]
        self.assertIn("GetFileAttributesW", check)
        self.assertIn("& 0x10", check)
        self.assertIn("invalid_payload", check)
        discard = template.split("!macro DiscardFile ", 1)[1].split("!macroend", 1)[0]
        self.assertIn("IfErrors discard_failed", discard)
        self.assertIn('IfFileExists "$0" discard_failed', discard)
        remove = template.split("Function ${PREFIX}RemoveBackupDir\n", 1)[1].split("FunctionEnd", 1)[0]
        self.assertLess(remove.rindex("IfErrors remove_failed"), remove.index('StrCpy $BackupDir ""'))
        for name, prefix in [("Install", ""), ("Uninstall", "un.")]:
            section = template.split(f"Section {name}\n", 1)[1].split("SectionEnd", 1)[0]
            self.assertLess(section.index(f"Call {prefix}CheckPayload"), section.index(f"Call {prefix}PrepareUserPath"))
            cleanup = section.split(f"Call {prefix}DiscardPayload", 1)[1].split("backups_removed:", 1)[0]
            self.assertIn("IfErrors 0 backups_removed", cleanup)
            self.assertIn("SetErrorLevel 1", cleanup)
            self.assertIn("Abort ", cleanup)
            if prefix:
                self.assertLess(section.index("Call un.DiscardPayload"), section.index("DeleteRegKey"))

    def test_nsis_template_keeps_secondary_binaries_and_updater(self) -> None:
        template = release.NSIS_TEMPLATE.read_text(encoding="utf-8")
        install = template.split("Section Install\n", 1)[1].split("SectionEnd", 1)[0]
        uninstall = template.split("Section Uninstall\n", 1)[1].split("SectionEnd", 1)[0]
        payload = template.split("!macro PayloadFiles ", 1)[1].split("!macroend", 1)[0]
        self.assertIn('{{#each binaries}}', install)
        self.assertIn('{{#each binaries}}', payload)
        self.assertIn('"${MAINBINARYNAME}.exe"', payload)
        for section, prefix, failed in [
            (install, "", "install_failed"),
            (uninstall, "un.", "uninstall_failed"),
        ]:
            stage = section.index(f"Call {prefix}StagePayload")
            commit = section.index(f"Call {prefix}CommitUserPath")
            self.assertLess(section.index('CheckBundledCli'), stage)
            self.assertLess(stage, commit)
            self.assertLess(commit, section.index(f"Call {prefix}DiscardPayload"))
            self.assertIn(f"IfErrors {failed}", section[stage:commit])
            self.assertIn(f"IfErrors {failed}", section[commit:])
            failure = section.split(f"{failed}:", 1)[1]
            self.assertIn(f"Call {prefix}RollbackUserPath", failure)
            self.assertIn(f"Call {prefix}RestorePayload", failure)
        self.assertLess(install.index('Call PrepareUserPath'), install.index('SetOutPath'))
        self.assertLess(install.index('Call StagePayload'), install.index('File "${MAINBINARYSRCPATH}"'))
        self.assertLess(install.index('WriteUninstaller'), install.index('Call CommitUserPath'))
        self.assertLess(install.index('Call CommitUserPath'), install.index('WriteRegStr SHCTX "${MANUPRODUCTKEY}"'))
        self.assertLess(uninstall.index('Call un.CommitUserPath'), uninstall.index('DeleteRegKey'))
        self.assertIn(r'!define PATHKEY "${MANUPRODUCTKEY}\UserPath"', template)
        self.assertIn('ktmw32::RollbackTransaction', template)
        self.assertIn('ktmw32::CommitTransaction', template)
        self.assertIn('kernel32::lstrcpynW(p r4, w r8, i r9)', template)
        self.assertNotIn('lstrcpyW(', template)
        self.assertIn('RequestExecutionLevel user', template)
        self.assertIn('${GetOptions} $CMDLINE "/R"', template)
        self.assertIn('advapi32::RegQueryValueExW', template)
        self.assertIn('advapi32::RegSetValueExW', template)
        self.assertIn('${WM_SETTINGCHANGE} 0 "STR:Environment"', template)
        self.assertNotRegex(template, r'(?im)^\s*(ReadRegStr|WriteReg\w+)\s+.*"Environment"\s+"Path"')

    def test_pr_and_release_validate_the_same_windows_installer(self) -> None:
        workflows = release.ROOT / ".github/workflows"
        ci = (workflows / "ci.yml").read_text(encoding="utf-8")
        job = ci.split("  cross-platform-release-build:\n", 1)[1].split("  release-configuration:", 1)[0]
        package = (
            "python scripts/release.py package --platform windows --formats nsis "
            "--skip-build --binaries-dir target/release"
        )
        validator = "./scripts/validate_windows_installer.ps1"
        self.assertIn("windows-latest", job)
        self.assertLess(job.index("--bin postman-g"), job.index(package))
        self.assertLess(job.index(package), job.index(validator))
        self.assertIn(validator, (workflows / "release.yml").read_text(encoding="utf-8"))
        self.assertTrue((release.ROOT / validator).is_file())

    def test_linux_builds_cli_only_for_deb(self) -> None:
        target = "x86_64-unknown-linux-gnu"
        cli_build = ["cargo", "build", "--locked", "--release", "-p", "postman-cli",
                     "--bin", "postman-g", "--target", target]
        for formats in ("deb", "appimage,deb", "appimage"):
            with self.subTest(formats=formats), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "postman-gpui").touch()
                if "deb" in formats:
                    (root / "postman-g").touch()
                args = release.create_parser().parse_args([
                    "package", "--platform", "linux", "--target", target,
                    "--formats", formats, "--out-dir", str(root / "dist"),
                ])
                with (
                    mock.patch.object(release, "release_binary_directory", return_value=root),
                    mock.patch.object(release, "ROOT", root),
                    mock.patch.object(release.platform, "system", return_value="Linux"),
                    mock.patch.object(release.shutil, "which", return_value="/bin/cargo-packager"),
                    mock.patch.object(release, "prepare_appimage_launcher"),
                    mock.patch.object(release, "verify_appimage"),
                    mock.patch.object(release, "run") as run,
                ):
                    release.package_release(args)
                commands = [call.args[0] for call in run.call_args_list]
                self.assertEqual(commands[:-1],
                                 [["cargo", "build", "--locked", "--release", "--target", target]]
                                 + ([cli_build] if "deb" in formats else []))
                self.assertEqual(commands[-1][-2:], ["--formats", formats])

    def test_skip_build_fails_before_packaging_without_deb_cli(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "postman-gpui").touch()
            out_dir = root / "dist"
            args = release.create_parser().parse_args([
                "package", "--platform", "linux", "--target", "x86_64-unknown-linux-gnu",
                "--formats", "appimage,deb", "--skip-build", "--out-dir", str(out_dir),
            ])
            with (
                mock.patch.object(release, "release_binary_directory", return_value=root),
                mock.patch.object(release.platform, "system", return_value="Linux"),
                mock.patch.object(release, "prepare_appimage_launcher") as prepare,
                mock.patch.object(release, "run") as run,
                self.assertRaisesRegex(release.ReleaseError, r"postman-g$"),
            ):
                release.package_release(args)
            self.assertFalse(out_dir.exists())
            prepare.assert_not_called()
            run.assert_not_called()

    def test_formats_cannot_cross_platform_boundaries(self) -> None:
        self.assertEqual(release.parse_formats("linux", "appimage,deb"), ("appimage", "deb"))
        with self.assertRaises(release.ReleaseError):
            release.parse_formats("windows", "dmg")

    def test_universal_macos_options_are_unambiguous(self) -> None:
        with self.assertRaisesRegex(release.ReleaseError, "--platform macos"):
            release.package_release(
                argparse.Namespace(platform="linux", universal_macos=True, target=None)
            )
        with self.assertRaisesRegex(release.ReleaseError, "--target"):
            release.package_release(
                argparse.Namespace(
                    platform="macos",
                    universal_macos=True,
                    target="aarch64-apple-darwin",
                )
            )

    def test_release_assets_and_documentation_are_complete(self) -> None:
        version = release.load_manifest()["version"]
        tag = f"v{version}-rc.1"
        self.assertEqual(
            release.verify_release(tag),
            {"tag": tag, "version": version, "prerelease": "true"},
        )

    def test_unsigned_final_release_metadata_is_valid(self) -> None:
        version = release.load_manifest()["version"]
        tag = f"v{version}"
        credentials = {name: "" for name in os.environ if name.startswith(("APPLE_", "WINDOWS_CERTIFICATE"))}
        with mock.patch.dict(os.environ, credentials):
            self.assertEqual(
                release.verify_release(tag),
                {"tag": tag, "version": version, "prerelease": "false"},
            )

    def test_transitive_platform_features_exclude_dev_only_features(self) -> None:
        required = ["font-kit", "wayland", "x11"]
        cases = [(None, None), ("macos", "font-kit"), ("linux", "wayland"), ("linux", "x11")]
        for missing_platform, missing_feature in cases:
            with self.subTest(platform=missing_platform, feature=missing_feature), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                (root / "Cargo.toml").write_text(textwrap.dedent('''\
                    [workspace]
                    members = ["kit", "platform"]
                    resolver = "2"
                    [package]
                    name = "postman-gpui"
                    version = "0.0.0"
                    edition = "2021"
                    [dependencies]
                    gpui-kit = { path = "kit" }
                    [dev-dependencies]
                    gpui_platform = { path = "platform", features = ["font-kit", "wayland", "x11"] }
                    '''))
                for directory in (root, root / "kit", root / "platform"):
                    (directory / "src").mkdir(parents=True)
                    (directory / "src/lib.rs").write_text("")
                (root / "platform/Cargo.toml").write_text(textwrap.dedent('''\
                    [package]
                    name = "gpui_platform"
                    version = "0.3.0"
                    edition = "2021"
                    [features]
                    font-kit = []
                    wayland = []
                    x11 = []
                    '''))
                kit_manifest = '[package]\nname = "gpui-kit"\nversion = "1.0.0"\nedition = "2021"\n'
                for platform_name in release.DEFAULT_TARGETS:
                    features = [f for f in required if (platform_name, f) != (missing_platform, missing_feature)]
                    kit_manifest += (
                        f'\n[target.\'cfg(target_os = "{platform_name}")\'.dependencies]\n'
                        f'gpui_platform = {{ path = "../platform", features = {json.dumps(features)} }}\n'
                    )
                (root / "kit/Cargo.toml").write_text(kit_manifest)
                manifest = root / "Cargo.toml"
                subprocess.run(
                    ["cargo", "generate-lockfile", "--offline", "--manifest-path", str(manifest)],
                    check=True, capture_output=True, text=True,
                )
                with mock.patch.object(release, "MANIFEST_PATH", manifest):
                    if missing_feature:
                        target = release.DEFAULT_TARGETS[missing_platform]
                        with self.assertRaisesRegex(release.ReleaseError, f"{target}.*{missing_feature}"):
                            release.verify_release_platform_features()
                    else:
                        release.verify_release_platform_features()

    def test_linux_smoke_install_uses_an_absolute_deb_path(self) -> None:
        workflow = (release.ROOT / ".github/workflows/release.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn('deb=$(realpath "$deb")', workflow)
        self.assertIn('sudo apt-get install --yes "$deb"', workflow)


@unittest.skipIf(os.name == "nt", "release publication runs in bash on Linux")
class ReleasePublicationTests(unittest.TestCase):
    def test_linux_aarch64_job_packages_only_the_native_cli(self) -> None:
        workflow = (release.ROOT / ".github/workflows/release.yml").read_text()
        job, publish = workflow.split("  package-linux-aarch64:\n", 1)[1].split("  publish:\n", 1)
        self.assertIn("runs-on: ubuntu-22.04-arm", job)
        self.assertNotIn("scripts/release.py package", job)
        self.assertIn("- *cli-smoke", job)
        self.assertIn("name: postman-gpui-linux-aarch64-${{ github.run_attempt }}", job)
        self.assertIn("dist/CLI-SMOKE-linux-aarch64.json", job)
        self.assertIn("needs: [validate, package, package-linux-aarch64]", publish)

        # Run the archive and metadata commands on a stand-in for Cargo's native output.
        target = "aarch64-unknown-linux-gnu"
        build = f"cargo build --locked --release -p postman-cli --bin postman-g --target {target}"
        script = textwrap.dedent(job.split(build + "\n", 1)[1].split("\n      - ", 1)[0])
        values = {
            "needs.validate.outputs.tag": "v1.2.3", "needs.validate.outputs.commit": "a" * 40,
            "github.server_url": "https://github.com", "github.repository": "example/project",
            "github.run_id": "1", "github.run_attempt": "2",
        }
        script = re.sub(r"\$\{\{ (.*?) \}\}", lambda match: values[match[1]], script)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            binary = root / "target" / target / "release/postman-g"
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b"CLI fixture")
            subprocess.run(["bash", "-ec", script], cwd=root, check=True)
            dist = root / "dist"
            with tarfile.open(dist / "postman-g-linux-aarch64.tar.gz") as archive:
                self.assertEqual(archive.getnames(), ["postman-g"])
                member = archive.getmember("postman-g")
                self.assertTrue(member.isfile())
                self.assertEqual(member.mode & 0o111, 0o111)
                self.assertEqual(archive.extractfile("postman-g").read(), binary.read_bytes())
            self.assertEqual((dist / "BUILD-INFO-linux-aarch64.txt").read_text().splitlines(), [
                "tag=v1.2.3", "commit=" + "a" * 40,
                "workflow_run=https://github.com/example/project/actions/runs/1/attempts/2",
                f"target={target}", "signed=false", "notarized=n/a",
            ])

    def test_download_names_are_normalized_before_checksums_without_overwriting(self) -> None:
        workflow = (release.ROOT / ".github/workflows/release.yml").read_text()
        before_checksums = workflow.split("      - name: Generate SHA-256 checksums\n", 1)[0]
        step = before_checksums.split("      - name: Normalize download names\n", 1)[1]
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as temporary:
            dist = Path(temporary) / "dist"
            dist.mkdir()
            dmg = dist / "Postman GPUI_0.2.0_universal.dmg"
            download = dist / "Postman.GPUI_0.2.0_universal.dmg"
            dmg.write_bytes(b"original")
            command = ["bash", "-ec", script]
            subprocess.run(command, cwd=temporary, check=True)
            self.assertFalse(dmg.exists())
            self.assertEqual(download.read_bytes(), b"original")
            dmg.write_bytes(b"collision")
            result = subprocess.run(command, cwd=temporary, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(download.read_bytes(), b"original")
            self.assertEqual(dmg.read_bytes(), b"collision")

    def run_publication(self, state: str, prerelease: bool = False, windows_metadata: bytes = b"signed=false\n"):
        workflow = (release.ROOT / ".github/workflows/release.yml").read_text()
        step = workflow.split("      - name: Publish new release or resume an unpublished draft\n", 1)[1]
        step = re.split(r"\n  \S", step, maxsplit=1)[0]  # Stop at the next job.
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        script = script.replace("${{ needs.validate.outputs.commit }}", "a" * 40)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "dist").mkdir()
            for platform in ("macos", "windows"):
                (root / "dist" / f"BUILD-INFO-{platform}.txt").write_text("signed=false\n")
            (root / "dist" / "BUILD-INFO-windows.txt").write_bytes(windows_metadata)
            (root / "state").write_text(state)
            gh = root / "gh"
            gh.write_text(textwrap.dedent('''\
                #!/usr/bin/env python3
                import json, sys
                from pathlib import Path
                args = sys.argv[1:]
                with Path('calls.jsonl').open('a') as stream:
                    stream.write(json.dumps(args) + '\\n')
                state = Path('state').read_text()
                if args[:2] == ['api', '--paginate']:
                    if state == 'api-error':
                        sys.exit(1)
                    if state != 'new':
                        print('42\\t' + ('true' if state == 'draft' else 'false') + '\\t' +
                              ('0' if state == 'published-empty' else '3'))
                elif args[:2] == ['api', 'repos/example/project/releases/42']:
                    print('Existing release changelog')
                elif args[:2] == ['release', 'edit']:
                    notes = Path(args[args.index('--notes-file') + 1]).read_text()
                    assert 'Existing release changelog' in notes
                    assert 'unsigned and not notarized' in notes
                elif args[:2] == ['release', 'create']:
                    Path('state').write_text('draft')
                '''))
            gh.chmod(0o755)
            result = subprocess.run(
                ["bash", "-e", "-o", "pipefail", "-c", script], cwd=root,
                env={**os.environ, "PATH": str(root) + os.pathsep + os.environ["PATH"],
                     "GITHUB_REPOSITORY": "example/project", "RELEASE_TAG": "v0.1.0",
                     "PRERELEASE": str(prerelease).lower()}, capture_output=True, text=True,
            )
            calls = [json.loads(line) for line in (root / "calls.jsonl").read_text().splitlines()]
            return result, calls

    def test_unsigned_final_and_prerelease_keep_the_requested_release_kind(self) -> None:
        for prerelease in (False, True):
            with self.subTest(prerelease=prerelease):
                result, calls = self.run_publication("new", prerelease)
                self.assertEqual(result.returncode, 0, result.stderr)
                create = next(call for call in calls if call[:2] == ["release", "create"])
                self.assertIn("--draft", create)
                self.assertEqual("--prerelease" in create, prerelease)
                notes = create[create.index("--notes") + 1]
                docs = "https://github.com/example/project/blob/v0.1.0/docs/"
                self.assertIn(docs + "installation.md#verify-a-download", notes)
                self.assertIn(docs + "guide.md#current-limitations", notes)
                self.assertIn("macOS package is unsigned", notes)
                self.assertIn("Windows installer is unsigned", notes)
                self.assertIn("draft=false", calls[-1])
                self.assertIn(f"prerelease={str(prerelease).lower()}", calls[-1])

    def test_only_an_unpublished_draft_can_replace_uploaded_assets(self) -> None:
        result, calls = self.run_publication("draft")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(any(call[:2] == ["release", "upload"] for call in calls))
        self.assertIn("draft=false", calls[-1])
        result, calls = self.run_publication("published")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("already has published assets", result.stderr)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][:2], ["api", "--paginate"])

    def test_windows_signing_metadata_accepts_lf_crlf_and_powershell_bom(self) -> None:
        for signed in (True, False):
            for newline in (b"\n", b"\r\n"):
                for bom in (b"", b"\xef\xbb\xbf"):
                    with self.subTest(signed=signed, newline=newline, bom=bom):
                        metadata = bom + b"tag=v0.1.0" + newline + b"signed=" + str(signed).lower().encode() + newline
                        result, calls = self.run_publication("new", windows_metadata=metadata)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        create = next(call for call in calls if call[:2] == ["release", "create"])
                        notes = create[create.index("--notes") + 1]
                        self.assertEqual("Windows installer is unsigned" in notes, not signed)

    def test_empty_published_release_can_receive_first_assets_without_clobber(self) -> None:
        result, calls = self.run_publication("published-empty")
        self.assertEqual(result.returncode, 0, result.stderr)
        upload = next(call for call in calls if call[:2] == ["release", "upload"])
        self.assertNotIn("--clobber", upload)
        self.assertFalse(any(call[:2] == ["release", "create"] for call in calls))
        self.assertIn("prerelease=false", calls[-1])

    def test_failed_release_lookup_cannot_create_or_modify_a_release(self) -> None:
        result, calls = self.run_publication("api-error")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][:2], ["api", "--paginate"])


@unittest.skipIf(os.name == "nt", "AppImage permissions require POSIX")
class AppImagePackagingTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory(prefix="postman appimage tests ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.cache = self.root / "cache"
        self.target = "x86_64-unknown-linux-gnu"
        self.launcher = self.cache / ".cargo-packager/AppImage/AppRun-x86_64"
        self.payload = b"verified launcher fixture"
        patches = [
            mock.patch.dict(os.environ, {"XDG_CACHE_HOME": str(self.cache)}),
            mock.patch.dict(
                release.APPIMAGE_LAUNCHER_SHA256,
                {"x86_64": hashlib.sha256(self.payload).hexdigest()},
            ),
        ]
        for patch in patches:
            patch.start()
            self.addCleanup(patch.stop)

    def test_fresh_launcher_and_preexisting_owner_only_cache_are_executable_by_all(self) -> None:
        with mock.patch.object(release, "urlopen", return_value=io.BytesIO(self.payload)) as download:
            release.prepare_appimage_launcher(self.target)
        download.assert_called_once()
        self.assertEqual(self.launcher.read_bytes(), self.payload)
        self.assertEqual(stat.S_IMODE(self.launcher.stat().st_mode), 0o755)

        for previous_mode in (0o764, 0o744, 0o700):
            with self.subTest(mode=oct(previous_mode)):
                self.launcher.chmod(previous_mode)
                with mock.patch.object(release, "urlopen") as download:
                    release.prepare_appimage_launcher(self.target)
                download.assert_not_called()
                self.assertEqual(stat.S_IMODE(self.launcher.stat().st_mode), 0o755)
                self.assertEqual(self.launcher.read_bytes(), self.payload)

    def test_unverified_download_is_not_installed(self) -> None:
        with mock.patch.object(release, "urlopen", return_value=io.BytesIO(b"wrong download")):
            with self.assertRaisesRegex(release.ReleaseError, "checksum mismatch"):
                release.prepare_appimage_launcher(self.target)
        self.assertFalse(self.launcher.exists())

    def test_unverified_cached_launcher_is_not_made_executable(self) -> None:
        self.launcher.parent.mkdir(parents=True)
        self.launcher.write_bytes(b"wrong cache")
        self.launcher.chmod(0o644)
        with mock.patch.object(release, "urlopen") as download:
            with self.assertRaisesRegex(release.ReleaseError, "checksum mismatch"):
                release.prepare_appimage_launcher(self.target)
        download.assert_not_called()
        self.assertEqual(stat.S_IMODE(self.launcher.stat().st_mode), 0o644)

    def test_relative_xdg_cache_uses_the_same_fallback_as_packager(self) -> None:
        with mock.patch.dict(os.environ, {"XDG_CACHE_HOME": "relative-cache"}):
            with mock.patch.object(release.Path, "home", return_value=self.root):
                with mock.patch.object(release, "urlopen", return_value=io.BytesIO(self.payload)):
                    release.prepare_appimage_launcher(self.target)
        launcher = self.root / ".cache/.cargo-packager/AppImage/AppRun-x86_64"
        self.assertEqual(stat.S_IMODE(launcher.stat().st_mode), 0o755)
        self.assertFalse(self.launcher.exists())

    def make_appdir(self) -> Path:
        appdir = self.root / "application.AppDir"
        (appdir / "usr/bin").mkdir(parents=True, exist_ok=True)
        for relative in (".", "usr", "usr/bin"):
            (appdir / relative).chmod(0o755)
        for relative in ("AppRun", "usr/bin/postman-gpui"):
            executable = appdir / relative
            executable.write_bytes(self.payload)
            executable.chmod(0o755)
        return appdir

    def test_appdir_check_rejects_owner_only_launchers_and_main_binaries(self) -> None:
        for relative in ("AppRun", "usr/bin/postman-gpui"):
            for mode in (0o744, 0o764, 0o700, 0o644):
                with self.subTest(path=relative, mode=oct(mode)):
                    appdir = self.make_appdir()
                    (appdir / relative).chmod(mode)
                    with self.assertRaisesRegex(release.ReleaseError, "expected 0755"):
                        release.verify_appdir_permissions(appdir)
        release.verify_appdir_permissions(self.make_appdir())

    def test_appdir_check_rejects_missing_executable_and_private_parent_directory(self) -> None:
        appdir = self.make_appdir()
        (appdir / "AppRun").unlink()
        with self.assertRaisesRegex(release.ReleaseError, "executable is missing"):
            release.verify_appdir_permissions(appdir)
        appdir = self.make_appdir()
        (appdir / "usr").chmod(0o700)
        with self.assertRaisesRegex(release.ReleaseError, "readable/searchable by all"):
            release.verify_appdir_permissions(appdir)

    def test_packaging_copy_keeps_public_execute_bits_despite_private_parent_umask(self) -> None:
        with mock.patch.object(release, "urlopen", return_value=io.BytesIO(self.payload)):
            release.prepare_appimage_launcher(self.target)
        copied = self.root / "AppRun"
        previous_umask = os.umask(0o077)
        try:
            release.run(["cp", str(self.launcher), str(copied)], umask=0o022)
            observed_umask = os.umask(0o077)
        finally:
            os.umask(previous_umask)
        self.assertEqual(observed_umask, 0o077)
        self.assertEqual(stat.S_IMODE(copied.stat().st_mode), 0o755)

    def make_appimage(self, modes: dict[str, int] | None = None) -> Path:
        if not shutil.which("mksquashfs") or not shutil.which("unsquashfs"):
            self.skipTest("install squashfs-tools (Linux) or squashfs (Homebrew)")
        appdir = self.make_appdir()
        for relative, mode in (modes or {}).items():
            (appdir / relative).chmod(mode)
        squashfs = self.root / "payload.squashfs"
        subprocess.run(
            ["mksquashfs", str(appdir), str(squashfs), "-noappend", "-no-progress",
             "-no-xattrs", "-processors", "1"],
            check=True, stdout=subprocess.DEVNULL,
        )
        # A real SquashFS with a portable shell header standing in for the Linux
        # runtime. Its extraction deliberately reproduces type2-runtime's 0700
        # directories, while --appimage-offset points at the original metadata.
        header = (
            '#!/bin/sh\nset -eu\ncase "$1" in\n'
            '  --appimage-offset) echo 4096 ;;\n'
            '  --appimage-extract)\n'
            f'    {shlex.quote(shutil.which("unsquashfs"))} -no-progress -no-xattrs '
            '-o 4096 -d squashfs-root "$0" >/dev/null\n'
            '    find squashfs-root -type d -exec chmod 700 {} \\;\n'
            '    ;;\n'
            '  *) exit 2 ;;\nesac\nexit 0\n'
        ).encode()
        self.assertLess(len(header), 4096)
        appimage = self.root / "fixture.AppImage"
        appimage.write_bytes(header.ljust(4096, b"\0") + squashfs.read_bytes())
        appimage.chmod(0o755)
        return appimage

    def test_packaged_permissions_are_independent_of_runtime_extraction_modes(self) -> None:
        appimage = self.make_appimage()
        subprocess.run([str(appimage), "--appimage-extract"], cwd=self.root, check=True)
        for relative in (".", "usr", "usr/bin"):
            directory = self.root / "squashfs-root" / relative
            self.assertEqual(stat.S_IMODE(directory.stat().st_mode), 0o700)
        release.verify_appimage(appimage)

    def test_final_artifact_check_rejects_bad_packaged_permissions(self) -> None:
        cases = [("AppRun", 0o744), ("usr/bin/postman-gpui", 0o744),
                 (".", 0o700), ("usr", 0o700), ("usr/bin", 0o700)]
        for relative, mode in cases:
            with self.subTest(path=relative, mode=oct(mode)):
                appimage = self.make_appimage({relative: mode})
                with self.assertRaisesRegex(release.ReleaseError, f"mode {mode:04o}"):
                    release.verify_appimage(appimage)

    def test_verified_extraction_retains_packaged_permissions_for_smoke_test(self) -> None:
        appimage = self.make_appimage()
        destination = self.root / "retained AppDir"
        previous_umask = os.umask(0o077)
        try:
            release.verify_appimage(appimage, extract_to=destination)
        finally:
            os.umask(previous_umask)
        release.verify_appdir_permissions(destination)
        self.assertEqual((destination / "AppRun").read_bytes(), self.payload)

    def test_missing_unsquashfs_has_actionable_error(self) -> None:
        with mock.patch.object(release.shutil, "which", return_value=None):
            with self.assertRaisesRegex(release.ReleaseError, "squashfs-tools"):
                release.verify_appimage(self.root / "fixture.AppImage")


if __name__ == "__main__":
    unittest.main()
