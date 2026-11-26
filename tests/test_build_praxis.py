"""Verify isolated source preparation and refusal to overwrite unrelated edits."""

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/build-praxis.py"
SPEC = importlib.util.spec_from_file_location("build_praxis", SCRIPT)
BUILD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BUILD)


class BuildPreparationTests(unittest.TestCase):
    """Use a local source fixture rather than fetching an upstream repository."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.source = self.root / "source"
        self.source.mkdir()
        (self.source / "crates/server").mkdir(parents=True)
        (self.source / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/server"]\n\n'
            '[dependencies]\n'
            'ppe = { version = "0.7.0", package = "praxis-policy", default-features = false }\n'
        )
        (self.source / "crates/server/Cargo.toml").write_text('[package]\nname = "praxis-proxy"\n[dependencies]\n')
        self.git(self.source, "init", "--quiet")
        self.git(self.source, "add", ".")
        self.git(self.source, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                 "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null",
                 "commit", "--quiet", "-m", "fixture")
        self.previous = BUILD.ROOT, BUILD.DESTINATION, BUILD.REVISION
        self.addCleanup(self.restore)
        BUILD.ROOT = self.root
        BUILD.DESTINATION = self.root / ".build/runtime"
        BUILD.REVISION = self.git(self.source, "rev-parse", "HEAD").strip()
        integration = self.root / "integration"
        integration.mkdir()
        (integration / "ppe-source.txt").write_text(
            "https://github.com/vbelouso/praxis-ppe.git\n"
        )
        (integration / "ppe-revision.txt").write_text(
            "b75cbf4b49b8bf86d71c005b98be2b938123c347\n"
        )
        self.previous_ppe = BUILD.PPE_SOURCE, BUILD.PPE_REVISION
        self.addCleanup(self.restore_ppe)
        BUILD.PPE_SOURCE = (integration / "ppe-source.txt").read_text().strip()
        BUILD.PPE_REVISION = (integration / "ppe-revision.txt").read_text().strip()

    def restore(self):
        BUILD.ROOT, BUILD.DESTINATION, BUILD.REVISION = self.previous

    def restore_ppe(self):
        BUILD.PPE_SOURCE, BUILD.PPE_REVISION = self.previous_ppe

    @staticmethod
    def git(directory, *arguments):
        return subprocess.check_output(["git", "-C", str(directory), *arguments], text=True)

    def test_preparation_is_isolated_idempotent_and_relocatable(self):
        BUILD.prepare(str(self.source))
        manifest = (BUILD.DESTINATION / "Cargo.toml").read_text()
        self.assertIn('praxis-proxy-core = { path = "crates/core" }',
                      manifest)
        timestamp = (BUILD.DESTINATION / "Cargo.toml").stat().st_mtime_ns
        BUILD.prepare(str(self.source))
        self.assertEqual(timestamp, (BUILD.DESTINATION / "Cargo.toml").stat().st_mtime_ns)
        self.assertEqual(manifest, (BUILD.DESTINATION / "Cargo.toml").read_text())
        self.assertEqual("", self.git(self.source, "status", "--porcelain"))

    def test_refuses_unrelated_manifest_edit(self):
        BUILD.prepare(str(self.source))
        manifest = BUILD.DESTINATION / "crates/server/Cargo.toml"
        modified = manifest.read_text() + "# keep my customization\n"
        manifest.write_text(modified)
        with self.assertRaises(SystemExit):
            BUILD.prepare(str(self.source))
        self.assertEqual(modified, manifest.read_text())

    def test_refuses_untracked_files(self):
        BUILD.prepare(str(self.source))
        local_file = BUILD.DESTINATION / "local.txt"
        local_file.write_text("keep this")
        with self.assertRaises(SystemExit):
            BUILD.prepare(str(self.source))
        self.assertEqual("keep this", local_file.read_text())

    def test_refuses_wrong_revision(self):
        BUILD.prepare(str(self.source))
        BUILD.REVISION = "0" * 40
        with self.assertRaises(SystemExit):
            BUILD.prepare(str(self.source))

    def test_preparation_pins_custom_ppe_source(self):
        BUILD.prepare(str(self.source))
        manifest = (BUILD.DESTINATION / "Cargo.toml").read_text()
        self.assertIn(
            f'praxis-policy = {{ git = "{BUILD.PPE_SOURCE}", '
            f'rev = "{BUILD.PPE_REVISION}" }}',
            manifest,
        )
        self.assertIn(
            'ppe = { version = "0.7.0", package = "praxis-policy", default-features = false }',
            manifest,
        )


if __name__ == "__main__":
    unittest.main()
