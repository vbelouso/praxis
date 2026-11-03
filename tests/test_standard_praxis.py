"""Opt-in smoke test of the standard server's filter auto-discovery."""

import os
import socket
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
BINARY = os.environ.get("PRAXIS_TEST_BINARY")


@unittest.skipUnless(BINARY, "set PRAXIS_TEST_BINARY to a built standard Praxis executable")
class StandardPraxisTests(unittest.TestCase):
    """Use the actual CLI and HTTP listener, without a custom composition."""

    def test_discovers_filter_and_rejects_unauthenticated_request(self):
        binary = str(Path(BINARY).resolve())
        version = subprocess.check_output([binary, "--version"], text=True)
        self.assertIn("0.7.4", version)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        fixture = ROOT / "extensions/workflow-delegation-filter/tests/fixtures/unauthenticated.yaml"
        config = fixture.read_text().format(proxy_port=port, backend_port=9)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "praxis.yaml"
            path.write_text(config)
            subprocess.run([binary, "--validate", "-c", str(path)], check=True)
            process = subprocess.Popen([binary, "-c", str(path)],
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + 10
                while True:
                    if process.poll() is not None:
                        self.fail("standard server exited before accepting requests")
                    try:
                        with urlopen(f"http://127.0.0.1:{port}/agents/ols/run", timeout=1) as response:
                            self.fail(f"unauthenticated request succeeded with {response.status}")
                    except HTTPError as error:
                        self.assertEqual(401, error.code)
                        error.close()
                        break
                    except OSError:
                        if time.monotonic() >= deadline:
                            self.fail("standard server did not start before the deadline")
                        time.sleep(0.05)
            finally:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


if __name__ == "__main__":
    unittest.main()
