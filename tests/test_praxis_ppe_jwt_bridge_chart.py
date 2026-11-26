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
        cls.documents = [
            doc for doc in yaml.safe_load_all(cls.result.stdout) if doc
        ]

    def test_chart_metadata_and_values_render(self):
        self.assertEqual(self.result.returncode, 0)

    def resource(self, kind, name):
        return next(
            doc for doc in self.documents
            if doc["kind"] == kind and doc["metadata"]["name"] == name
        )

    def test_praxis_config_embeds_the_policy_filter(self):
        config_map = self.resource("ConfigMap", "bridge-config")
        praxis = yaml.safe_load(config_map["data"]["praxis.yaml"])
        filters = praxis["filter_chains"][0]["filters"]
        policy = next(item for item in filters if item["filter"] == "policy")
        self.assertEqual(policy["config_path"], "/etc/praxis/ppe-policy.yaml")
        self.assertTrue(policy["allow_private_idp"])

    def test_ppe_policy_configures_the_jwt_bridge(self):
        config_map = self.resource("ConfigMap", "bridge-config")
        policy = yaml.safe_load(config_map["data"]["ppe-policy.yaml"])
        plugins = {item["name"]: item for item in policy["plugins"]}
        self.assertEqual(plugins["external-jwt"]["kind"], "identity/jwt")
        delegator = plugins["ppe-jwt-bridge"]
        self.assertEqual(delegator["kind"], "delegator/oauth")
        self.assertEqual(
            delegator["config"]["subject_import"],
            {
                "kind": "jwt_bearer",
                "authorization_server_audience": "ppe-jwt-bridge",
            },
        )
        self.assertEqual(
            delegator["config"]["client_secret_source"],
            {
                "kind": "file",
                "path": "/etc/praxis/secrets/client-secret",
            },
        )
