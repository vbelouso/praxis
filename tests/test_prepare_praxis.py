"""Verify preparation leaves source unchanged and refuses unsafe reuse."""

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/prepare-praxis.py"
SPEC = importlib.util.spec_from_file_location("prepare_praxis", SCRIPT)
PREPARE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PREPARE)


class PrepareTests(unittest.TestCase):
    """Exercise clean, modified, and wrong-revision dependency checkouts."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.checkout = Path(self.temporary.name)
        self.git("init", "--quiet")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                 "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null",
                 "commit", "--quiet", "--allow-empty", "-m", "fixture")
        self.old_destination, self.old_revision = PREPARE.DESTINATION, PREPARE.REVISION
        self.addCleanup(self.restore)
        PREPARE.DESTINATION = self.checkout
        PREPARE.REVISION = self.git("rev-parse", "HEAD").strip()

    def restore(self):
        PREPARE.DESTINATION, PREPARE.REVISION = self.old_destination, self.old_revision

    def git(self, *arguments):
        return subprocess.check_output(
            ["git", "-C", str(self.checkout), *arguments], text=True,
        )

    def test_accepts_clean_checkout_without_editing_it(self):
        before = self.git("rev-parse", "HEAD")
        PREPARE.verify_checkout()
        PREPARE.verify_checkout()
        self.assertEqual(before, self.git("rev-parse", "HEAD"))
        self.assertEqual("", self.git("status", "--porcelain"))

    def test_refuses_modified_checkout_and_preserves_file(self):
        local_file = self.checkout / "local.txt"
        local_file.write_text("keep this")
        with self.assertRaises(SystemExit):
            PREPARE.verify_checkout()
        self.assertEqual("keep this", local_file.read_text())

    def test_refuses_wrong_revision(self):
        PREPARE.REVISION = "0" * 40
        with self.assertRaises(SystemExit):
            PREPARE.verify_checkout()


if __name__ == "__main__":
    unittest.main()
