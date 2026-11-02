#!/usr/bin/env python3
"""Fetch the pinned Praxis source revision used by this workspace."""

import argparse
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DESTINATION = ROOT / ".build" / "praxis"
REVISION = (ROOT / "integration/upstream-revision.txt").read_text().strip()


def git(*arguments):
    """Run Git without a shell and preserve failures."""
    return subprocess.run(["git", *arguments], check=True)


def verify_checkout():
    """Require the configured revision and a clean working tree."""
    head = subprocess.check_output(
        ["git", "-C", str(DESTINATION), "rev-parse", "HEAD"], text=True,
    ).strip()
    dirty = subprocess.check_output(
        ["git", "-C", str(DESTINATION), "status", "--porcelain"], text=True,
    )
    if head != REVISION or dirty:
        raise SystemExit("Praxis checkout must be clean and at the pinned revision")


def main():
    """Clone once, or verify an existing checkout without rewriting it."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--upstream-source", default="https://github.com/praxis-proxy/praxis.git",
        help="Git URL or existing local clone for offline preparation",
    )
    args = parser.parse_args()
    if not DESTINATION.exists():
        DESTINATION.parent.mkdir(parents=True, exist_ok=True)
        git("clone", "--no-checkout", args.upstream_source, str(DESTINATION))
        git("-C", str(DESTINATION), "checkout", "--detach", REVISION)
    verify_checkout()
    print(f"Clean Praxis {REVISION} at {DESTINATION}")


if __name__ == "__main__":
    main()
