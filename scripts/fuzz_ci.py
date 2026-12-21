#!/usr/bin/env python3
"""Discover the standalone fuzz targets and run one bounded CI campaign."""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import random
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from collections.abc import Callable
from contextlib import suppress
from pathlib import Path
from typing import NamedTuple


FUZZ_DIR = Path(__file__).resolve().parents[1] / "fuzz"
DEFAULT_SECONDS = 300
MAX_SECONDS = 900
RSS_LIMIT_MB = 2048
WATCHDOG_SLACK = 60
TERM_GRACE = 15
KILL_WAIT = 5
PR_SET_CHILD_SUBREAPER = 36  # Linux <sys/prctl.h>
ENCRYPTED_ARCHIVE = "evidence.tar.gz.enc"
ARTIFACT_PREFIXES = ("crash-", "timeout-", "oom-", "leak-", "slow-unit-")
MAX_LOG_BYTES = 4 * 1024 * 1024
MAX_INPUT_BYTES = 16 * 1024 * 1024
MAX_INPUT_FILES = 8
KEY_HINT = "Set the FUZZ_ARTIFACT_PUBLIC_KEY Actions variable to a PEM RSA X.509 certificate."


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
    "calc_differential": Target(256, 5),
    "typed_expression": Target(8192, 5),
    "http_condition": Target(4096, 5),
    "http_body": Target(4096, 5),
    "http_text": Target(4096, 5),
    "json_path": Target(4096, 5),
    "json_path_differential": Target(256, 5),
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
        if path.name.startswith(ARTIFACT_PREFIXES)
        and not path.is_symlink() and path.is_file()
    }


def classify_failure(files: list[str], log: str, *, watchdog_triggered: bool) -> str:
    """Use explicit evidence first. Raw input dumps can contain diagnostic keywords."""
    if watchdog_triggered or any(name.startswith("timeout-") for name in files):
        return "timeout"
    if any(name.startswith("oom-") for name in files):
        return "oom"
    if any(name.startswith("leak-") for name in files):
        return "crash"

    crash = any(name.startswith("crash-") for name in files)
    if not crash and re.search(
        r"^(?:error: (?:could not compile|failed to run custom build command|"
        r"the compiler unexpectedly panicked)|thread 'rustc\b)", log, re.MULTILINE,
    ):
        return "unknown"
    diagnostic = r"^(?:==\d+== *)?(?:ERROR|SUMMARY): "
    if not crash and re.search(diagnostic + r"libFuzzer: timeout\b", log, re.MULTILINE):
        return "timeout"
    if re.search(
        diagnostic + r"(?:libFuzzer|AddressSanitizer): (?:out-of-memory|out of memory)\b"
        r"|^memory allocation of \d+ bytes failed$", log, re.MULTILINE,
    ):
        return "oom"
    if re.search(r"^thread '(?!rustc\b)[^'\n]+' (?:\(\d+\) )?panicked at ", log, re.MULTILINE):
        return "invariant"
    if crash or re.search(
        diagnostic + r"(?:libFuzzer: (?:deadly signal|fuzz target exited)|"
        r"(?:Address|UndefinedBehavior|Leak)Sanitizer:)"
        r"|^AddressSanitizer:DEADLYSIGNAL$|^\S+:\d+:\d+: runtime error: ",
        log, re.MULTILINE,
    ):
        return "crash"
    return "unknown"


class RunResult(NamedTuple):
    returncode: int | None
    watchdog_signal: str | None
    cleanup_incomplete: bool = False
    interrupted_by: signal.Signals | None = None
    startup_error: str | None = None

    @property
    def exit_code(self) -> int:
        if self.interrupted_by is not None:
            return 128 + self.interrupted_by
        if self.watchdog_signal:
            return 137 if self.watchdog_signal == "SIGKILL" else 124
        if self.returncode is None:
            return 1
        return self.returncode if self.returncode >= 0 else 128 - self.returncode


def wait_for_group(
    process: subprocess.Popen, timeout: float, interrupted: Callable[[], bool] | None = None,
) -> None:
    """Wait for the leader, then reap any descendants adopted on Linux."""
    deadline = time.monotonic() + timeout
    while True:
        if interrupted and interrupted():
            raise InterruptedError
        reaped = 0
        if process.poll() is not None:
            try:
                reaped, _ = os.waitpid(-process.pid, os.WNOHANG)
            except ChildProcessError:
                return
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(process.args, timeout)
        if not reaped:
            time.sleep(min(0.05, remaining))


def stop_group(process: subprocess.Popen, grace: float) -> tuple[str, bool]:
    """Return the last signal sent and whether any children may still be alive."""
    for sig, limit in ((signal.SIGTERM, grace), (signal.SIGKILL, KILL_WAIT)):
        with suppress(ProcessLookupError):
            os.killpg(process.pid, sig)
        try:
            wait_for_group(process, limit)
        except subprocess.TimeoutExpired:
            continue
        return sig.name, False
    return signal.SIGKILL.name, True


def run_with_watchdog(
    command: list[str], log_path: Path, timeout: float, grace: float,
) -> RunResult:
    # Adopt orphaned fuzzers if Cargo exits first. This CLI runs one campaign
    # and only waits on its own group.
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        reason = f"Cannot enable PR_SET_CHILD_SUBREAPER (errno {ctypes.get_errno()})."
        return RunResult(None, None, startup_error=f"{reason} Target not started.")

    interrupted_by = None

    def interrupt(signum, _frame):
        # Defer cancellation until Popen has returned a group we can clean up.
        nonlocal interrupted_by
        if interrupted_by is None:
            interrupted_by = signal.Signals(signum)

    previous = {}
    try:
        for sig in (signal.SIGINT, signal.SIGTERM):
            previous[sig] = signal.signal(sig, interrupt)
        # Popen.__exit__ would wait indefinitely if SIGKILL failed to reap the leader.
        with log_path.open("wb") as log_file:
            process = subprocess.Popen(
                command, cwd=FUZZ_DIR, stdin=subprocess.DEVNULL, stdout=log_file,
                stderr=subprocess.STDOUT, start_new_session=True,
            )
        try:
            wait_for_group(process, timeout, lambda: interrupted_by is not None)
        except (InterruptedError, subprocess.TimeoutExpired):
            cause = interrupted_by
            last_signal, incomplete = stop_group(process, grace)
            return RunResult(
                process.returncode, watchdog_signal=None if cause else last_signal,
                cleanup_incomplete=incomplete, interrupted_by=cause,
            )
        return RunResult(process.returncode, None, interrupted_by=interrupted_by)
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)


def tool_versions(toolchain: str) -> dict:
    errors = {}

    def probe(field: str, *command: str) -> str | None:
        try:
            return subprocess.check_output(
                command, cwd=FUZZ_DIR, stderr=subprocess.DEVNULL, text=True, timeout=10,
            ).strip()
        except subprocess.CalledProcessError as error:
            errors[field] = f"exit {error.returncode}"
        except (OSError, UnicodeError, subprocess.TimeoutExpired) as error:
            errors[field] = type(error).__name__
        return None

    return {
        "commit_sha": os.environ.get("GITHUB_SHA") or probe("commit_sha", "git", "rev-parse", "HEAD"),
        "toolchain": toolchain,
        "rustc_version": probe("rustc_version", "rustc", f"+{toolchain}", "-vV"),
        "cargo_fuzz_version": probe("cargo_fuzz_version", "cargo", f"+{toolchain}", "fuzz", "--version"),
        "expected_cargo_fuzz_version": os.environ.get("CARGO_FUZZ_VERSION", "0.13.2"),
        "version_errors": errors,
    }


def read_log(path: Path) -> tuple[bytes, int]:
    """Keep both startup and final diagnostics within the same byte budget."""
    with path.open("rb") as stream:
        size = os.fstat(stream.fileno()).st_size
        if size <= MAX_LOG_BYTES:
            return stream.read(size), size
        marker = b"\n[... fuzz.log truncated ...] "
        head = MAX_LOG_BYTES // 2
        tail = MAX_LOG_BYTES - head - len(marker)
        start = stream.read(head)
        stream.seek(-tail, os.SEEK_END)
        return start + marker + stream.read(tail), size


def print_run_stats(log_path: Path) -> None:
    """Only publish numeric libFuzzer counters on success."""
    data, _ = read_log(log_path)
    for match in re.finditer(
        rb"^(?:INFO: seed corpus: files: \d+|Dictionary: \d+ entries|"
        rb"Done \d+ runs in \d+ second\(s\))",
        data, re.MULTILINE,
    ):
        print(match.group().decode("ascii"))


def snapshot_input(path: Path, destination: Path, budget: int) -> int | None:
    """Stage only whole inputs. Skip oversized files and files that change size."""
    with path.open("rb") as source:
        size = os.fstat(source.fileno()).st_size
        if size > budget:
            return None
        with destination.open("wb") as snapshot:
            remaining = size
            while remaining:
                chunk = source.read(min(remaining, 64 * 1024))
                if not chunk:
                    return None
                snapshot.write(chunk)
                remaining -= len(chunk)
            if source.read(1):
                return None
    return size


def encrypt_evidence(key: str, files: dict[str, Path], private: Path, output: Path) -> None:
    """Only a completed CMS envelope may cross into the upload directory."""
    certificate = private / "recipient.pem"
    certificate.write_text(key, encoding="utf-8")
    archive = private / "evidence.tar.gz"
    with tarfile.open(archive, "w:gz") as bundle:
        for name, path in files.items():
            bundle.add(path, arcname=name, recursive=False)
    encrypted = private / ENCRYPTED_ARCHIVE
    subprocess.run(
        ["openssl", "cms", "-encrypt", "-binary", "-aes-256-gcm", "-outform", "DER",
         "-recip", certificate, "-keyopt", "rsa_padding_mode:oaep", "-keyopt", "rsa_oaep_md:sha256",
         "-in", archive, "-out", encrypted],
        check=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        timeout=30,
    )
    encrypted.replace(output / ENCRYPTED_ARCHIVE)


def stage_evidence(
    ci: bool, inputs: list[Path], log_data: bytes, private: Path, output: Path,
) -> tuple[str, list[str], str]:
    key = os.environ.get("FUZZ_ARTIFACT_PUBLIC_KEY", "").strip()
    if ci and not key:
        return "metadata_only", [], KEY_HINT

    log = private / "fuzz.log"
    log.write_bytes(log_data)
    files = {}
    remaining = MAX_INPUT_BYTES
    for path in sorted(inputs, key=lambda p: (p.name.startswith("slow-unit-"), p.name)):
        if len(files) == MAX_INPUT_FILES:
            break
        name = path.name
        if ci:
            # Never expose untrusted filenames in public metadata or shell commands.
            prefix = next(prefix for prefix in ARTIFACT_PREFIXES if name.startswith(prefix))
            name = f"{prefix}{len(files) + 1}"
        snapshot = private / name
        size = snapshot_input(path, snapshot, remaining)
        if size is not None:
            remaining -= size
            files[name] = snapshot

    if not ci:
        for path in [log, *files.values()]:
            path.replace(output / path.name)
        return "local", list(files), "Private local files only."
    try:
        encrypt_evidence(key, {"fuzz.log": log, **files}, private, output)
    except (OSError, subprocess.SubprocessError, tarfile.TarError):
        return "metadata_only", [], "Encryption failed. " + KEY_HINT
    return "encrypted", list(files), f"Decrypt {ENCRYPTED_ARCHIVE} locally."


def run_target(
    target: str, seconds: int, toolchain: str, *, ci: bool, seed: int,
    watchdog_seconds: float, grace_seconds: float,
) -> int:
    limits = budgets(target, seconds)
    command = fuzz_command(target, toolchain, limits, seed)
    output = FUZZ_DIR / "target/fuzz-ci" / target
    if output.resolve() != output:
        raise ValueError("refusing to clean a symlinked fuzz staging path")
    if output.exists():
        shutil.rmtree(output)
    output.mkdir(parents=True, mode=0o700)
    (FUZZ_DIR / "target/corpus" / target).mkdir(parents=True, exist_ok=True)
    versions = tool_versions(toolchain)
    before = artifact_files(target)
    print(f"+ cd fuzz && {shlex.join(command)}", flush=True)
    # Never put CI plaintext or partial ciphertext under the upload path.
    with tempfile.TemporaryDirectory(dir=FUZZ_DIR / "target") as temporary:
        private = Path(temporary)
        log_path = private / "run.log"
        result = run_with_watchdog(command, log_path, watchdog_seconds, grace_seconds)
        if result.exit_code == 0:
            with suppress(OSError, MemoryError):
                print_run_stats(log_path)
            return 0

        triggered = result.watchdog_signal is not None
        category = "timeout" if triggered else "unknown"
        mode, files = "metadata_only", []
        log_bytes = log_truncated = input_count = None
        if result.cleanup_incomplete:
            note = "Process group cleanup incomplete. Skipped all evidence reads."
        elif result.startup_error:
            note = result.startup_error
        else:
            try:
                log_data, log_bytes = read_log(log_path)
                log_truncated = log_bytes > MAX_LOG_BYTES
                inputs = [
                    path for path, modified in artifact_files(target).items()
                    if before.get(path) != modified
                ]
                input_count = len(inputs)
                category = classify_failure(
                    [path.name for path in inputs], log_data.decode("utf-8", errors="replace"),
                    watchdog_triggered=triggered,
                )
                mode, files, note = stage_evidence(ci, inputs, log_data, private, output)
            except (OSError, MemoryError):
                # Never print raw filenames or override the campaign's exit status.
                note = "Evidence collection failed. Retry the seeded campaign locally."

    replay = [
        "cd fuzz && " + shlex.join(fuzz_command(target, toolchain, limits, seed, name))
        for name in files if not name.startswith("slow-unit-")
    ]
    if not replay:
        # Reuse this supervisor, with the expensive first build outside its timer.
        build = ["cargo", f"+{toolchain}", "fuzz", "build", "--fuzz-dir", ".", target]
        rerun = [
            "python3", "../scripts/fuzz_ci.py", "run", f"--target={target}", f"--seconds={seconds}",
            f"--toolchain={toolchain}", f"--seed={seed}", f"--watchdog-seconds={watchdog_seconds}",
            f"--grace-seconds={grace_seconds}",
        ]
        replay.append(f"cd fuzz && {shlex.join(build)} && {shlex.join(rerun)}")

    metadata = {
        "target": target,
        **versions,
        "working_directory": "fuzz",
        "command": command,
        "watchdog": {"timeout_seconds": watchdog_seconds, "grace_seconds": grace_seconds},
        "watchdog_triggered": triggered,
        "watchdog_signal": result.watchdog_signal,
        "interrupted_by": result.interrupted_by.name if result.interrupted_by else None,
        "cleanup_incomplete": result.cleanup_incomplete,
        "process_returncode": result.returncode,
        "seed": seed,
        "budgets": limits,
        "exit_code": result.exit_code,
        "failure_category": category,
        "evidence_mode": mode,
        "evidence_note": note,
        "log_bytes": log_bytes,
        "log_truncated": log_truncated,
        "omitted_input_count": input_count - len(files) if input_count is not None else None,
        "artifacts": files,
        "reproduction_commands": replay,
    }
    (output / "reproduction.json").write_text(
        json.dumps(metadata, indent=2) + "\n", encoding="utf-8"
    )
    summary = f"{target} failed ({category}) with exit code {result.exit_code}. Mode {mode}. {note}"
    (output / "summary.txt").write_text(summary + "\n", encoding="utf-8")
    print(summary, file=sys.stderr)
    return result.exit_code


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    matrix = commands.add_parser("matrix", help="print the selected GitHub Actions matrix")
    matrix.add_argument("--target", default="all")
    run = commands.add_parser("run", help="run one prebuilt target on Linux")
    run.add_argument("--target", required=True)
    run.add_argument("--toolchain", required=True)
    run.add_argument("--ci", action="store_true", help="stage only metadata and optional ciphertext")
    run.add_argument("--seed", type=int, help="replay a specific nonzero libFuzzer seed")
    run.add_argument("--watchdog-seconds", type=float, help="shorten the outer deadline")
    run.add_argument("--grace-seconds", type=float, default=TERM_GRACE, help="shorten TERM grace")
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
        if not sys.platform.startswith("linux"):
            parser.error("the process group watchdog requires Linux")
        seed = args.seed if args.seed is not None else random.randrange(1, 2**32)
        if not 1 <= seed < 2**32:
            parser.error("seed must be a nonzero unsigned 32-bit integer")
        deadline = args.seconds + WATCHDOG_SLACK
        if args.watchdog_seconds is not None:
            if not 0 < args.watchdog_seconds <= deadline:
                parser.error(f"watchdog seconds must be positive and at most {deadline}")
            deadline = args.watchdog_seconds
        if not 0 < args.grace_seconds <= TERM_GRACE:
            parser.error(f"grace seconds must be positive and at most {TERM_GRACE}")
        return run_target(
            args.target, args.seconds, args.toolchain, seed=seed, watchdog_seconds=deadline,
            grace_seconds=args.grace_seconds, ci=args.ci or os.environ.get("GITHUB_ACTIONS") == "true",
        )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"fuzz error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
