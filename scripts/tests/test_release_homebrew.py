"""Offline checks of the release-to-tap path."""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RENDER = ROOT / "scripts/render_homebrew.py"
# The published v0.1.7 SHA256SUMS and 847850277/homebrew-tap@ed56ae5, fetched independently.
FIXTURES = Path(__file__).parent / "fixtures/v0.1.7"
MACOS = "postman-g-macos-universal.tar.gz"
LINUX = "postman-g-linux-x86_64.tar.gz"


class FormulaTests(unittest.TestCase):
    def render(self, manifest, tag="v0.1.7"):
        with tempfile.TemporaryDirectory() as temp:
            checksums = Path(temp) / "SHA256SUMS"
            checksums.write_bytes(manifest.encode("utf-8"))
            return subprocess.run(
                [sys.executable, str(RENDER), "--tag", tag, "--checksums", str(checksums)],
                capture_output=True,
            )

    def test_published_formula_is_reproducible(self):
        result = self.render((FIXTURES / "SHA256SUMS").read_text())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, (FIXTURES / "postman-g.rb").read_bytes())

    def test_other_versions_checksums_and_order(self):
        mac, linux = "a1" * 32, "b2" * 32
        result = self.render(f"{linux.upper()} *{LINUX}\r\n{mac}  ./{MACOS}\r\n", "v12.3.4")
        self.assertEqual(result.returncode, 0, result.stderr)
        formula = result.stdout.decode()
        self.assertIn('version "12.3.4"', formula)
        for asset, digest in [(MACOS, mac), (LINUX, linux)]:
            self.assertIn(f'/releases/download/v12.3.4/{asset}"', formula)
            self.assertIn(f'sha256 "{digest}"', formula)

    def test_bad_tags_or_manifests_never_emit_a_partial_formula(self):
        digest = "a" * 64
        mac = f"{digest}  ./{MACOS}\n"
        linux = f"{digest}  ./{LINUX}\n"
        for manifest in ("", mac, linux, mac + linux + f"{digest} *{MACOS}",
                         mac + linux[1:], mac + "Z" + linux[1:], mac + linux.rstrip() + " extra"):
            with self.subTest(manifest=manifest):
                result = self.render(manifest)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")
        for tag in ("0.1.7", "v1.2.3/other", 'v1.2.3"'):
            with self.subTest(tag=tag):
                result = self.render(mac + linux, tag)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")


@unittest.skipIf(os.name == "nt", "tap update runs in Bash on Linux")
class TapUpdateTests(unittest.TestCase):
    workflow = (ROOT / ".github/workflows/release.yml").read_text().split("\n  homebrew:\n", 1)[1]

    def test_only_configured_stable_releases_can_write(self):
        self.assertIn("needs: [validate, publish]", self.workflow)
        self.assertIn("needs.validate.outputs.prerelease == 'false'", self.workflow)
        self.assertIn("secrets.HOMEBREW_TAP_TOKEN != ''", self.workflow)
        self.assertIn("if: env.HAS_TAP_TOKEN != 'true'", self.workflow)
        self.assertIn("Skipping Homebrew update", self.workflow)
        steps = self.workflow.split("      - name: ")[2:]
        for step in steps:
            self.assertIn("if: env.HAS_TAP_TOKEN == 'true'", step)
        self.assertIn("persist-credentials: false", self.workflow)
        token = "GH_TOKEN: ${{ secrets.HOMEBREW_TAP_TOKEN }}"
        self.assertEqual(self.workflow.count(token), 1)
        self.assertIn(token, steps[-1])

    def test_write_is_scoped_and_idempotent(self):
        script = textwrap.dedent(self.workflow.rsplit("        run: |\n", 1)[1])
        path = "repos/847850277/homebrew-tap/contents/Formula/postman-g.rb"
        formula = FIXTURES / "postman-g.rb"
        current = subprocess.check_output(["git", "hash-object", str(formula)], text=True).strip()
        for sha in (current, "a" * 40):
            with self.subTest(sha=sha), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                gh = root / "gh"
                gh.write_text(f"#!{sys.executable}\n" + textwrap.dedent("""\
                    import json, os, sys
                    with open("calls.jsonl", "a") as log:
                        print(json.dumps(sys.argv[1:]), file=log)
                    print(os.environ["STORED_SHA"])
                """))
                gh.chmod(0o755)
                subprocess.run(
                    ["bash", "-e", "-o", "pipefail", "-c", script], cwd=root, check=True,
                    env=dict(os.environ, PATH=temp + os.pathsep + os.environ["PATH"],
                             RUNNER_TEMP=str(FIXTURES), RELEASE_TAG="v0.1.7", STORED_SHA=sha),
                    capture_output=True,
                )
                calls = [json.loads(line) for line in (root / "calls.jsonl").read_text().splitlines()]
                self.assertEqual(calls[0], ["api", path + "?ref=main", "--jq", ".sha"])
                if sha == current:
                    self.assertEqual(len(calls), 1)
                else:
                    self.assertEqual(len(calls), 2)
                    self.assertEqual(calls[1][:4], ["api", "--method", "PUT", path])
                    self.assertIn("branch=main", calls[1])
                    self.assertIn(f"sha={sha}", calls[1])
                    self.assertIn("content=" + base64.b64encode(formula.read_bytes()).decode(), calls[1])
