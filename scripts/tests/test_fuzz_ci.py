from __future__ import annotations

import argparse
import importlib.util
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import textwrap
import tomllib
import unittest
from pathlib import Path
from unittest import mock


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
        for files, log, status, expected in (
            (["crash-a"], "ERROR: libFuzzer: deadly signal", 1, "crash"),
            (["crash-b"], "thread 'main' panicked at src/sql.rs:1", 1, "invariant"),
            (["timeout-a"], "", 1, "timeout"),
            ([], "SUMMARY: libFuzzer: timeout", 1, "timeout"),
            ([], "", 124, "timeout"),
            (["oom-a"], "", 1, "oom"),
            ([], "ERROR: libFuzzer: out-of-memory (used: 2050Mb)", 1, "oom"),
            ([], "error running with -timeout=10 -rss_limit_mb=2048", 1, "unknown"),
        ):
            with self.subTest(category=expected, log=log):
                self.assertEqual(fuzz_ci.classify_failure(files, log, status), expected)


@unittest.skipUnless(sys.platform.startswith("linux"), "CI uses GNU timeout on Ubuntu")
class FuzzExecutionTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.fuzz = self.root / "fuzz"
        self.output = self.fuzz / "target/fuzz-ci/smoke"
        self.fuzz.mkdir()
        (self.root / "scripts").mkdir()
        shutil.copyfile(SCRIPT_PATH, self.root / "scripts/fuzz_ci.py")
        shutil.copyfile(fuzz_ci.FUZZ_DIR / "Cargo.toml", self.fuzz / "Cargo.toml")
        for directory in ("corpus", "dict", "fuzz_targets"):
            shutil.copytree(fuzz_ci.FUZZ_DIR / directory, self.fuzz / directory)

        # Run the real CLI, watchdog and collection path with synthetic tool output.
        rustc = self.root / "rustc"
        rustc.write_text("#!/bin/sh\necho 'rustc 1.101.0-nightly (test)'\n")
        rustc.chmod(0o755)
        cargo = self.root / "cargo"
        cargo.write_text(textwrap.dedent("""\
            #!/usr/bin/env python3
            import json, os, sys
            from pathlib import Path
            if sys.argv[1:] == ["+nightly-test", "fuzz", "--version"]:
                print("cargo-fuzz 0.13.2")
                sys.exit(0)
            Path("args.json").write_text(json.dumps(sys.argv[1:]))
            assert Path("target/corpus/smoke").is_dir()
            assert any(Path("corpus/smoke").iterdir())
            assert Path("dict/flow.dict").is_file()
            print("INFO: seed corpus: files: 5", file=sys.stderr)
            if os.environ["CASE"] == "success":
                sys.exit(0)
            if os.environ["CASE"] == "timeout":
                sys.exit(124)
            Path("artifacts/smoke/crash-test").write_bytes(b"case\\x00")
            print("thread 'main' panicked at assertion failed: private test input", file=sys.stderr)
            sys.exit(77)
            """))
        cargo.chmod(0o755)

    def run_fixture(self, case: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "../scripts/fuzz_ci.py", "run", "--target=smoke", "--seconds=12",
             "--toolchain", "nightly-test"],
            cwd=self.fuzz, capture_output=True, text=True,
            env={**os.environ, "PATH": str(self.root) + os.pathsep + os.environ["PATH"],
                 "GITHUB_SHA": "a" * 40, "CASE": case},
        )

    def test_controlled_failure_preserves_status_input_and_reproduction_details(self) -> None:
        for target in ("smoke", "calc"):
            directory = self.fuzz / "artifacts" / target
            directory.mkdir(parents=True)
            (directory / "oom-old").write_bytes(b"stale")
        result = self.run_fixture("invariant")
        self.assertEqual(result.returncode, 77, result.stderr)
        self.assertNotIn("private test input", result.stdout + result.stderr)
        self.assertIn("private test input", (self.output / "fuzz.log").read_text())
        self.assertCountEqual(
            [p.name for p in self.output.iterdir()], ["crash-test", "fuzz.log", "reproduction.json"]
        )
        self.assertEqual((self.output / "crash-test").read_bytes(), b"case\x00")
        metadata = json.loads((self.output / "reproduction.json").read_text())
        self.assertEqual(metadata["target"], "smoke")
        self.assertEqual(metadata["commit_sha"], "a" * 40)
        self.assertEqual(metadata["toolchain"], "nightly-test")
        self.assertIn("1.101.0-nightly", metadata["rustc_version"])
        self.assertEqual(metadata["cargo_fuzz_version"], "cargo-fuzz 0.13.2")
        self.assertEqual(metadata["exit_code"], 77)
        self.assertEqual(metadata["failure_category"], "invariant")
        self.assertEqual(metadata["artifacts"], ["crash-test"])
        self.assertEqual(metadata["budgets"], {
            "max_total_time": 12, "max_len": 65536, "timeout": 5, "rss_limit_mb": 2048,
        })
        command = ["cargo", *json.loads((self.fuzz / "args.json").read_text())]
        self.assertEqual(metadata["command"], command)
        self.assertEqual(metadata["watchdog"], ["timeout", "--kill-after=15s", "72s"])
        self.assertIn(f"-seed={metadata['seed']}", command)
        replay, = metadata["reproduction_commands"]
        self.assertEqual(shlex.split(replay), [
            "cd", "fuzz", "&&", "cargo", "+nightly-test", "fuzz", "run", "--fuzz-dir", ".",
            "smoke", "artifacts/smoke/crash-test", *command[command.index("--"):],
        ])

    def test_watchdog_timeout_without_input_keeps_seeded_rerun(self) -> None:
        result = self.run_fixture("timeout")
        self.assertEqual(result.returncode, 124, result.stderr)
        metadata = json.loads((self.output / "reproduction.json").read_text())
        self.assertEqual(metadata["failure_category"], "timeout")
        self.assertEqual(metadata["artifacts"], [])
        self.assertIn(shlex.join(metadata["command"]), metadata["reproduction_commands"][0])

    def test_success_reports_seed_loading_without_failure_metadata(self) -> None:
        result = self.run_fixture("success")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("seed corpus: files: 5", result.stdout)
        self.assertFalse((self.output / "reproduction.json").exists())


if __name__ == "__main__":
    unittest.main()
