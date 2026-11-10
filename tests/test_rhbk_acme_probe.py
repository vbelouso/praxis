"""Keep live credential-probe evidence redacted and its realm isolated."""

import importlib.util
import io
import json
import subprocess
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


PATH = Path(__file__).resolve().parents[1] / "scripts/verify-rhbk-acme-renewal.py"
SPEC = importlib.util.spec_from_file_location("rhbk_acme_probe", PATH)
PROBE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PROBE)


class ProbeSafetyTests(unittest.TestCase):
    def probe(self):
        return PROBE.Probe(
            SimpleNamespace(
                issuer="https://example.org/realms/source",
                namespace="test",
                release="custom",
                trust_domain="example.org",
                isolated_realm=True,
                preserve_source_rotation=False,
                requester_client_id="requester",
            )
        )

    def test_oauth_evidence_does_not_reflect_credentials(self):
        secret = "eyJsecret.eyJaccess.signature"
        for body in (
            {"error": secret, "error_description": secret, "access_token": secret},
            {"error": "invalid_request", "error_description": secret},
        ):
            evidence = PROBE.oauth_error_evidence(body)
            self.assertNotIn(secret, json.dumps(evidence))
            self.assertEqual(evidence["reason"], "unclassified")
            self.assertEqual(set(evidence), {"oauth_error", "reason"})

    def test_expected_rejection_has_a_fixed_classification(self):
        evidence = PROBE.oauth_error_evidence(
            {
                "error": "invalid_request",
                "error_description": "Refresh token not valid as requested_token_type because creating a new session is needed",
            }
        )
        self.assertEqual(
            evidence,
            {
                "oauth_error": "invalid_request",
                "reason": "subject_token_requires_new_session",
            },
        )

    def test_isolated_policy_does_not_mutate_source_or_copy_client_secrets(self):
        requester = {
            "id": "source-requester-id",
            "clientId": "requester",
            "secret": "never-copy-this-secret",
            "attributes": {"standard.token.exchange.enabled": "true"},
            "protocolMappers": [{"id": "source-mapper", "name": "audience"}],
        }
        acme = {
            "clientId": "acme-agent-workload",
            "attributes": {"jwt.credential.sub": "spiffe://example.org/acme"},
        }
        providers = [{"alias": "spiffe", "providerId": "spiffe", "enabled": True}]
        original = json.dumps([requester, acme, providers], sort_keys=True)
        realm = PROBE.isolated_realm_configuration(
            "praxis-renewal-unique", requester, acme, providers, []
        )
        self.assertEqual(
            original, json.dumps([requester, acme, providers], sort_keys=True)
        )
        self.assertNotIn("never-copy-this-secret", json.dumps(realm))
        self.assertNotIn("source-mapper", json.dumps(realm))
        self.assertNotIn("source-requester-id", json.dumps(realm))
        self.assertTrue(realm["revokeRefreshToken"])
        self.assertEqual(realm["refreshTokenMaxReuse"], 0)
        self.assertEqual(
            realm["clients"][1]["attributes"]["client_credentials.use_refresh_token"],
            "true",
        )
        self.assertEqual(
            realm["clients"][0]["attributes"][
                "standard.token.exchange.enableRefreshRequestedTokenType"
            ],
            "SAME_SESSION",
        )

    def test_standard_scopes_are_created_once_by_the_temporary_realm(self):
        realm = PROBE.isolated_realm_configuration(
            "temporary",
            {},
            {},
            [{"alias": "spiffe"}],
            [{"name": "basic"}, {"name": "profile"}, {"name": "agent.invoke"}],
        )
        self.assertEqual(
            [scope["name"] for scope in realm["clientScopes"]], ["agent.invoke"]
        )
        self.assertEqual(realm["attributes"]["CreateDefaultClientScopes"], "true")

    def test_identity_pod_uses_requested_release_without_service_selector_labels(self):
        args = SimpleNamespace(
            issuer="https://example.org/realms/source",
            namespace="test",
            release="custom",
            trust_domain="example.org",
            isolated_realm=False,
        )
        probe = PROBE.Probe(args)
        with patch.object(
            probe,
            "oc",
            side_effect=[
                "",
                json.dumps({"status": {"phase": "Running"}}),
                "PROBE_READY",
            ],
        ) as oc:
            with patch.object(probe, "event"):
                _, identity = probe.identity_pod("praxis")
        manifest = json.loads(oc.call_args_list[0].kwargs["input"])
        self.assertEqual(
            manifest["metadata"]["labels"]["app.kubernetes.io/instance"], "custom"
        )
        self.assertNotIn("app.kubernetes.io/component", manifest["metadata"]["labels"])
        self.assertEqual(manifest["spec"]["serviceAccountName"], "custom-praxis")
        self.assertEqual(identity, "spiffe://example.org/ns/test/sa/custom-praxis")

    def test_malformed_error_fields_cannot_escape_redaction(self):
        for body in (["secret"], {"error": {"token": "secret"}}, None):
            self.assertEqual(
                PROBE.oauth_error_evidence(body),
                {"oauth_error": "unrecognized", "reason": "unclassified"},
            )

    def test_cleanup_deletes_only_owned_pods_in_one_bounded_request(self):
        args = SimpleNamespace(
            issuer="https://example.org/realms/source",
            namespace="test",
            isolated_realm=False,
        )
        probe = PROBE.Probe(args)
        probe.created = ["owned-one", "owned-two"]
        pods = {
            "items": [
                {
                    "metadata": {
                        "name": name,
                        "labels": {PROBE.OWNERSHIP_MARKER: probe.probe_id},
                    }
                }
                for name in probe.created
            ]
        }
        with patch.object(probe, "oc", side_effect=[json.dumps(pods), ""]) as oc:
            probe.cleanup()
        self.assertEqual(oc.call_count, 2)
        self.assertEqual(oc.call_args_list[0].args[:2], ("get", "pod"))
        self.assertEqual(
            oc.call_args.args[:4], ("delete", "pod", "owned-one", "owned-two")
        )
        self.assertNotIn("--all", oc.call_args.args)
        self.assertEqual(
            probe.evidence["cleanup"], {"owned-one": "deleted", "owned-two": "deleted"}
        )

    def test_lost_pod_creation_response_cleans_owned_resources_only(self):
        for kind in ("identity", "agent"):
            for disposition in ("owned", "unrelated", "absent"):
                with self.subTest(kind=kind, disposition=disposition):
                    probe = self.probe()
                    probe.evidence["passed"] = True
                    resources, deleted = {}, []

                    def oc(*args, input=None, **kwargs):
                        if args[:2] == ("get", "deployment"):
                            return json.dumps(
                                {
                                    "spec": {
                                        "template": {
                                            "spec": {"containers": [{"env": []}]}
                                        }
                                    }
                                }
                            )
                        if args[0] == "create":
                            pod = json.loads(input)
                            name = pod["metadata"]["name"]
                            self.assertIn(name, probe.created)
                            self.assertIn(name, probe.evidence["temporary_pods"])
                            if disposition != "absent":
                                if disposition == "unrelated":
                                    pod["metadata"]["labels"][
                                        PROBE.OWNERSHIP_MARKER
                                    ] = "another-probe"
                                resources[name] = pod
                            raise TimeoutError("creation response lost")
                        if args[:2] == ("get", "pod"):
                            return json.dumps({"items": list(resources.values())})
                        if args[:2] == ("delete", "pod"):
                            deleted.extend(args[2 : 2 + len(probe.created)])
                            return ""
                        self.fail("Unexpected probe command")

                    with patch.object(probe, "oc", side_effect=oc):
                        with self.assertRaises(TimeoutError):
                            if kind == "identity":
                                probe.identity_pod("praxis")
                            else:
                                probe.agent_pod("agent-a")
                        probe.cleanup()
                    name = probe.created[0]
                    expected = {
                        "owned": "deleted",
                        "unrelated": "ownership_mismatch",
                        "absent": "not_found",
                    }[disposition]
                    self.assertEqual(probe.evidence["cleanup"][name], expected)
                    self.assertEqual(deleted, [name] if disposition == "owned" else [])
                    self.assertEqual(
                        probe.evidence["passed"], disposition != "unrelated"
                    )

    def test_lost_realm_creation_response_cleans_owned_realm_only(self):
        for disposition in ("owned", "unrelated", "absent"):
            with self.subTest(disposition=disposition):
                probe = self.probe()
                probe.evidence["passed"] = True
                committed, deleted = {}, []

                def admin(method, path, body=None, **kwargs):
                    if method == "POST":
                        self.assertEqual(probe.temporary_realm, body["realm"])
                        if disposition != "absent":
                            committed.update(json.loads(json.dumps(body)))
                            if disposition == "unrelated":
                                committed["attributes"][PROBE.OWNERSHIP_MARKER] = (
                                    "another-probe"
                                )
                        raise TimeoutError("creation response lost")
                    if path == "/" + str(probe.temporary_realm):
                        if method == "GET":
                            self.assertTrue(kwargs["missing_ok"])
                            return committed or None
                        deleted.append(path)
                        return None
                    if path.endswith("/clients?clientId=requester"):
                        return [{"clientId": "requester"}]
                    if path.endswith("/clients?clientId=acme-agent-workload"):
                        return [{"clientId": "acme-agent-workload"}]
                    if path.endswith("/identity-provider/instances"):
                        return [{"alias": "spiffe"}]
                    if path.endswith("/client-scopes"):
                        return []
                    return {"revokeRefreshToken": False}

                with (
                    patch.object(probe, "admin_login"),
                    patch.object(probe, "admin", side_effect=admin),
                ):
                    with self.assertRaises(TimeoutError):
                        probe.isolate_realm()
                    probe.cleanup()
                expected = {
                    "owned": "deleted",
                    "unrelated": "ownership_mismatch",
                    "absent": "not_found",
                }[disposition]
                self.assertEqual(probe.evidence["cleanup"]["temporary_realm"], expected)
                self.assertEqual(
                    deleted,
                    ["/" + probe.temporary_realm] if disposition == "owned" else [],
                )
                self.assertEqual(probe.evidence["passed"], disposition != "unrelated")

    def test_unverified_pod_ownership_prevents_deletion(self):
        probe = self.probe()
        probe.created = ["unverified"]
        probe.evidence["passed"] = True
        with patch.object(probe, "oc", side_effect=TimeoutError) as oc:
            probe.cleanup()
        oc.assert_called_once()
        self.assertEqual(
            probe.evidence["cleanup"], {"unverified": "deletion_unverified"}
        )
        self.assertFalse(probe.evidence["passed"])

    def test_cleanup_deletes_owned_pods_despite_unrelated_or_absent_intents(self):
        probe = self.probe()
        probe.created = ["owned", "unrelated", "absent"]
        pods = {
            "items": [
                {
                    "metadata": {
                        "name": name,
                        "labels": {PROBE.OWNERSHIP_MARKER: marker},
                    }
                }
                for name, marker in (("owned", probe.probe_id), ("unrelated", "other"))
            ]
        }
        with patch.object(probe, "oc", side_effect=[json.dumps(pods), ""]) as oc:
            probe.cleanup()
        self.assertEqual(oc.call_args.args[:3], ("delete", "pod", "owned"))
        self.assertNotIn("unrelated", oc.call_args.args)
        self.assertNotIn("absent", oc.call_args.args)
        self.assertEqual(
            probe.evidence["cleanup"],
            {
                "owned": "deleted",
                "unrelated": "ownership_mismatch",
                "absent": "not_found",
            },
        )

    def test_missing_realm_is_an_allowed_cleanup_observation(self):
        probe = self.probe()
        probe.admin_token = "synthetic-admin"
        error = PROBE.urllib.error.HTTPError(
            "https://example.org/admin/realms/missing",
            404,
            "Not Found",
            {},
            io.BytesIO(),
        )
        with patch.object(probe.opener, "open", side_effect=error):
            self.assertIsNone(probe.admin("GET", "/missing", missing_ok=True))
        self.assertTrue(error.closed)

    def test_success_evidence_does_not_copy_malformed_expiry_or_refresh_token(self):
        args = SimpleNamespace(
            issuer="https://example.org/realms/source",
            namespace="test",
            isolated_realm=False,
        )
        probe = PROBE.Probe(args)
        response = io.StringIO(
            json.dumps(
                {
                    "access_token": "access-secret",
                    "refresh_token": "refresh-secret",
                    "expires_in": "expiry-secret",
                }
            )
        )
        response.status = 200
        with patch.object(probe, "assertion", return_value="assertion-secret"):
            with patch.object(probe.opener, "open", return_value=response):
                with patch.object(probe, "event") as event:
                    probe.form(
                        "test",
                        ("pod", "spiffe://example.org/test"),
                        {"grant_type": "client_credentials"},
                    )
        self.assertEqual(
            event.call_args.kwargs,
            {"http_status": 200, "refresh_token_returned": True, "expires_in": None},
        )
        self.assertNotIn("secret", repr(event.call_args))

    def test_default_success_logs_out_its_test_grant_without_recording_secrets(self):
        args = SimpleNamespace(
            issuer="https://example.org/realms/source",
            namespace="test",
            isolated_realm=False,
        )
        probe = PROBE.Probe(args)
        probe.renewable_cleanup = (
            ("pod", "spiffe://example.org/test"),
            "refresh-secret",
        )
        response = io.StringIO("")
        response.status = 204
        with patch.object(probe, "assertion", return_value="assertion-secret"):
            with patch.object(probe.opener, "open", return_value=response):
                probe.cleanup()
        self.assertEqual(probe.evidence["cleanup"], {"test_grant": "logged_out"})
        self.assertNotIn("secret", json.dumps(probe.evidence))

    def test_isolated_profile_can_preserve_the_source_rotation_policy(self):
        realm = PROBE.isolated_realm_configuration(
            "temporary",
            {},
            {},
            [{"alias": "spiffe"}],
            [],
            revoke_refresh_token=False,
            refresh_token_max_reuse=3,
        )
        self.assertFalse(realm["revokeRefreshToken"])
        self.assertEqual(realm["refreshTokenMaxReuse"], 3)
        self.assertEqual(
            realm["clients"][1]["attributes"]["client_credentials.use_refresh_token"],
            "true",
        )

    def test_missing_source_spiffe_provider_fails_before_realm_creation(self):
        with self.assertRaises(PROBE.ProbeFailure):
            PROBE.isolated_realm_configuration("temporary", {}, {}, [], [])

    def test_cluster_failure_never_copies_captured_secrets_to_exception(self):
        args = SimpleNamespace(
            issuer="https://example.org/realms/source",
            namespace="test",
            isolated_realm=False,
        )
        probe = PROBE.Probe(args)
        with patch.object(
            PROBE.subprocess,
            "run",
            return_value=SimpleNamespace(
                returncode=1, stdout="secret-token", stderr="secret-token"
            ),
        ):
            with self.assertRaises(PROBE.ProbeFailure) as caught:
                probe.oc("get", "pods")
        self.assertNotIn("secret-token", str(caught.exception))


class RedirectSafetyTests(unittest.TestCase):
    def setUp(self):
        self.received = []
        self.redirect_status = 302
        self.redirect_url = None
        test = self

        class Receiver(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle_request(self):
                body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
                test.received.append(
                    (self.server.server_port, self.path, dict(self.headers), body)
                )
                if self.path == "/target":
                    self.send_response(200)
                    self.send_header("Content-Length", "2")
                    self.end_headers()
                    self.wfile.write(b"{}")
                else:
                    self.send_response(test.redirect_status)
                    self.send_header("Location", test.redirect_url)
                    self.send_header("Content-Length", "0")
                    self.end_headers()

            do_GET = handle_request
            do_POST = handle_request

        self.source = self.start_server(Receiver)
        self.destination = self.start_server(Receiver)
        self.source_url = f"http://127.0.0.1:{self.source.server_port}"
        self.probe = PROBE.Probe(
            SimpleNamespace(
                issuer="https://example.org/realms/source",
                namespace="test",
                isolated_realm=False,
                admin_secret="unused-synthetic-secret",
            )
        )
        # Only controlled loopback HTTP peers are used; no live credentials or
        # Kubernetes access is needed to test redirect behavior.
        self.probe.server_base = self.source_url
        self.probe.issuer = self.source_url + "/realms/source"
        self.probe.admin_token = "synthetic-admin"

    def start_server(self, handler):
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()

        def close():
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

        self.addCleanup(close)
        return server

    def set_redirect(self, origin, status):
        port = (
            self.source.server_port
            if origin == "same"
            else self.destination.server_port
        )
        self.redirect_url = f"http://127.0.0.1:{port}/target"
        self.redirect_status = status
        self.received.clear()

    def assert_no_redirect_request(self):
        self.assertEqual(len(self.received), 1)
        self.assertEqual(self.received[0][0], self.source.server_port)
        self.assertNotEqual(self.received[0][1], "/target")

    def test_all_probe_credentials_reject_same_and_cross_origin_redirects(self):
        secret = json.dumps(
            {
                "data": {
                    key: PROBE.base64.b64encode(value.encode()).decode()
                    for key, value in (
                        ("username", "synthetic-user"),
                        ("password", "synthetic-password"),
                    )
                }
            }
        )
        identity = ("synthetic-pod", "spiffe://example.org/synthetic")
        for origin in ("same", "cross"):
            for status in (301, 302, 303, 307, 308):
                for operation in (
                    "admin_get",
                    "admin_post",
                    "login",
                    "token",
                    "logout",
                ):
                    with self.subTest(
                        origin=origin, status=status, operation=operation
                    ):
                        self.set_redirect(origin, status)
                        with (
                            patch.object(self.probe, "oc", return_value=secret),
                            patch.object(
                                self.probe, "assertion", return_value="synthetic-svid"
                            ),
                        ):
                            if operation == "logout":
                                self.probe.renewable_cleanup = (
                                    identity,
                                    "synthetic-refresh",
                                )
                                self.probe.cleanup()
                                self.assertEqual(
                                    self.probe.evidence["cleanup"]["test_grant"],
                                    "logout_failed",
                                )
                            else:
                                with self.assertRaisesRegex(
                                    PROBE.ProbeFailure,
                                    "Credential-bearing HTTP redirects are forbidden",
                                ) as caught:
                                    if operation == "admin_get":
                                        self.probe.admin("GET", "/source")
                                    elif operation == "admin_post":
                                        self.probe.admin("POST", "/source", {})
                                    elif operation == "login":
                                        self.probe.admin_login()
                                    else:
                                        self.probe.form(
                                            "redirect_test",
                                            identity,
                                            {"grant_type": "client_credentials"},
                                        )
                                self.assertNotIn("synthetic", str(caught.exception))
                        self.assert_no_redirect_request()
                        headers = self.received[0][2]
                        if operation.startswith("admin_"):
                            self.assertEqual(
                                headers["Authorization"], "Bearer synthetic-admin"
                            )
                        self.assertNotIn("synthetic", json.dumps(self.probe.evidence))

    def test_embedded_agent_worker_rejects_same_and_cross_origin_redirects(self):
        for origin in ("same", "cross"):
            for status in (301, 302, 303, 307, 308):
                with self.subTest(origin=origin, status=status):
                    self.set_redirect(origin, status)
                    result = self.run_agent_worker("/source")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Agent HTTP redirects are forbidden", result.stderr)
                    self.assertNotIn("synthetic-oauth", result.stderr)
                    self.assertNotIn("synthetic-svid", result.stderr)
                    self.assertEqual(result.stdout, "")
                    self.assert_no_redirect_request()
                    headers = self.received[0][2]
                    self.assertEqual(headers["Authorization"], "Bearer synthetic-oauth")
                    self.assertEqual(headers["X-Spiffe-Jwt-Svid"], "synthetic-svid")

    def run_agent_worker(self, path):
        return subprocess.run(
            [sys.executable, "-B", "-c", PROBE.AGENT_REQUEST_WORKER],
            input=json.dumps(
                {
                    "url": self.source_url + path,
                    "headers": {
                        "Authorization": "Bearer synthetic-oauth",
                        "x-spiffe-jwt-svid": "synthetic-svid",
                        "Content-Type": "application/json",
                    },
                    "body": {"message": "synthetic"},
                }
            ),
            capture_output=True,
            text=True,
            timeout=5,
        )

    def test_embedded_agent_worker_still_reads_a_direct_response(self):
        result = self.run_agent_worker("/target")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {})
        self.assertEqual(len(self.received), 1)


if __name__ == "__main__":
    unittest.main()
