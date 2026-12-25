#!/usr/bin/env python3
"""Render the postman-g formula from one GitHub release's SHA256SUMS."""

import argparse
import re
import sys
from pathlib import Path

from release import TAG_PATTERN

REPO = "https://github.com/847850277/postman-gpui"
MACOS = "postman-g-macos-universal.tar.gz"
LINUX = "postman-g-linux-x86_64.tar.gz"


def stable_version(version: str) -> tuple[int, ...]:
    parts = version.split(".")
    if len(parts) != 3 or not all(re.fullmatch(r"0|[1-9][0-9]*", part) for part in parts):
        raise ValueError(f"invalid stable version {version!r}")
    return tuple(map(int, parts))


def check_current(tag: str, formula: str) -> str:
    """Decide whether a stable release may replace the tap's current formula."""
    if not tag.startswith("v"):
        raise ValueError(f"invalid release tag {tag!r}")
    incoming = stable_version(tag[1:])
    declarations = [line.strip() for line in formula.splitlines() if re.match(r"\s*version\b", line)]
    if len(declarations) != 1 or not (match := re.fullmatch(r'version[ \t]+"([^"]+)"', declarations[0])):
        raise ValueError('expected exactly one version "X.Y.Z" in the current tap formula')
    current = match[1]
    if incoming < stable_version(current):
        print(
            f"Skipping Homebrew update for {tag} because the tap already contains v{current}.",
            file=sys.stderr,
        )
        return "skip"
    return "update"


def render_formula(tag: str, manifest: str) -> str:
    if not TAG_PATTERN.fullmatch(tag):
        raise ValueError(f"invalid release tag {tag!r}")

    checksums = {}
    for number, line in enumerate(manifest.splitlines(), 1):
        if not line.strip():
            continue
        match = re.fullmatch(r"([0-9a-fA-F]{64})[ \t]+\*?(?:\./)?(\S+)", line)
        if not match:
            raise ValueError(f"invalid SHA256SUMS entry on line {number}")
        digest, name = match.groups()
        if name in checksums:
            raise ValueError(f"duplicate SHA256SUMS entry for {name}")
        checksums[name] = digest.lower()
    for name in (MACOS, LINUX):
        if name not in checksums:
            raise ValueError(f"missing SHA256SUMS entry for {name}")

    base = f"{REPO}/releases/download/{tag}"
    return f'''class PostmanG < Formula
  desc "Check and run HTTP requests and YAML workflows from the command line"
  homepage "{REPO}"
  version "{tag[1:]}"
  license "MIT"

  on_macos do
    url "{base}/{MACOS}"
    sha256 "{checksums[MACOS]}"
  end

  on_linux do
    depends_on arch: :x86_64

    on_intel do
      url "{base}/{LINUX}"
      sha256 "{checksums[LINUX]}"
    end
  end

  def install
    bin.install "postman-g"
  end

  test do
    assert_match "Usage: postman-g", shell_output("#{{bin}}/postman-g --help")
  end
end
'''


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--checksums", type=Path, help="render from the release SHA256SUMS")
    source.add_argument("--check-current", type=Path, help="print update or skip for the existing formula")
    args = parser.parse_args()
    try:
        if args.check_current:
            print(check_current(args.tag, args.check_current.read_text(encoding="utf-8")))
            return
        formula = render_formula(args.tag, args.checksums.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    sys.stdout.buffer.write(formula.encode("utf-8"))


if __name__ == "__main__":
    main()
