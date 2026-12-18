#!/usr/bin/env python3
"""Discover the standalone fuzz targets and run one bounded CI campaign."""

from __future__ import annotations

import argparse
import json
import os
import random
import shlex
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import NamedTuple


FUZZ_DIR = Path(__file__).resolve().parents[1] / "fuzz"
DEFAULT_SECONDS = 300
MAX_SECONDS = 900
RSS_LIMIT_MB = 2048


class Target(NamedTuple):
    max_len: int
    timeout: int
    dictionary: str | None = None
    extra_corpus: str | None = None


TARGETS = {
    "smoke": Target(65536, 5, "flow.dict"),
    "versioned_document": Target(2097153, 10, "flow.dict", "smoke"),
    "file_includes": Target(2162688, 10, "flow.dict"),
    "sql_policy": Target(256, 10, "sql.dict"),
    "sensitive_values": Target(512, 10, "sensitive.dict"),
    "calc": Target(65537, 5),
    "typed_expression": Target(8192, 5),
    "http_condition": Target(4096, 5),
    "http_body": Target(4096, 5),
    "http_text": Target(4096, 5),
    "json_path": Target(4096, 5),
}


def discover_targets() -> list[str]:
    """Fail before starting the matrix if a bin or its inputs lack a CI configuration."""
    with (FUZZ_DIR / "Cargo.toml").open("rb") as manifest:
        bins = tomllib.load(manifest).get("bin", [])
    names = [item["name"] for item in bins]
    if sorted(names) != sorted(TARGETS):
        raise ValueError(
            f"fuzz/Cargo.toml bins {names} must match configured targets {list(TARGETS)}"
        )
    for item in bins:
        name = item["name"]
        config = TARGETS[name]
        if min(config.max_len, config.timeout, RSS_LIMIT_MB) <= 0:
            raise ValueError(f"expected positive resource limits for {name}")
        if not (FUZZ_DIR / item["path"]).is_file():
            raise ValueError(f"missing fuzz target source for {name}")
        seeds = (FUZZ_DIR / "corpus" / name).glob("*")
        if not any(path.is_file() and path.stat().st_size for path in seeds):
            raise ValueError(f"missing seed corpus for {name}")
        if config.extra_corpus and config.extra_corpus not in names:
            raise ValueError(f"unknown extra corpus for {name}")
        if config.dictionary:
            path = FUZZ_DIR / "dict" / config.dictionary
            if not path.is_file() or not path.stat().st_size:
                raise ValueError(f"missing or empty dictionary for {name}: {path}")
    return names


def bounded_seconds(value: str) -> int:
    if not value.isascii() or not value.isdecimal() or not 1 <= int(value) <= MAX_SECONDS:
        raise argparse.ArgumentTypeError(f"expected an integer from 1 to {MAX_SECONDS}")
    return int(value)


def budgets(target: str, seconds: int) -> dict[str, int]:
    return {
        "max_total_time": seconds,
        "max_len": TARGETS[target].max_len,
        "timeout": TARGETS[target].timeout,
        "rss_limit_mb": RSS_LIMIT_MB,
    }


def fuzz_command(
    target: str, toolchain: str, limits: dict[str, int], seed: int, artifact: str | None = None
) -> list[str]:
    config = TARGETS[target]
    if artifact:
        inputs = [f"artifacts/{target}/{artifact}"]
    else:
        # Only the first corpus directory receives new mutations.
        inputs = [f"target/corpus/{target}", f"corpus/{target}"]
        if config.extra_corpus:
            inputs.append(f"corpus/{config.extra_corpus}")
    flags = [f"-{key}={value}" for key, value in limits.items()]
    if config.dictionary:
        flags.append(f"-dict=dict/{config.dictionary}")
    return [
        "cargo", f"+{toolchain}", "fuzz", "run", "--fuzz-dir", ".", target,
        *inputs, "--", *flags, f"-seed={seed}",
    ]


def artifact_files(target: str) -> dict[Path, int]:
    directory = FUZZ_DIR / "artifacts" / target
    return {
        path: path.stat().st_mtime_ns
        for path in directory.glob("*")
        if path.name.startswith(("crash-", "timeout-", "oom-", "leak-", "slow-unit-"))
        and not path.is_symlink() and path.is_file()
    }


def classify_failure(files: list[str], log: str, status: int) -> str:
    log = log.lower()
    if status == 124 or "libfuzzer: timeout" in log or any(
        name.startswith("timeout-") for name in files
    ):
        return "timeout"
    if any(name.startswith("oom-") for name in files) or any(
        marker in log for marker in (
            "out-of-memory", "out of memory", "memory allocation of", "rss limit exceeded",
        )
    ):
        return "oom"
    if "panicked at" in log or "assertion failed" in log or "invariant violation" in log:
        return "invariant"
    if files or "deadly signal" in log or "error: addresssanitizer" in log:
        return "crash"
    return "unknown"


def collect_inputs(target: str, before: dict[Path, int], output: Path) -> list[str]:
    """Stage only inputs written by this invocation, including overwritten files."""
    files = []
    for path, modified in artifact_files(target).items():
        if before.get(path) != modified:
            shutil.copyfile(path, output / path.name)
            files.append(path.name)
    return sorted(files)


def run_target(target: str, seconds: int, toolchain: str) -> int:
    limits = budgets(target, seconds)
    seed = random.randrange(1, 2**32)
    command = fuzz_command(target, toolchain, limits, seed)
    output = FUZZ_DIR / "target/fuzz-ci" / target
    output.mkdir(parents=True, exist_ok=True)
    (FUZZ_DIR / "target/corpus" / target).mkdir(parents=True, exist_ok=True)
    before = artifact_files(target)
    print(f"+ cd fuzz && {shlex.join(command)}", flush=True)
    # cargo-fuzz can dump the input to stderr. Keep raw output in the artifact.
    # The Linux watchdog leaves time to upload even if libFuzzer itself hangs.
    watchdog = ["timeout", "--kill-after=15s", f"{seconds + 60}s"]
    log_path = output / "fuzz.log"
    with log_path.open("wb") as log_file:
        result = subprocess.run(
            [*watchdog, *command], cwd=FUZZ_DIR, stdout=log_file, stderr=subprocess.STDOUT,
        )
    log = log_path.read_text(encoding="utf-8", errors="replace")
    if result.returncode == 0:
        for line in log.splitlines():
            if line.startswith(("INFO: seed corpus:", "Dictionary:", "Done ")):
                print(line)
        return 0

    # Convert a signal from subprocess to the corresponding shell exit status.
    status = result.returncode if result.returncode > 0 else 128 - result.returncode
    files = collect_inputs(target, before, output)
    category = classify_failure(files, log, status)
    replay = [
        "cd fuzz && " + shlex.join(fuzz_command(target, toolchain, limits, seed, name))
        for name in files
    ]
    if not replay:
        replay.append(f"cd fuzz && mkdir -p target/corpus/{target} && {shlex.join(command)}")

    def read_version(*args: str) -> str:
        return subprocess.check_output(args, cwd=FUZZ_DIR, text=True).strip()

    metadata = {
        "target": target,
        "commit_sha": os.environ.get("GITHUB_SHA") or read_version("git", "rev-parse", "HEAD"),
        "toolchain": toolchain,
        "rustc_version": read_version("rustc", f"+{toolchain}", "-vV"),
        "cargo_fuzz_version": read_version("cargo", f"+{toolchain}", "fuzz", "--version"),
        "working_directory": "fuzz",
        "command": command,
        "watchdog": watchdog,
        "seed": seed,
        "budgets": limits,
        "exit_code": status,
        "failure_category": category,
        "artifacts": files,
        "reproduction_commands": replay,
    }
    (output / "reproduction.json").write_text(
        json.dumps(metadata, indent=2) + "\n", encoding="utf-8"
    )
    print(f"{target} failed ({category}), see {output}", file=sys.stderr)
    return status


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    matrix = commands.add_parser("matrix", help="print the selected GitHub Actions matrix")
    matrix.add_argument("--target", default="all")
    run = commands.add_parser("run", help="run one prebuilt target on Linux")
    run.add_argument("--target", required=True)
    run.add_argument("--toolchain", required=True)
    for command in (matrix, run):
        command.add_argument("--seconds", type=bounded_seconds, default=DEFAULT_SECONDS)
    args = parser.parse_args(argv)
    try:
        targets = discover_targets()
        if args.command == "matrix" and args.target == "all":
            selected = targets
        elif args.target in targets:
            selected = [args.target]
        else:
            choices = ", ".join(targets)
            raise ValueError(f"unknown target {args.target!r}, expected one of {choices}")
        if args.command == "matrix":
            print(json.dumps({"target": selected, "seconds": [args.seconds]}))
            return 0
        return run_target(args.target, args.seconds, args.toolchain)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"fuzz error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
