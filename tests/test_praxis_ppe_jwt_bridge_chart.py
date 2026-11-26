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

    def test_deployment_mounts_policy_and_secret(self):
        deployment = self.resource("Deployment", "bridge-praxis")
        pod = deployment["spec"]["template"]["spec"]
        container = pod["containers"][0]
        mounts = {mount["name"]: mount for mount in container["volumeMounts"]}
        self.assertEqual(mounts["config"]["mountPath"], "/etc/praxis")
        self.assertEqual(mounts["client-secret"]["mountPath"], "/etc/praxis/secrets")
        volumes = {volume["name"]: volume for volume in pod["volumes"]}
        self.assertEqual(
            volumes["config"]["configMap"]["items"],
            [
                {"key": "praxis.yaml", "path": "config.yaml"},
                {"key": "ppe-policy.yaml", "path": "ppe-policy.yaml"},
            ],
        )
        self.assertEqual(
            volumes["client-secret"]["secret"]["items"],
            [{"key": "client-secret", "path": "client-secret"}],
        )

    def test_service_and_route_target_praxis(self):
        service = self.resource("Service", "bridge-praxis")
        self.assertEqual(service["spec"]["ports"][0]["targetPort"], "http")
        route = self.resource("Route", "bridge-praxis")
        self.assertEqual(route["spec"]["to"]["name"], "bridge-praxis")
        self.assertEqual(route["spec"]["port"]["targetPort"], "http")

    def test_echo_and_test_job_render_when_enabled(self):
        self.resource("Deployment", "bridge-echo")
        self.resource("Service", "bridge-echo")
        job = self.resource("Job", "bridge-test")
        container = job["spec"]["template"]["spec"]["containers"][0]
        self.assertEqual(container["command"], ["/usr/bin/python3"])
        self.assertTrue(container["args"][0].startswith("/opt/test/"))
