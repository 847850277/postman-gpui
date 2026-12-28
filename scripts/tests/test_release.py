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
    package_readmes = sorted(root.glob("crates/*/README.md")) + sorted(root.glob("npm/*/README.md"))
    sources = [
        root / "README.md", root / "README-zh.md", contributing, root / "CHANGELOG.md", workflow,
        *package_readmes, *sorted(docs.glob("*.md")),
    ]
    broken = []
    for source in sources:
        for number, line in markdown_lines(source):
            if source == workflow:
                line = line.replace("https://github.com/${GITHUB_REPOSITORY}/blob/${RELEASE_TAG}/", "../../")
            elif source.parent.parent == root / "npm":
                # npmjs.org needs absolute links. Check their local targets too.
                line = line.replace("https://github.com/847850277/postman-gpui/blob/main/", "../../")
            for href in re.findall(r"\]\(([^)\s]+)\)", line):
                url = urlsplit(href)
                if url.scheme or url.netloc:
                    continue
                target = (source.parent / unquote(url.path)).resolve() if url.path else source
                if (
                    source.parent != docs
                    and source not in package_readmes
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
    def test_npm_publication_documentation_links(self) -> None:
        path = release.ROOT / "docs/releasing.md"
        runbook = path.read_text(encoding="utf-8")
        for anchor in ("npm-publication", "publish-or-verify-the-npm-package"):
            self.assertIn(anchor, heading_slugs(path))
            self.assertIn(f"](#{anchor})", runbook)
        self.assertIn("https://docs.npmjs.com/trusted-publishers/", runbook)
        self.assertIn("npm publish --access public", runbook)
        self.assertIn("`release.yml`", runbook)

    def test_registry_example_matches_npm_identity(self) -> None:
        runbook = (release.ROOT / "docs/releasing.md").read_text(encoding="utf-8")
        section = runbook.split("## Update the Official MCP Registry", 1)[1]
        server = json.loads(section.split("```json", 1)[1].split("```", 1)[0])
        package = json.loads(release.NPM_PACKAGE_PATH.read_text(encoding="utf-8"))
        self.assertEqual(server["name"], "io.github.847850277/postman-flow")
        self.assertEqual(package["mcpName"], server["name"])
        self.assertLessEqual(len(server["description"]), 100)
        entry, = server["packages"]
        self.assertEqual(entry["identifier"], package["name"])
        self.assertEqual(entry["registryType"], "npm")
        self.assertEqual(entry["transport"]["type"], "stdio")

    def test_documentation_links(self) -> None:
        broken = broken_links(release.ROOT)
        if broken:
            self.fail("\n".join(broken))

    def test_documentation_links_in_package_readmes(self) -> None:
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
                "npm/example/README.md": "[doc](https://github.com/847850277/postman-gpui/blob/main/missing.md)\n",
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
                "npm/example/README.md:1: ../../missing.md: missing target",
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

    def test_npm_package_must_match_workspace_even_for_prereleases(self) -> None:
        version = release.load_manifest()["version"]
        with tempfile.TemporaryDirectory() as directory:
            package = Path(directory) / "package.json"
            with mock.patch.object(release, "NPM_PACKAGE_PATH", package):
                for contents in (None, "{", "{}", "[]", '{"version":"99.0.0"}',
                                 json.dumps({"version": f"{version}-rc.1"})):
                    with self.subTest(contents=contents):
                        if contents is not None:
                            package.write_text(contents, encoding="utf-8")
                        with self.assertRaisesRegex(release.ReleaseError, r"package\.json"):
                            release.verify_release(f"v{version}-rc.1")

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
                        self.assertTrue(config["windows"]["tsp"])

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


@unittest.skipIf(os.name == "nt", "npm publication runs in bash on Linux")
class NpmPublicationTests(unittest.TestCase):
    workflow = (release.ROOT / ".github/workflows/release.yml").read_text()
    job = re.split(r"\n  \S", workflow.split("  publish-npm:\n", 1)[1], maxsplit=1)[0]
    steps = job.split("      - name: ")[1:]

    def test_npm_publication_waits_for_assets_and_limits_credentials(self) -> None:
        self.assertIn("needs: [validate, publish]", self.job)
        self.assertIn("if: github.repository == '847850277/postman-gpui'", self.job)
        self.assertIn("permissions:\n      contents: read\n      id-token: write", self.job)
        self.assertIn("secrets.NPM_TOKEN != ''", self.job)
        self.assertIn("prerelease == 'true' && 'next' || 'latest'", self.job)
        registry, checkout, setup, verify, oidc, token = self.steps
        self.assertIn("id: registry", registry)
        for step in self.steps[1:]:
            self.assertIn("if: steps.registry.outputs.publish == 'true'", step)
        self.assertIn("ref: ${{ needs.validate.outputs.commit }}", checkout)
        self.assertIn("persist-credentials: false", checkout)
        self.assertIn("actions/setup-node@v7", setup)
        self.assertIn("node-version: 24", setup)
        self.assertIn("package-manager-cache: false", setup)
        self.assertNotIn("registry-url:", setup)
        self.assertIn("node --test", verify)
        self.assertIn("npm pack --dry-run", verify)
        self.assertIn("&& env.HAS_NPM_TOKEN != 'true'", oidc)
        self.assertIn("&& env.HAS_NPM_TOKEN == 'true'", token)
        self.assertNotIn("NODE_AUTH_TOKEN", self.job.removesuffix(token))
        self.assertIn("NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}", token)

    def run_step(self, step, command, stub, **env):
        """Run the workflow Bash with a local stand-in for curl or npm."""
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            tool = root / command
            tool.write_text("#!/bin/bash\nset -eu\n" + textwrap.dedent(stub))
            tool.chmod(0o755)
            output = root / "output"
            output.touch()
            result = subprocess.run(
                ["bash", "-eo", "pipefail", "-c", script], cwd=root, capture_output=True, text=True,
                env=dict(PATH=directory + os.pathsep + os.environ["PATH"], RUNNER_TEMP=directory,
                         GITHUB_OUTPUT=str(output), **env),
            )
            return result, output.read_text()

    def check_registry(self, status, body="", *, token=False, tag="v1.2.3", curl_exit=0):
        return self.run_step(self.steps[0], "curl", """\
            [[ "$1" == -q && "${!#}" == https://registry.npmjs.org/postman-flow-mcp ]]
            while [[ "$1" != --output ]]; do shift; done
            printf '%s' "$BODY" > "$2"
            printf '%s' "$STATUS"
            exit "$CURL_EXIT"
        """, RELEASE_TAG=tag, HAS_NPM_TOKEN=str(token).lower(), STATUS=str(status),
            BODY=body, CURL_EXIT=str(curl_exit))

    def test_npm_bootstrap_and_exact_version_skips(self) -> None:
        first, output = self.check_registry(404)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(output, "")
        for text in ("::notice::", "npm publish --access public", "Trusted Publisher",
                     "847850277", "postman-gpui", "release.yml"):
            self.assertIn(text, first.stdout)

        metadata = '{"versions":{"1.2.3":{}}}'
        for token in (False, True):
            existing, output = self.check_registry(200, metadata, token=token)
            self.assertEqual(existing.returncode, 0, existing.stderr)
            self.assertIn("::notice::", existing.stdout)
            self.assertIn("1.2.3", existing.stdout)
            self.assertEqual(output, "")
            candidate, output = self.check_registry(200, metadata, token=token, tag="v1.2.3-rc.1")
            self.assertEqual(candidate.returncode, 0, candidate.stderr)
            self.assertEqual(output, "publish=true\n")

        bootstrap, output = self.check_registry(404, token=True)
        self.assertEqual(bootstrap.returncode, 0, bootstrap.stderr)
        self.assertEqual(output, "publish=true\n")

    def test_registry_outages_and_invalid_metadata_stop_publication(self) -> None:
        for status, body, code in (
            (301, "", 0), (401, "", 0), (429, "", 0), (503, "", 0), (404, "", 28),
            (200, "{", 0), (200, "{}", 0), (200, '{"versions":[]}', 0),
        ):
            with self.subTest(status=status, body=body, code=code):
                result, output = self.check_registry(status, body, curl_exit=code)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(output, "")

    @unittest.skipUnless(shutil.which("dpkg"), "OIDC version check runs on Ubuntu")
    def test_oidc_verifies_npm_and_publishes_with_provenance(self) -> None:
        for version in ("11.5.0", "11.5.1", "11.10.0", "12.0.0"):
            with self.subTest(version=version):
                result, _ = self.run_step(self.steps[-2], "npm", """\
                    if [[ "$1" == --version ]]; then echo "$VERSION"; exit 0; fi
                    echo "$*"
                """, VERSION=version, DIST_TAG="next")
                if version == "11.5.0":
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("11.5.1", result.stdout)
                    self.assertNotIn("publish --access", result.stdout)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(),
                                     "publish --access public --provenance --tag next --ignore-scripts")

    def test_token_fallback_scopes_auth_to_npmjs(self) -> None:
        result, _ = self.run_step(self.steps[-1], "npm", """\
            [[ -z "${ACTIONS_ID_TOKEN_REQUEST_URL-}" && -z "${ACTIONS_ID_TOKEN_REQUEST_TOKEN-}" ]]
            cat "$NPM_CONFIG_USERCONFIG"
            echo "$*"
        """, NODE_AUTH_TOKEN="test-only", NPM_CONFIG_USERCONFIG="publish.npmrc", DIST_TAG="latest",
            ACTIONS_ID_TOKEN_REQUEST_URL="unused", ACTIONS_ID_TOKEN_REQUEST_TOKEN="unused")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            "//registry.npmjs.org/:_authToken=${NODE_AUTH_TOKEN}",
            "publish --access public --tag latest --ignore-scripts",
        ])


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
