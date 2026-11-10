"""Keep ACME's internal RHBK grant independent of the MAS API issuer."""

import re
import shutil
import subprocess
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
EXTERNAL_ISSUER = "https://sso.stage.redhat.com/auth/realms/redhat-external"
INTERNAL_ISSUER = "https://keycloak.example.org/realms/workflow-delegation"
MAS_BASELINE_IMAGE = (
    "quay.io/redhat-services-prod/mas-tenant/mas-api@sha256:"
    "9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b"
)


@unittest.skipUnless(shutil.which("helm"), "Helm is required to render the chart")
class AcmeIssuerChartTests(unittest.TestCase):
    """Render the external Console profile and verify ACME stays on RHBK."""

    @classmethod
    def setUpClass(cls):
        cls.bootstrap = cls.render("templates/bootstrap.yaml")
        cls.default_audience_bootstrap = cls.render(
            "templates/bootstrap.yaml", api_audience="",
        )
        cls.acme_job = cls.render("templates/tests/acme-agent.yaml")
        cls.mas = cls.render("templates/mas.yaml")

    @classmethod
    def render(
        cls,
        template,
        api_audience="mas-api-internal",
        expected_agent_a_uid="agent_a",
        expected_agent_b_uid="agent_b",
    ):
        command = [
            "helm", "template", "workflow", "charts/workflow-delegation",
            "--values", "charts/workflow-delegation/values.example.yaml",
            "--set", "discovery.enabled=false",
            "--set", "appsDomain=apps.example.com",
            "--set", "spiffe.trustDomain=example.org",
            "--set", "rhbk.baseUrl=https://keycloak.example.org",
            "--set", "rhbk.bundleEndpoint=https://idp.example.org",
            "--set", "rhbk.bootstrap.enabled=true",
            "--set", "mas.enabled=true",
            "--set", "mas.delegation.enabled=false",
            "--set", "mas.test.enabled=true",
            "--set", "mas.test.blueprintId=existing-agent-workflow",
            "--set", f"mas.test.expectedAgentAUid={expected_agent_a_uid}",
            "--set", f"mas.test.expectedAgentBUid={expected_agent_b_uid}",
            "--set", f"mas.test.apiAudience={api_audience}",
            "--set", f"mas.identity.issuerUri={EXTERNAL_ISSUER}",
            "--set", "mas.identity.audience=external-console-audience",
            "--show-only", template,
        ]
        result = subprocess.run(
            command, cwd=ROOT, check=True, capture_output=True, text=True,
        )
        return result.stdout

    def test_bootstrap_provisions_acme_client_independent_of_mas_issuer(self):
        self.assertIn("acme-client.json: |", self.bootstrap)
        self.assertIn('"included.client.audience": "mas-api-internal"', self.bootstrap)
        self.assertRegex(
            self.bootstrap,
            r'name: ACME_CLIENT_BOOTSTRAP_ENABLED\s+value: "true"',
        )

    def test_default_acme_access_token_audience_uses_rhbk_requester(self):
        self.assertIn(
            '"included.client.audience": "workflow-delegation"',
            self.default_audience_bootstrap,
        )

    def test_acme_uses_internal_issuer_and_mas_keeps_console_issuer(self):
        self.assertRegex(
            self.acme_job,
            rf'name: MAS_SSO_ISSUER\s+value: "{re.escape(INTERNAL_ISSUER)}"',
        )
        self.assertRegex(
            self.acme_job,
            rf'name: MAS_CLIENT_ASSERTION_AUDIENCE\s+value: "{re.escape(INTERNAL_ISSUER)}"',
        )
        self.assertRegex(
            self.mas,
            rf'name: SSO_ISSUER_URI\s+value: "{re.escape(EXTERNAL_ISSUER)}"',
        )
        self.assertRegex(
            self.mas,
            r'name: SSO_AUDIENCE\s+value: "external-console-audience"',
        )

    def test_acme_acceptance_checks_the_expected_demo_agents(self):
        self.assertRegex(
            self.acme_job,
            r'name: MAS_EXPECTED_AGENT_A_UID\s+value: "agent_a"',
        )
        self.assertRegex(
            self.acme_job,
            r'name: MAS_EXPECTED_AGENT_B_UID\s+value: "agent_b"',
        )

    def test_acme_expected_agent_uids_are_configurable(self):
        acme_job = self.render(
            "templates/tests/acme-agent.yaml",
            expected_agent_a_uid="workflow_agent_alpha",
            expected_agent_b_uid="workflow_agent_beta",
        )
        self.assertRegex(
            acme_job,
            r'name: MAS_EXPECTED_AGENT_A_UID\s+value: "workflow_agent_alpha"',
        )
        self.assertRegex(
            acme_job,
            r'name: MAS_EXPECTED_AGENT_B_UID\s+value: "workflow_agent_beta"',
        )

    def test_mas_api_and_worker_use_the_reviewed_immutable_image(self):
        image = f'image: "{MAS_BASELINE_IMAGE}"'
        self.assertEqual(self.mas.count(image), 2)

    def test_chart_rejects_duplicate_expected_agent_uids(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.render(
                "templates/tests/acme-agent.yaml",
                expected_agent_a_uid="same-agent",
                expected_agent_b_uid="same-agent",
            )


if __name__ == "__main__":
    unittest.main()
