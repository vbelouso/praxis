"""Verify the Praxis PPE JWT bridge Helm chart."""

import shutil
import subprocess
import unittest
from pathlib import Path

try:
    import yaml
except ImportError:
    yaml = None


ROOT = Path(__file__).resolve().parents[1]
CHART = ROOT / "charts/praxis-ppe-jwt-bridge"


def render():
    command = [
        "helm", "template", "bridge", str(CHART),
        "--values", str(CHART / "values.example.yaml"),
    ]
    return subprocess.run(command, capture_output=True, text=True, check=True)


@unittest.skipUnless(shutil.which("helm") and yaml, "Helm and PyYAML are required")
class PraxisJwtBridgeChartTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.result = render()

    def test_chart_metadata_and_values_render(self):
        self.assertEqual(self.result.returncode, 0)
