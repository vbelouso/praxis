"""Repeatable deployment of the checked-in MAS demo blueprint."""

import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
from urllib.error import HTTPError


ROOT = Path(__file__).resolve().parents[1]


class BlueprintDeploymentTests(unittest.TestCase):
    def setUp(self):
        path = ROOT / "demo/mas/deploy.py"
        self.assertTrue(path.exists(), "The one-shot deployment command is missing")
        spec = importlib.util.spec_from_file_location("mas_blueprint_deploy", path)
        self.deploy = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.deploy)
        self.blueprint = self.deploy.load_blueprint("workflow", "workflow-delegation")

    def test_blueprint_has_no_external_inventory_references(self):
        self.assertNotIn("$ref:", json.dumps(self.blueprint))
        local_ids = {
            item["rid"]
            for category in ("nodes", "llms", "conditions")
            for item in self.blueprint[category]
        }
        for step in self.blueprint["plan"]:
            self.assertIn(step["node"], local_ids)
        orchestrator = next(n for n in self.blueprint["nodes"] if n["rid"] == "orchestrator")
        self.assertIn(orchestrator["config"]["llm"], local_ids)

    def test_redeploy_updates_the_same_blueprint(self):
        documents = []
        writes = []

        def api(method, path, payload=None):
            if method == "GET":
                return {"items": documents, "total": len(documents)}
            writes.append((method, payload))
            document = json.loads(payload["blueprintRaw"])
            if method == "POST":
                documents.append({"blueprint_id": "saved-id", "spec_dict": document})
            else:
                documents[0]["spec_dict"] = document
            return {"blueprint_id": "saved-id"}

        self.assertEqual(self.deploy.deploy(api, self.blueprint), ("saved-id", "created"))
        self.blueprint["description"] = "Updated source"
        self.assertEqual(self.deploy.deploy(api, self.blueprint), ("saved-id", "updated"))
        self.assertEqual([w[0] for w in writes], ["POST", "PUT"])
        self.assertEqual(writes[1][1]["blueprintId"], "saved-id")
        self.assertEqual(len(documents), 1)

    def test_existing_blueprint_on_later_page_is_updated(self):
        calls = []

        def api(method, path, payload=None):
            calls.append((method, path, payload))
            if method == "PUT":
                return {"blueprint_id": "existing"}
            if "skip=100" in path:
                return {"items": [{"blueprint_id": "existing", "spec_dict": self.blueprint}], "total": 101}
            return {"items": [{"spec_dict": {"name": "other"}}] * 100, "total": 101}

        self.assertEqual(self.deploy.deploy(api, self.blueprint), ("existing", "updated"))
        self.assertEqual(calls[-1][0], "PUT")

    def test_duplicates_stop_without_modifying_any_blueprint(self):
        calls = []

        def api(method, path, payload=None):
            calls.append(method)
            return {"items": [{"spec_dict": self.blueprint}] * 2, "total": 2}

        with self.assertRaisesRegex(RuntimeError, "Multiple"):
            self.deploy.deploy(api, self.blueprint)
        self.assertEqual(calls, ["GET"])

    def test_release_and_namespace_select_the_agent_services(self):
        blueprint = self.deploy.load_blueprint("example", "demo")
        agents = {node["rid"]: node["config"]["base_url"] for node in blueprint["nodes"]
                  if node["type"] == "a2a_agent_node"}
        self.assertEqual(agents["agent_a"], "http://example-agent-a.demo.svc.cluster.local:8080/")
        self.assertEqual(agents["agent_b"], "http://example-agent-b.demo.svc.cluster.local:8080/")

    def test_default_token_file_is_relative_to_the_script(self):
        responses = [{"items": [], "total": 0}, {"blueprint_id": "saved-id"},
                     {"blueprint_id": "saved-id", "spec_dict": self.blueprint}]
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            (folder / ".private").mkdir()
            (folder / ".private/token").write_text("default-sso-token")
            (folder / "orchestrator-a2a.blueprint.json").write_text(json.dumps(self.blueprint))
            with patch.object(self.deploy, "__file__", str(folder / "deploy.py")), \
                    patch("sys.argv", ["deploy.py", "--base-url", "https://mas.example.test/api"]), \
                    patch.object(self.deploy, "build_opener") as opener, \
                    patch.object(self.deploy, "publish_inventory", return_value=self.blueprint), \
                    patch("sys.stdout", new_callable=io.StringIO):
                opener.return_value.open.side_effect = lambda *a, **kw: io.BytesIO(
                    json.dumps(responses.pop(0)).encode())
                self.deploy.main()
                for request in opener.return_value.open.call_args_list:
                    self.assertEqual(request.args[0].get_header("Authorization"), "Bearer default-sso-token")

    def test_one_command_discovers_route_saves_and_resolves_blueprint(self):
        responses = [
            {"resources": [], "pagination": {"has_more": False}},
            {"rid": "llm-id"}, {"rid": "orchestrator-id"},
            {"rid": "agent-a-id"}, {"rid": "agent-b-id"},
            {"items": [], "total": 0},
            {"blueprint_id": "saved-id"},
            {"blueprint_id": "saved-id", "spec_dict": self.blueprint},
        ]
        requests = []

        def open_request(request, timeout):
            requests.append(request)
            return io.BytesIO(json.dumps(responses.pop(0)).encode())

        route = subprocess.CompletedProcess([], 0, json.dumps({
            "spec": {"host": "mas.example.test", "tls": {"termination": "edge"}}
        }))
        bootstrap = subprocess.CompletedProcess([], 0, '{"admin_user":"user@example.test"}')
        with tempfile.TemporaryDirectory() as directory:
            token_file = Path(directory) / "token"
            token_file.write_text(json.dumps({"access_token": "synthetic-test-token"}))
            with patch("sys.argv", ["deploy.py", "--token-file", str(token_file)]), \
                    patch.object(self.deploy.subprocess, "run", side_effect=[route, bootstrap]) as oc, \
                    patch.object(self.deploy, "build_opener") as opener, \
                    patch("sys.stdout", new_callable=io.StringIO) as output:
                opener.return_value.open.side_effect = open_request
                self.deploy.main()
                self.assertIn("blueprint_created=true", output.getvalue())
                self.assertIn("admin_user=user@example.test", output.getvalue())
                self.assertNotIn("synthetic-test-token", output.getvalue())
        self.assertIn("workflow-mas", oc.call_args_list[0].args[0])
        bootstrap_call = oc.call_args_list[1]
        self.assertIn("deployment/workflow-mas-api", bootstrap_call.args[0])
        self.assertEqual(bootstrap_call.args[0][-1], "--internal-bootstrap-admin")
        self.assertEqual(bootstrap_call.kwargs["input"], "synthetic-test-token")
        self.assertNotIn("synthetic-test-token", str(bootstrap_call.args))
        self.assertEqual([r.get_method() for r in requests], ["GET"] + ["POST"] * 4 + ["GET", "POST", "GET"])
        self.assertTrue(all(r.full_url.startswith("https://mas.example.test/api/") for r in requests))
        self.assertTrue(all(r.get_header("Authorization") == "Bearer synthetic-test-token" for r in requests))
        saved = json.loads(json.loads(requests[-2].data)["blueprintRaw"])
        self.assertEqual(saved["llms"], [{"rid": "$ref:llm-id"}])
        self.assertEqual(saved["plan"][1]["node"], "$ref:orchestrator-id")

    def test_inventory_is_created_once_and_reused_with_correct_blueprint_links(self):
        resources, writes = [], []

        def api(method, path, payload=None):
            if method == "GET":
                return {"resources": resources, "pagination": {"has_more": False}}
            writes.append((method, payload))
            if method == "POST":
                resource = {**payload, "rid": "resource-" + str(len(resources))}
                resources.append(resource)
            else:
                resource = next(r for r in resources if r["rid"] == payload["resourceId"])
                resource.update(payload)
            return resource

        with patch("sys.stdout", new_callable=io.StringIO):
            first = self.deploy.publish_inventory(api, self.blueprint)
            second = self.deploy.publish_inventory(api, self.blueprint)
        self.assertEqual(first, second)
        self.assertEqual(len(resources), 4)
        self.assertEqual([w[0] for w in writes], ["POST"] * 4 + ["PUT"] * 4)
        self.assertEqual(resources[1]["config"]["llm"], "$ref:resource-0")
        self.assertEqual(first["llms"], [{"rid": "$ref:resource-0"}])
        self.assertEqual(first["plan"][1]["node"], "$ref:resource-1")
        for original, linked in zip(self.blueprint["plan"], first["plan"]):
            self.assertEqual(original["uid"], linked["uid"])
            self.assertEqual(original.get("after"), linked.get("after"))
            self.assertEqual(original.get("branches"), linked.get("branches"))
        self.assertNotIn("$ref:", json.dumps(self.blueprint))

    def test_inventory_name_conflicts_stop_before_writes(self):
        llm = self.blueprint["llms"][0]
        for resources in ([llm, llm], [{**llm, "type": "different-type"}]):
            with self.subTest(resources=resources):
                api = Mock(return_value={"resources": [{**r, "category": "llms"} for r in resources],
                                         "pagination": {"has_more": False}})
                with self.assertRaises(RuntimeError):
                    self.deploy.publish_inventory(api, self.blueprint)
                self.assertEqual(api.call_count, 1)

    def test_bootstrap_denial_stops_before_blueprint_requests(self):
        route = subprocess.CompletedProcess([], 0, json.dumps({
            "spec": {"host": "mas.example.test", "tls": {"termination": "edge"}}
        }))
        denied = subprocess.CalledProcessError(1, ["oc", "exec"], stderr="sensitive diagnostic")
        with tempfile.TemporaryDirectory() as directory:
            token_file = Path(directory) / "token"
            token_file.write_text("synthetic-secret")
            with patch("sys.argv", ["deploy.py", "--token-file", str(token_file)]), \
                    patch.object(self.deploy.subprocess, "run", side_effect=[route, denied]), \
                    patch.object(self.deploy, "build_opener") as opener:
                with self.assertRaises(SystemExit) as error:
                    self.deploy.main()
                self.assertIn("bootstrap", str(error.exception))
                self.assertNotIn("sensitive", str(error.exception))
                opener.return_value.open.assert_not_called()

    def test_admin_denial_stops_without_writes_or_credential_disclosure(self):
        with tempfile.TemporaryDirectory() as directory:
            token_file = Path(directory) / "token"
            token_file.write_text("synthetic-secret")
            with patch("sys.argv", ["deploy.py", "--token-file", str(token_file),
                                    "--base-url", "https://mas.example.test/api"]), \
                    patch.object(self.deploy, "build_opener") as opener, \
                    patch.object(self.deploy.subprocess, "run") as oc:
                opener.return_value.open.side_effect = HTTPError(
                    "https://mas.example.test", 403, "secret-body", {}, None)
                self.addCleanup(opener.return_value.open.side_effect.close)
                with self.assertRaises(SystemExit) as error:
                    self.deploy.main()
                self.assertIn("admin bearer", str(error.exception))
                self.assertNotIn("secret", str(error.exception))
                self.assertEqual(opener.return_value.open.call_count, 1)
                self.assertEqual(opener.return_value.open.call_args.args[0].get_method(), "GET")
                oc.assert_not_called()


class AdminBootstrapTests(unittest.TestCase):
    def setUp(self):
        path = ROOT / "demo/mas/deploy.py"
        spec = importlib.util.spec_from_file_location("mas_blueprint_deploy", path)
        deploy = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(deploy)
        self.bootstrap = deploy

    def test_script_can_load_in_python_c_without_a_local_blueprint_file(self):
        source = (ROOT / "demo/mas/deploy.py").read_text()
        result = subprocess.run([sys.executable, "-c", source, "--help"],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("--token-file", result.stdout)

    def test_only_verified_identity_is_added_and_existing_admins_are_preserved(self):
        admins = ["acme-agent"]
        validator = Mock()
        validator.validate.return_value = SimpleNamespace(username="user@example.test", user_id="subject")
        collection = Mock()

        def update(query, operation):
            self.assertEqual(query, {"_id": "app_settings"})
            self.assertNotIn("admin_list", operation.get("$set", {}))
            username = operation["$addToSet"]["admin_list"]
            if username not in admins:
                admins.append(username)
            return SimpleNamespace(matched_count=1)

        collection.update_one.side_effect = update
        collection.find_one.side_effect = lambda query: {"admin_list": list(admins)}
        for _ in range(2):
            self.assertEqual(self.bootstrap.ensure_admin("token", validator, collection), "user@example.test")
        self.assertEqual(admins, ["acme-agent", "user@example.test"])
        validator.validate.assert_called_with("token")

    def test_invalid_token_never_changes_permissions(self):
        validator, collection = Mock(), Mock()
        validator.validate.side_effect = ValueError("invalid signature")
        with self.assertRaises(ValueError):
            self.bootstrap.ensure_admin("untrusted-token", validator, collection)
        collection.update_one.assert_not_called()

    def test_valid_token_without_identity_never_changes_permissions(self):
        validator, collection = Mock(), Mock()
        validator.validate.return_value = SimpleNamespace(username=None, user_id=None)
        with self.assertRaisesRegex(RuntimeError, "identity"):
            self.bootstrap.ensure_admin("token", validator, collection)
        collection.update_one.assert_not_called()


if __name__ == "__main__":
    unittest.main()
