"""Verify adapter credential isolation and its public ingress boundary."""

from contextlib import closing
import http.client
import json
import importlib.util
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

try:
    import yaml
except ImportError:
    yaml = None

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("PRAXIS_TEST_BINARY", ROOT / "target/debug/praxis"))
BASELINE = "quay.io/redhat-services-prod/mas-tenant/mas-api@sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b"


def render(*overrides, delegated=True):
    settings = {
        "images.praxis": "example.org/praxis:test",
        "images.app": "example.org/agents:test",
        "discovery.enabled": "false",
        "appsDomain": "apps.example.org",
        "spiffe.trustDomain": "example.org",
        "rhbk.baseUrl": "https://keycloak.example.org",
        "rhbk.bundleEndpoint": "https://discovery.example.org",
        "mas.enabled": "true",
    }
    if delegated:
        settings.update(
            {
                "mas.delegation.enabled": "true",
                "mas.delegation.blueprintId": "reviewed-blueprint",
                "mas.delegation.identityKeyDirectory.secretName": "identity-directory",
                "mas.delegation.serviceKeys.secretName": "service-credentials",
                "mas.delegation.observerCredentials.secretName": "observer-credential",
            }
        )
    command = ["helm", "template", "workflow", str(ROOT / "charts/workflow-delegation")]
    for key, value in settings.items():
        command += ["--set", f"{key}={value}"]
    for override in overrides:
        command += ["--set", override]
    result = subprocess.run(command, capture_output=True, text=True, check=True)
    return [doc for doc in yaml.safe_load_all(result.stdout) if doc]


def resource(documents, kind, name):
    return next(
        doc
        for doc in documents
        if doc["kind"] == kind and doc["metadata"]["name"] == name
    )


def environment(container):
    return {entry["name"]: entry.get("value") for entry in container["env"]}


def ingress(documents):
    config = yaml.safe_load(
        resource(documents, "ConfigMap", "workflow-config")["data"]["praxis.yaml"]
    )
    return next(
        chain for chain in config["filter_chains"] if chain["name"] == "mas-ingress"
    )


@unittest.skipUnless(shutil.which("helm") and yaml, "Helm and PyYAML are required")
class DelegationChartTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.documents = render()

    def test_mas_containers_keep_the_reviewed_image_without_adapter_credentials(self):
        for role in ("mas-api", "mas-worker"):
            pod = resource(self.documents, "Deployment", "workflow-" + role)["spec"][
                "template"
            ]["spec"]
            container = pod["containers"][0]
            self.assertEqual(container["image"], BASELINE)
            self.assertFalse(
                any(
                    name.startswith("PRAXIS_DELEGATION")
                    for name in environment(container)
                )
            )
            self.assertEqual(
                {mount["name"] for mount in container["volumeMounts"]},
                {"shared-storage"},
            )

    def test_worker_proxy_is_loopback_only_and_receives_only_its_key(self):
        pod = resource(self.documents, "Deployment", "workflow-mas-worker")["spec"][
            "template"
        ]["spec"]
        proxy = next(
            item for item in pod["containers"] if item["name"] == "mas-delegation-proxy"
        )
        settings = environment(proxy)
        self.assertEqual(settings["LISTEN_ADDR"], "127.0.0.1:8090")
        self.assertEqual(settings["MAS_DELEGATION_MODE"], "worker")
        self.assertNotIn("MAS_API_KEY_FILE", settings)
        self.assertNotIn("MAS_OBSERVER_BEARER_FILE", settings)
        key = next(
            volume for volume in pod["volumes"] if volume["name"] == "mas-worker-key"
        )
        self.assertEqual(
            key["secret"]["items"], [{"key": "worker-key", "path": "worker-key"}]
        )
        self.assertFalse(any("observer" in volume["name"] for volume in pod["volumes"]))
        self.assertFalse(
            any(
                doc["kind"] == "Service"
                and doc["metadata"]["name"] == "workflow-mas-a2a-proxy"
                for doc in self.documents
            )
        )
        self.assertIn("urlopen", proxy["readinessProbe"]["exec"]["command"][-1])
        self.assertIn(
            "create_connection", proxy["livenessProbe"]["exec"]["command"][-1]
        )

    def test_worker_can_pause_and_resume_without_replacing_runtime_state(self):
        original = resource(self.documents, "Deployment", "workflow-mas-worker")
        self.assertEqual(original["spec"]["replicas"], 1)
        for replicas in (0, 2):
            with self.subTest(replicas=replicas):
                documents = render(f"mas.worker.replicas={replicas}")
                worker = resource(documents, "Deployment", "workflow-mas-worker")
                self.assertEqual(worker["spec"]["replicas"], replicas)
                self.assertEqual(
                    worker["spec"]["template"], original["spec"]["template"]
                )
                for component in ("praxis", "mas-delegation", "mas-api"):
                    self.assertEqual(
                        resource(documents, "Deployment", "workflow-" + component),
                        resource(self.documents, "Deployment", "workflow-" + component),
                    )
                self.assertEqual(
                    resource(documents, "ConfigMap", "workflow-config"),
                    resource(self.documents, "ConfigMap", "workflow-config"),
                )
        with self.assertRaises(subprocess.CalledProcessError):
            render("mas.worker.replicas=-1")

    def test_adapter_has_its_own_credentials_and_one_process_local_registry(self):
        deployment = resource(self.documents, "Deployment", "workflow-mas-delegation")
        self.assertEqual(deployment["spec"]["replicas"], 1)
        self.assertEqual(deployment["spec"]["strategy"]["type"], "Recreate")
        pod = deployment["spec"]["template"]["spec"]
        container = pod["containers"][0]
        self.assertIn("httpGet", container["readinessProbe"])
        self.assertEqual(container["livenessProbe"]["tcpSocket"], {"port": "http"})
        settings = environment(container)
        self.assertEqual(settings["MAS_SOURCE_BLUEPRINT_ID"], "reviewed-blueprint")
        self.assertEqual(settings["MAS_WORKER_BASE_URL"], "http://127.0.0.1:8090")
        self.assertEqual(
            settings["MAS_OBSERVER_BEARER_FILE"], "/etc/mas-delegation/observer/bearer"
        )
        self.assertFalse(any("TEMPORAL" in name for name in settings))
        credentials = next(
            volume for volume in pod["volumes"] if volume["name"] == "credentials"
        )
        observer = next(
            volume for volume in pod["volumes"] if volume["name"] == "observer"
        )
        self.assertEqual(
            credentials["secret"]["items"],
            [
                {"key": "api-key", "path": "api-key"},
                {"key": "worker-key", "path": "worker-key"},
            ],
        )
        self.assertEqual(observer["secret"]["secretName"], "observer-credential")
        self.assertTrue(container["securityContext"]["readOnlyRootFilesystem"])

    def test_network_policy_denies_direct_mas_service_access(self):
        policy = resource(self.documents, "NetworkPolicy", "workflow-mas-api")["spec"]
        self.assertEqual(
            policy["podSelector"]["matchLabels"]["app.kubernetes.io/component"],
            "mas-api",
        )
        self.assertEqual(policy["policyTypes"], ["Ingress"])
        self.assertEqual(
            {
                entry["podSelector"]["matchLabels"]["app.kubernetes.io/component"]
                for entry in policy["ingress"][0]["from"]
            },
            {"praxis", "mas-delegation"},
        )
        self.assertEqual(
            policy["ingress"][0]["ports"], [{"protocol": "TCP", "port": 8081}]
        )

    def test_delegation_uses_persistent_acme_sessions_without_changing_rotation(self):
        enabled = json.loads(
            resource(self.documents, "ConfigMap", "workflow-bootstrap")["data"][
                "acme-client.json"
            ]
        )
        disabled_documents = render(delegated=False)
        disabled_data = resource(disabled_documents, "ConfigMap", "workflow-bootstrap")[
            "data"
        ]
        disabled = json.loads(disabled_data["acme-client.json"])
        self.assertEqual(
            enabled["attributes"]["client_credentials.use_refresh_token"], "true"
        )
        self.assertNotIn("client_credentials.use_refresh_token", disabled["attributes"])
        for documents in (self.documents, disabled_documents):
            realm = json.loads(
                resource(documents, "ConfigMap", "workflow-bootstrap")["data"][
                    "realm.json"
                ]
            )
            self.assertNotIn("revokeRefreshToken", realm)
            requester = next(
                client
                for client in realm["clients"]
                if client["clientId"] == "workflow-delegation"
            )
            self.assertEqual(
                requester["attributes"][
                    "standard.token.exchange.enableRefreshRequestedTokenType"
                ],
                "SAME_SESSION",
            )

    def test_bootstrap_refuses_to_overwrite_an_existing_nonrenewable_client(self):
        configured = resource(self.documents, "ConfigMap", "workflow-bootstrap")[
            "data"
        ]["acme-client.json"]
        existing = json.loads(configured)
        existing["attributes"].pop("client_credentials.use_refresh_token")
        path = ROOT / "charts/workflow-delegation/files/bootstrap.py"
        spec = importlib.util.spec_from_file_location(
            "delegation_bootstrap_probe", path
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with (
            patch.object(module.Path, "read_text", return_value=configured),
            patch.object(module, "request", return_value=(200, [existing])) as request,
        ):
            with self.assertRaisesRegex(RuntimeError, "refusing to overwrite"):
                module.ensure_federated_client(
                    None, "https://rhbk.example.org", "test", "synthetic-admin"
                )
        request.assert_called_once()
        self.assertEqual(request.call_args.args[1], "GET")

    def test_bootstrap_accepts_rhbk_normalization_and_rejects_claim_drift(self):
        configured = resource(self.documents, "ConfigMap", "workflow-bootstrap")[
            "data"
        ]["acme-client.json"]
        path = ROOT / "charts/workflow-delegation/files/bootstrap.py"
        spec = importlib.util.spec_from_file_location(
            "normalized_bootstrap_probe", path
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        for changed_claim, value in (
            (None, None),
            ("included.client.audience", "another-service"),
            ("access.token.claim", "false"),
            ("id.token.claim", "true"),
            ("userinfo.token.claim", "true"),
        ):
            with self.subTest(changed_claim=changed_claim):
                existing = json.loads(configured)
                # RHBK 26.6.9 adds this default to the created mapper.
                mapper = existing["protocolMappers"][0]["config"]
                mapper["userinfo.token.claim"] = "false"
                if changed_claim:
                    mapper[changed_claim] = value
                with (
                    patch.object(module.Path, "read_text", return_value=configured),
                    patch.object(module, "request", return_value=(200, [existing]))
                    as request,
                ):
                    if changed_claim:
                        with self.assertRaisesRegex(RuntimeError, "refusing to overwrite"):
                            module.ensure_federated_client(
                                None, "https://rhbk.example.org", "test", "synthetic-admin"
                            )
                    else:
                        module.ensure_federated_client(
                            None, "https://rhbk.example.org", "test", "synthetic-admin"
                        )
                request.assert_called_once()
                self.assertEqual(request.call_args.args[1], "GET")

    def test_acme_job_selects_the_adapter_without_a_second_blueprint_setting(self):
        documents = render(
            "mas.test.enabled=true",
            "mas.test.blueprintId=",
            "mas.delegation.agentAUid=reviewed_a",
            "mas.delegation.agentBUid=reviewed_b",
        )
        job = resource(documents, "Job", "workflow-acme-agent")
        settings = environment(job["spec"]["template"]["spec"]["containers"][0])
        self.assertEqual(settings["MAS_DELEGATION_ENABLED"], "true")
        self.assertEqual(settings["MAS_BLUEPRINT_ID"], "reviewed-blueprint")
        self.assertEqual(settings["MAS_EXPECTED_AGENT_A_UID"], "reviewed_a")
        self.assertEqual(settings["MAS_EXPECTED_AGENT_B_UID"], "reviewed_b")
        self.assertEqual(settings["MAS_REQUIRE_POST_EXPIRY_TOKENS"], "false")
        legacy = render(
            "mas.test.enabled=true",
            "mas.test.blueprintId=legacy-blueprint",
            delegated=False,
        )
        legacy_settings = environment(
            resource(legacy, "Job", "workflow-acme-agent")["spec"]["template"]["spec"][
                "containers"
            ][0]
        )
        self.assertEqual(legacy_settings["MAS_DELEGATION_ENABLED"], "false")
        self.assertEqual(legacy_settings["MAS_BLUEPRINT_ID"], "legacy-blueprint")
        with self.assertRaises(subprocess.CalledProcessError):
            render("mas.test.enabled=true", "mas.test.blueprintId=", delegated=False)

    def test_delegated_profile_registers_only_its_enabled_acceptance_hook(self):
        for delegated, enabled, expected in (
            (True, True, {"workflow-acme-agent"}),
            (True, False, set()),
            (False, False, {"workflow-mas"}),
        ):
            with self.subTest(delegated=delegated, enabled=enabled):
                documents = render(
                    "mas.identity.issuerUri=",
                    f"mas.test.enabled={str(enabled).lower()}",
                    delegated=delegated,
                )
                hooks = {
                    doc["metadata"]["name"]
                    for doc in documents
                    if doc["kind"] == "Job"
                    and doc["metadata"].get("annotations", {}).get("helm.sh/hook")
                    == "test"
                }
                self.assertEqual(hooks, expected)

    def test_managed_claim_checks_match_agent_policy_and_enforce_expiry_mode(self):
        documents = render(
            "mas.test.enabled=true", "mas.test.requirePostExpiryTokens=true"
        )
        settings = environment(
            resource(documents, "Job", "workflow-acme-agent")["spec"]["template"][
                "spec"
            ]["containers"][0]
        )
        self.assertEqual(settings["MAS_REQUIRE_POST_EXPIRY_TOKENS"], "true")
        for suffix in ("A", "B"):
            target = "agent-" + suffix.lower()
            agent = resource(documents, "Deployment", "workflow-" + target)
            agent_settings = environment(
                agent["spec"]["template"]["spec"]["containers"][0]
            )
            self.assertEqual(agent_settings["MAS_DELEGATION_ENABLED"], "true")
            self.assertEqual(agent_settings["E2E_CAPTURE_TOKENS"], "false")
            self.assertEqual(
                settings[f"MAS_EXPECTED_AGENT_{suffix}_AUDIENCE"],
                agent_settings[f"AGENT_{suffix}_OAUTH_AUDIENCE"],
            )
            self.assertNotIn("SPIFFE_ENDPOINT_SOCKET", agent_settings)
            self.assertNotIn(f"AGENT_{suffix}_WORKLOAD_JWT_SVID_AUDIENCE", agent_settings)
            self.assertNotIn(f"AGENT_{suffix}_EXPECTED_CALLER_SPIFFE_ID", agent_settings)
            self.assertNotIn(
                "initContainers", agent["spec"]["template"]["spec"]
            )
        with self.assertRaises(subprocess.CalledProcessError):
            render("mas.test.requirePostExpiryTokens=true", delegated=False)

    def test_invalid_profile_configuration_is_rejected(self):
        for setting in (
            "mas.delegation.blueprintId=",
            "mas.delegation.observerCredentials.secretName=",
            "mas.delegation.serviceKeys.secretName=",
            "mas.delegation.identityKeyDirectory.secretName=",
            "mas.enableSpiffe=true",
            "mas.enabled=false",
            "mas.delegation.agentBUid=agent_a",
            "test.captureTokens=true",
            "mas.test.requirePostExpiryTokens=invalid",
        ):
            with (
                self.subTest(setting=setting),
                self.assertRaises(subprocess.CalledProcessError),
            ):
                render(setting)

    def test_disabled_profile_keeps_existing_ingress_and_has_no_adapter(self):
        documents = render(delegated=False)
        for target in ("agent-a", "agent-b"):
            container = resource(documents, "Deployment", "workflow-" + target)["spec"][
                "template"
            ]["spec"]["containers"][0]
            self.assertEqual(environment(container)["MAS_DELEGATION_ENABLED"], "false")
        self.assertFalse(
            any(
                doc["metadata"]["name"] == "workflow-mas-delegation"
                for doc in documents
            )
        )
        chain = ingress(documents)
        self.assertFalse(
            any(item["filter"] == "static_response" for item in chain["filters"])
        )
        router = next(item for item in chain["filters"] if item["filter"] == "router")
        self.assertEqual(router["routes"], [{"path_prefix": "/", "cluster": "mas-api"}])

    @unittest.skipUnless(BINARY.is_file(), "Built Praxis binary is required")
    def test_real_praxis_denies_raw_session_reads_and_mutations(self):
        requests = []

        class Receiver(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                requests.append((self.command, self.path))
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

            do_POST = do_GET
            do_DELETE = do_GET

        backend = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
        threading.Thread(target=backend.serve_forever, daemon=True).start()
        self.addCleanup(backend.server_close)
        self.addCleanup(backend.shutdown)
        chain = ingress(self.documents)
        balancer = next(
            item for item in chain["filters"] if item["filter"] == "load_balancer"
        )
        for cluster in balancer["clusters"]:
            cluster["endpoints"] = [f"127.0.0.1:{backend.server_port}"]
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        local = {
            "listeners": [
                {
                    "name": "mas",
                    "address": f"127.0.0.1:{port}",
                    "filter_chains": ["mas-ingress"],
                }
            ],
            "filter_chains": [chain],
            "insecure_options": {"allow_private_endpoints": True},
        }
        directory = self.enterContext(tempfile.TemporaryDirectory())
        path = Path(directory) / "praxis.json"
        path.write_text(json.dumps(local))
        validation = subprocess.run(
            [str(BINARY), "--validate", "-c", str(path)],
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(validation.returncode, 0, validation.stderr)
        process = subprocess.Popen(
            [str(BINARY), "-c", str(path)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

        def stop():
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)

        self.addCleanup(stop)
        deadline = time.monotonic() + 10
        while True:
            self.assertIsNone(process.poll(), "Praxis exited during startup")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    break
            except OSError:
                if time.monotonic() >= deadline:
                    self.fail("Praxis did not start")
                time.sleep(0.05)

        def call(method, target):
            with closing(
                http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            ) as connection:
                connection.request(method, target)
                response = connection.getresponse()
                response.read()
                return response.status

        for prefix in ("/api/sessions/", "/api/mas/api/sessions/", "/api/%73essions/"):
            for method, endpoint in (
                ("POST", "user.session.create"),
                ("POST", "user.session.submit"),
                ("POST", "session.cancel"),
                ("DELETE", "session.delete"),
                ("GET", "session.state.get"),
                ("GET", "session.status.get"),
                ("GET", "session.user.list"),
            ):
                with self.subTest(method=method, target=prefix + endpoint):
                    self.assertEqual(call(method, prefix + endpoint), 403)
        self.assertEqual(call("POST", "/_praxis/mas/runs-foreign"), 403)
        self.assertEqual(requests, [])
        for method, target in (
            ("GET", "/api/health/"),
            ("GET", "/api/mas/api/health/"),
            ("POST", "/_praxis/mas/runs"),
            ("POST", "/_praxis/mas/runs/run-one/submit"),
            ("GET", "/_praxis/mas/runs/run-one/state"),
            ("POST", "/_praxis/mas/runs/run-one/cancel"),
        ):
            self.assertEqual(call(method, target), 200)
        self.assertEqual(len(requests), 6)


if __name__ == "__main__":
    unittest.main()
