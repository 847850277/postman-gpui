from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import tomllib
import unittest
from pathlib import Path
from unittest import mock
from urllib.parse import unquote, urlsplit


SCRIPT_PATH = Path(__file__).resolve().parents[1] / "fuzz_ci.py"
SPEC = importlib.util.spec_from_file_location("postman_gpui_fuzz_ci", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
fuzz_ci = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(fuzz_ci)


class FuzzConfigurationTests(unittest.TestCase):
    def test_manifest_targets_match_sources_corpora_and_dictionaries(self) -> None:
        root = fuzz_ci.FUZZ_DIR
        with (root / "Cargo.toml").open("rb") as manifest:
            bins = tomllib.load(manifest)["bin"]
        names = fuzz_ci.discover_targets()
        self.assertEqual(names, [item["name"] for item in bins])
        self.assertCountEqual(names, fuzz_ci.TARGETS)
        self.assertCountEqual(names, [p.stem for p in (root / "fuzz_targets").glob("*.rs")])
        self.assertCountEqual(names, [p.name for p in (root / "corpus").iterdir() if p.is_dir()])
        dictionaries = {
            name: config.dictionary for name, config in fuzz_ci.TARGETS.items() if config.dictionary
        }
        self.assertEqual(dictionaries, {
            "smoke": "flow.dict", "versioned_document": "flow.dict", "file_includes": "flow.dict",
            "sql_policy": "sql.dict", "sensitive_values": "sensitive.dict",
        })
        self.assertEqual(
            set(dictionaries.values()), {p.name for p in (root / "dict").glob("*.dict")}
        )

    def test_readme_relative_links(self) -> None:
        readme = fuzz_ci.FUZZ_DIR / "README.md"
        fenced = False
        for number, line in enumerate(readme.read_text(encoding="utf-8").splitlines(), 1):
            if line.lstrip().startswith(("```", "~~~")):
                fenced = not fenced
            if fenced:
                continue
            for href in re.findall(r"\]\(([^)\s]+)\)", line):
                url = urlsplit(href)
                if url.scheme or url.netloc:
                    continue
                target = readme.parent / unquote(url.path) if url.path else readme
                with self.subTest(line=number, href=href):
                    self.assertTrue(target.exists(), f"Missing link target: {target}")
                    if url.fragment:
                        headings = re.findall(r"^#{1,6}\s+(.+)$", target.read_text(), re.MULTILINE)
                        self.assertIn(unquote(url.fragment), {
                            re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headings
                        })

    def test_workflow_restricts_upload_to_public_files(self) -> None:
        workflow = (fuzz_ci.FUZZ_DIR.parent / ".github/workflows/fuzz.yml").read_text()
        self.assertIn("-p fuzz_ci_checks.py", workflow)
        self.assertIn("fuzz_ci.py run --ci", workflow)
        upload = workflow.split("uses: actions/upload-artifact@v7", 1)[1]
        paths = upload.split("path: |", 1)[1].split("retention-days:", 1)[0].strip().splitlines()
        prefix = "fuzz/target/fuzz-ci/${{ matrix.target }}/"
        self.assertCountEqual([path.strip() for path in paths], [
            prefix + name for name in ("reproduction.json", "summary.txt", "evidence.tar.gz.enc")
        ])

    def test_documented_limits_match_every_target(self) -> None:
        readme = (fuzz_ci.FUZZ_DIR / "README.md").read_text(encoding="utf-8")
        for name, config in fuzz_ci.TARGETS.items():
            with self.subTest(target=name):
                dictionary = f"`{config.dictionary}`" if config.dictionary else "—"
                self.assertIn(
                    f"| `{name}` | {fuzz_ci.DEFAULT_SECONDS} | {config.max_len} | "
                    f"{config.timeout} | {fuzz_ci.RSS_LIMIT_MB} | {dictionary} |",
                    readme,
                )

    def test_discovery_rejects_unconfigured_bin_missing_corpus_or_dictionary(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            manifest = root / "Cargo.toml"
            manifest.write_text('[[bin]]\nname = "smoke"\npath = "smoke.rs"\n')
            (root / "smoke.rs").touch()
            config = {"smoke": fuzz_ci.TARGETS["smoke"]}
            with (
                mock.patch.object(fuzz_ci, "FUZZ_DIR", root),
                mock.patch.object(fuzz_ci, "TARGETS", config),
            ):
                with self.assertRaisesRegex(ValueError, "seed corpus"):
                    fuzz_ci.discover_targets()
                (root / "corpus/smoke").mkdir(parents=True)
                (root / "corpus/smoke/seed").write_bytes(b"seed")
                with self.assertRaisesRegex(ValueError, "dictionary"):
                    fuzz_ci.discover_targets()
                with manifest.open("a") as stream:
                    stream.write('[[bin]]\nname = "new_target"\npath = "new_target.rs"\n')
                with self.assertRaisesRegex(ValueError, "new_target"):
                    fuzz_ci.discover_targets()

    def test_matrix_selects_all_or_one_and_rejects_unknown_targets(self) -> None:
        command = [sys.executable, str(SCRIPT_PATH), "matrix"]
        default = json.loads(subprocess.check_output(command))
        self.assertEqual(default, {"target": fuzz_ci.discover_targets(), "seconds": [300]})
        single = json.loads(subprocess.check_output(command + ["--target=calc", "--seconds=1"]))
        self.assertEqual(single, {"target": ["calc"], "seconds": [1]})
        for name in ("../calc", "smoke,calc", "smoke\nother=value"):
            with self.subTest(name=name):
                result = subprocess.run(command + [f"--target={name}"], capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")

    def test_time_budget_is_a_bounded_positive_integer(self) -> None:
        self.assertEqual(fuzz_ci.bounded_seconds("1"), 1)
        self.assertEqual(fuzz_ci.bounded_seconds("900"), 900)
        for value in ("0", "-1", "901", "1.5", "", "1e2", "60 -runs=0"):
            with self.subTest(value=value), self.assertRaises(argparse.ArgumentTypeError):
                fuzz_ci.bounded_seconds(value)

    def test_every_run_uses_scratch_then_seeds_and_all_limits(self) -> None:
        for name, config in fuzz_ci.TARGETS.items():
            with self.subTest(target=name):
                limits = fuzz_ci.budgets(name, 300)
                command = fuzz_ci.fuzz_command(name, "nightly", limits, 42)
                inputs = [f"target/corpus/{name}", f"corpus/{name}"]
                if name == "versioned_document":
                    inputs.append("corpus/smoke")
                self.assertEqual(command[command.index(name) + 1:command.index("--")], inputs)
                flags = command[command.index("--") + 1:]
                expected = [
                    "-max_total_time=300", f"-max_len={config.max_len}",
                    f"-timeout={config.timeout}", "-rss_limit_mb=2048", "-seed=42",
                ]
                if config.dictionary:
                    expected.append(f"-dict=dict/{config.dictionary}")
                self.assertCountEqual(flags, expected)

    def test_failure_categories_with_and_without_artifacts(self) -> None:
        panic = "thread 'main' (123) panicked at src/sql.rs:1:2:\nassertion failed: out of memory"
        for files, log, expected in (
            (["crash-a"], "ERROR: libFuzzer: deadly signal", "crash"),
            (["crash-b"], panic + "\nSUMMARY: libFuzzer: deadly signal", "invariant"),
            (["crash-c"], 'input = "libFuzzer: timeout, assertion failed"', "crash"),
            (["timeout-a"], panic, "timeout"),
            (["oom-a"], "SUMMARY: libFuzzer: timeout", "oom"),
            (["leak-a"], "out of memory", "crash"),
            (["slow-unit-a"], "Error: Fuzz target exited with signal: 9", "unknown"),
            ([], "==12== ERROR: libFuzzer: timeout after 6 seconds", "timeout"),
            ([], "SUMMARY: libFuzzer: timeout", "timeout"),
            ([], "ERROR: libFuzzer: out-of-memory (used: 2050Mb)", "oom"),
            ([], "memory allocation of 2147483648 bytes failed", "oom"),
            ([], "==23==ERROR: AddressSanitizer: heap-buffer-overflow", "crash"),
            ([], "SUMMARY: UndefinedBehaviorSanitizer: undefined-behavior", "crash"),
            ([], "target.c:10:2: runtime error: signed integer overflow", "crash"),
            ([], "thread 'main' panicked at src/test.rs:12:3:", "invariant"),
            ([], "thread 'rustc' panicked at compiler/rustc.rs:1:2:", "unknown"),
            ([], panic + "\nerror: could not compile crate", "unknown"),
            ([], "error running with -timeout=10 -rss_limit_mb=2048", "unknown"),
            ([], 'data: "panicked at out of memory ERROR: libFuzzer: timeout"', "unknown"),
        ):
            with self.subTest(files=files, log=log):
                actual = fuzz_ci.classify_failure(files, log, watchdog_triggered=False)
                self.assertEqual(actual, expected)
        actual = fuzz_ci.classify_failure(["crash-a"], panic, watchdog_triggered=True)
        self.assertEqual(actual, "timeout")


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux process group supervision")
class FuzzExecutionTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.fuzz = self.root / "fuzz"
        self.output = self.fuzz / "target/fuzz-ci/smoke"
        self.artifacts = self.fuzz / "artifacts/smoke"
        self.artifacts.mkdir(parents=True)
        (self.root / "scripts").mkdir()
        shutil.copyfile(SCRIPT_PATH, self.root / "scripts/fuzz_ci.py")
        shutil.copyfile(fuzz_ci.FUZZ_DIR / "Cargo.toml", self.fuzz / "Cargo.toml")
        for directory in ("corpus", "dict", "fuzz_targets"):
            shutil.copytree(fuzz_ci.FUZZ_DIR / directory, self.fuzz / directory)

        # Keep test fixtures independent of the real runner's CI settings and keys.
        self.env = {
            **os.environ, "PATH": str(self.root) + os.pathsep + os.environ["PATH"],
            "GITHUB_SHA": "a" * 40, "GITHUB_ACTIONS": "false", "FUZZ_ARTIFACT_PUBLIC_KEY": "",
            "CARGO_FUZZ_VERSION": "0.13.2",
        }
        rustc = self.root / "rustc"
        rustc.write_text("#!/bin/sh\necho 'rustc 1.101.0-nightly (test)'\n")
        rustc.chmod(0o755)
        cargo = self.root / "cargo"
        cargo.write_text(textwrap.dedent(r"""
            #!/usr/bin/env python3
            import json, os, signal, sys, time
            from pathlib import Path
            case = os.environ["CASE"]
            if sys.argv[1:] == ["+nightly-test", "fuzz", "--version"]:
                if case == "bad-versions":
                    print("private probe failure", file=sys.stderr)
                    sys.exit(6)
                print("cargo-fuzz 0.13.2")
                sys.exit(0)
            if sys.argv[1:] == ["+nightly-test", "fuzz", "build", "--fuzz-dir", ".", "smoke"]:
                Path("built").touch()
                sys.exit(0)
            Path("args.json").write_text(json.dumps(sys.argv[1:]))
            assert Path("target/corpus/smoke").is_dir()
            assert any(Path("corpus/smoke").iterdir())
            assert Path("dict/flow.dict").is_file()
            print("INFO: seed corpus: files: 5 private test input", file=sys.stderr)
            if case == "success":
                sys.exit(0)
            if case == "external-kill":
                os.kill(os.getpid(), signal.SIGKILL)
            if case == "exit-137":
                sys.exit(137)
            if case in ("wait", "ignore-term", "descendant"):
                if case == "ignore-term" or (case == "descendant" and os.fork() == 0):
                    signal.signal(signal.SIGTERM, signal.SIG_IGN)
                    Path("stubborn.pid").write_text(str(os.getpid()))
                time.sleep(8)
                sys.exit(0)
            if case == "slow":
                Path("artifacts/smoke/slow-unit-first").write_bytes(b"slow")
                sys.exit(1)
            name = "crash-private-test-name" if case == "private" else "crash-test"
            Path("artifacts/smoke", name).write_bytes(b"case\x00")
            print("thread 'main' panicked at src/main.rs:1:1:\nprivate test input", file=sys.stderr)
            sys.exit(77)
            """).lstrip())
        cargo.chmod(0o755)

    def run_fixture(self, case: str, *options: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "../scripts/fuzz_ci.py", "run", "--target=smoke", "--seconds=12",
             "--toolchain", "nightly-test", *options],
            cwd=self.fuzz, capture_output=True, text=True, timeout=6,
            env={**self.env, "CASE": case},
        )

    def metadata(self) -> dict:
        return json.loads((self.output / "reproduction.json").read_text())

    def test_controlled_failure_preserves_status_input_and_reproduction_details(self) -> None:
        (self.artifacts / "oom-old").write_bytes(b"stale")
        (self.artifacts / "timeout-link").symlink_to("oom-old")
        old = self.artifacts / "crash-test"
        old.write_bytes(b"old crash")
        os.utime(old, (1, 1))
        result = self.run_fixture("invariant")
        self.assertEqual(result.returncode, 77, result.stderr)
        self.assertNotIn("private test input", result.stdout + result.stderr)
        self.assertIn("private test input", (self.output / "fuzz.log").read_text())
        self.assertCountEqual(
            [p.name for p in self.output.iterdir()],
            ["crash-test", "fuzz.log", "reproduction.json", "summary.txt"],
        )
        self.assertEqual((self.output / "crash-test").read_bytes(), b"case\x00")
        metadata = self.metadata()
        self.assertEqual(metadata["target"], "smoke")
        self.assertEqual(metadata["commit_sha"], "a" * 40)
        self.assertEqual(metadata["toolchain"], "nightly-test")
        self.assertIn("1.101.0-nightly", metadata["rustc_version"])
        self.assertEqual(metadata["cargo_fuzz_version"], "cargo-fuzz 0.13.2")
        self.assertEqual(metadata["exit_code"], 77)
        self.assertEqual(metadata["failure_category"], "invariant")
        self.assertEqual(metadata["artifacts"], ["crash-test"])
        self.assertEqual(metadata["evidence_mode"], "local")
        self.assertEqual(metadata["budgets"], {
            "max_total_time": 12, "max_len": 65536, "timeout": 5, "rss_limit_mb": 2048,
        })
        command = ["cargo", *json.loads((self.fuzz / "args.json").read_text())]
        self.assertEqual(metadata["command"], command)
        self.assertEqual(metadata["watchdog"], {"timeout_seconds": 72, "grace_seconds": 15})
        self.assertFalse(metadata["watchdog_triggered"])
        self.assertIn(f"-seed={metadata['seed']}", command)
        replay, = metadata["reproduction_commands"]
        self.assertEqual(shlex.split(replay), [
            "cd", "fuzz", "&&", "cargo", "+nightly-test", "fuzz", "run", "--fuzz-dir", ".",
            "smoke", "artifacts/smoke/crash-test", *command[command.index("--"):],
        ])

    def test_watchdog_signals_and_descendant_cleanup(self) -> None:
        for case, status, sent, leader in (
            ("wait", 124, "SIGTERM", -15),
            ("ignore-term", 137, "SIGKILL", -9),
            ("descendant", 137, "SIGKILL", -15),
        ):
            with self.subTest(case=case):
                result = self.run_fixture(case, "--watchdog-seconds=0.5", "--grace-seconds=0.15")
                self.assertEqual(result.returncode, status, result.stderr)
                data = self.metadata()
                self.assertEqual(data["failure_category"], "timeout")
                self.assertTrue(data["watchdog_triggered"])
                self.assertEqual(data["watchdog_signal"], sent)
                self.assertEqual(data["process_returncode"], leader)
                self.assertEqual(data["exit_code"], status)
                self.assertEqual(data["watchdog"], {"timeout_seconds": 0.5, "grace_seconds": 0.15})
                self.assertEqual(data["artifacts"], [])
                self.assertIn("--watchdog-seconds=0.5", data["reproduction_commands"][0])
                self.assertIn("--grace-seconds=0.15", data["reproduction_commands"][0])
                if sent == "SIGKILL":
                    pid = int((self.fuzz / "stubborn.pid").read_text())
                    with self.assertRaises(ProcessLookupError):
                        os.kill(pid, 0)
                    (self.fuzz / "stubborn.pid").unlink()

    def test_external_sigkill_and_exit_137_are_not_watchdog_timeouts(self) -> None:
        for case, code in (("external-kill", -9), ("exit-137", 137)):
            with self.subTest(case=case):
                result = self.run_fixture(case)
                self.assertEqual(result.returncode, 137, result.stderr)
                data = self.metadata()
                self.assertFalse(data["watchdog_triggered"])
                self.assertIsNone(data["watchdog_signal"])
                self.assertEqual(data["process_returncode"], code)
                self.assertEqual(data["failure_category"], "unknown")

    def test_replay_options_cannot_disable_or_extend_limits(self) -> None:
        for option in (
            "--watchdog-seconds=0", "--watchdog-seconds=73", "--watchdog-seconds=nan",
            "--grace-seconds=-1", "--grace-seconds=inf", "--seed=0", "--seed=4294967296",
        ):
            with self.subTest(option=option):
                self.assertEqual(self.run_fixture("success", option).returncode, 2)
        self.assertFalse((self.fuzz / "args.json").exists())

    def test_slow_input_alone_replays_full_seeded_campaign_with_watchdog(self) -> None:
        result = self.run_fixture("slow", "--seed=42")
        self.assertEqual(result.returncode, 1, result.stderr)
        data = self.metadata()
        self.assertEqual(data["failure_category"], "unknown")
        self.assertEqual(data["artifacts"], ["slow-unit-first"])
        replay, = data["reproduction_commands"]
        self.assertIn("fuzz build --fuzz-dir . smoke && python3 ../scripts/fuzz_ci.py run", replay)
        self.assertNotIn("slow-unit-first", replay)
        self.assertIn("--seed=42", replay)
        self.assertIn("--watchdog-seconds=72", replay)
        self.assertIn("--grace-seconds=15", replay)
        subprocess.run(["bash", "-ec", replay], env={**self.env, "CASE": "success"},
                       cwd=self.root, capture_output=True, check=True, timeout=6)
        self.assertTrue((self.fuzz / "built").exists())
        self.assertEqual(json.loads((self.fuzz / "args.json").read_text()), data["command"][1:])

    def test_failed_version_probes_preserve_status_and_metadata(self) -> None:
        self.env.pop("GITHUB_SHA")
        for program in ("git", "rustc"):
            tool = self.root / program
            tool.write_text("#!/bin/sh\necho 'private probe failure' >&2\nexit 3\n")
            tool.chmod(0o755)
        result = self.run_fixture("bad-versions", "--ci")
        self.assertEqual(result.returncode, 77, result.stderr)
        data = self.metadata()
        self.assertEqual(data["exit_code"], 77)
        self.assertEqual(data["failure_category"], "invariant")
        self.assertEqual(data["toolchain"], "nightly-test")
        self.assertEqual(data["expected_cargo_fuzz_version"], "0.13.2")
        self.assertEqual(data["version_errors"], {
            "commit_sha": "exit 3", "rustc_version": "exit 3", "cargo_fuzz_version": "exit 6",
        })
        self.assertNotIn("private probe failure", result.stdout + result.stderr + json.dumps(data))

    def test_repeated_runs_clear_only_managed_output(self) -> None:
        self.assertEqual(self.run_fixture("invariant").returncode, 77)
        self.assertTrue((self.output / "crash-test").exists())
        self.assertEqual(self.run_fixture("wait", "--watchdog-seconds=0.4").returncode, 124)
        self.assertFalse((self.output / "crash-test").exists())
        self.assertEqual(self.metadata()["artifacts"], [])
        self.assertEqual(self.metadata()["failure_category"], "timeout")
        success = self.run_fixture("success")
        self.assertEqual(success.returncode, 0, success.stderr)
        self.assertIn("seed corpus: files: 5", success.stdout)
        self.assertNotIn("private test input", success.stdout + success.stderr)
        self.assertEqual(list(self.output.iterdir()), [])
        self.assertEqual((self.artifacts / "crash-test").read_bytes(), b"case\x00")

    def test_staging_cleanup_cannot_follow_symlinks_into_artifacts(self) -> None:
        original = self.artifacts / "crash-original"
        original.write_bytes(b"original")
        self.output.parent.parent.mkdir()
        self.output.parent.symlink_to(self.artifacts.parent, target_is_directory=True)
        result = self.run_fixture("success")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(original.read_bytes(), b"original")

    def assert_public_files(self, result: subprocess.CompletedProcess, encrypted: bool) -> None:
        self.assertEqual(result.returncode, 77, result.stderr)
        expected = ["reproduction.json", "summary.txt"]
        if encrypted:
            expected.append("evidence.tar.gz.enc")
        self.assertCountEqual([p.name for p in self.output.iterdir()], expected)
        published = (result.stdout + result.stderr).encode()
        published += b"".join((self.output / name).read_bytes() for name in expected)
        for secret in (b"case\x00", b"private test input", b"crash-private-test-name"):
            self.assertNotIn(secret, published)

    def test_missing_or_invalid_certificate_publishes_metadata_only(self) -> None:
        for key in ("", "not a certificate"):
            with self.subTest(configured=bool(key)):
                self.env["FUZZ_ARTIFACT_PUBLIC_KEY"] = key
                result = self.run_fixture("private", "--ci")
                self.assert_public_files(result, encrypted=False)
                data = self.metadata()
                self.assertEqual(data["evidence_mode"], "metadata_only")
                self.assertIn("FUZZ_ARTIFACT_PUBLIC_KEY", data["evidence_note"])
                self.assertEqual(data["artifacts"], [])
                self.assertIn(f"--seed={data['seed']}", data["reproduction_commands"][0])
                if key:
                    self.assertIn("Encryption failed", data["evidence_note"])

    def test_ci_encryption_round_trip(self) -> None:
        key, certificate = self.root / "key.pem", self.root / "recipient.pem"
        subprocess.run([
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
            "-subj", "/CN=offline-test", "-keyout", key, "-out", certificate,
        ], capture_output=True, check=True, timeout=15)
        self.env["FUZZ_ARTIFACT_PUBLIC_KEY"] = certificate.read_text()
        self.env["GITHUB_ACTIONS"] = "true"
        self.assert_public_files(self.run_fixture("private"), encrypted=True)
        data = self.metadata()
        self.assertEqual(data["evidence_mode"], "encrypted")
        self.assertEqual(data["artifacts"], ["crash-1"])
        self.assertIn("artifacts/smoke/crash-1", data["reproduction_commands"][0])
        archive = self.root / "evidence.tar.gz"
        subprocess.run([
            "openssl", "cms", "-decrypt", "-binary", "-inform", "DER",
            "-in", self.output / "evidence.tar.gz.enc", "-recip", certificate,
            "-inkey", key, "-out", archive,
        ], capture_output=True, check=True, timeout=5)
        with tarfile.open(archive) as contents:
            self.assertCountEqual(contents.getnames(), ["fuzz.log", "crash-1"])
            self.assertEqual(contents.extractfile("crash-1").read(), b"case\x00")
            self.assertIn(b"private test input", contents.extractfile("fuzz.log").read())


if __name__ == "__main__":
    unittest.main()
