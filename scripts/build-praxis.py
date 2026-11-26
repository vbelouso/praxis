#!/usr/bin/env python3
"""Build the standard Praxis executable with the workflow filter auto-discovered."""

import argparse
import json
import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REVISION = (ROOT / "integration/upstream-revision.txt").read_text().strip()
PPE_SOURCE = (ROOT / "integration/ppe-source.txt").read_text().strip()
PPE_REVISION = (ROOT / "integration/ppe-revision.txt").read_text().strip()
DESTINATION = ROOT / ".build" / "runtime"
PACKAGES = {"core": "praxis-proxy-core", "filter": "praxis-proxy-filter",
            "tls": "praxis-proxy-tls"}


def git(*arguments):
    """Read the isolated runtime checkout without invoking a shell."""
    return subprocess.check_output(
        ["git", "-C", str(DESTINATION), *arguments], text=True,
    )


def prepare(source):
    """Configure only Cargo manifests in an isolated pinned source checkout."""
    if not DESTINATION.exists():
        DESTINATION.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["git", "clone", "--no-checkout", source,
                        str(DESTINATION)], check=True)
        subprocess.run(["git", "-C", str(DESTINATION), "checkout",
                        "--detach", REVISION], check=True)
    if git("rev-parse", "HEAD").strip() != REVISION:
        raise SystemExit("Runtime checkout is not at the supported Praxis revision")

    manifest = git("show", "HEAD:Cargo.toml")
    manifest += "\n[patch.crates-io]\n"
    for directory, package in PACKAGES.items():
        manifest += f'{package} = {{ path = "crates/{directory}" }}\n'
    manifest += (
        f"praxis-policy = {{ git = {json.dumps(PPE_SOURCE)}, "
        f"rev = {json.dumps(PPE_REVISION)} }}\n"
    )
    server = git("show", "HEAD:crates/server/Cargo.toml")
    dependency = ("praxis-workflow-delegation-filter = { path = "
                  + json.dumps(os.path.relpath(ROOT / "extensions/workflow-delegation-filter",
                                            DESTINATION / "crates/server"))
                  + " }\n")
    server = server.replace("[dependencies]\n", "[dependencies]\n" + dependency, 1)
    expected = {"Cargo.toml": manifest, "crates/server/Cargo.toml": server}
    changed = set(git("diff", "--name-only", "HEAD").splitlines())
    if changed - {*expected, "Cargo.lock"} or git("ls-files", "--others", "--exclude-standard").strip():
        raise SystemExit("Runtime checkout contains unrelated changes; preserving them")
    for name in changed & expected.keys():
        if (DESTINATION / name).read_text() != expected[name]:
            raise SystemExit(f"Runtime manifest {name} contains unrelated changes")
    for name, content in expected.items():
        target = DESTINATION / name
        if target.read_text() != content:
            target.write_text(content)


def main():
    """Prepare the runtime and pass optional build arguments to Cargo."""
    parser = argparse.ArgumentParser(description=__doc__)
    default_source = ROOT / ".build" / "praxis"
    parser.add_argument("--source", default=str(default_source) if default_source.exists()
                        else "https://github.com/praxis-proxy/praxis.git")
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("cargo_arguments", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    prepare(args.source)
    if not args.prepare_only:
        arguments = args.cargo_arguments
        if arguments[:1] == ["--"]:
            arguments = arguments[1:]
        env = dict(os.environ, CARGO_TARGET_DIR=str(ROOT / "target"))
        subprocess.run(["cargo", "build", "--manifest-path",
                        str(DESTINATION / "Cargo.toml"), "-p", "praxis-proxy",
                        "--bin", "praxis", *arguments], check=True, env=env)
        print(f"Praxis executable: {ROOT / 'target/debug/praxis' if '--release' not in arguments else ROOT / 'target/release/praxis'}")


if __name__ == "__main__":
    main()
