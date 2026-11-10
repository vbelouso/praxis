"""Exercise the real adapter HTTP transport against controlled MAS/Praxis peers."""

import base64
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import socket
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit
from uuid import uuid4

sys.path.insert(
    0, str(Path(__file__).resolve().parents[1] / "charts/workflow-delegation/files")
)
from mas_delegation import MasDelegationAdapter, TransportError
from mas_delegation.server import (
    Application,
    HttpTransport,
    PUBLIC_ROOT,
    Server,
    SocketDeadline,
    Handler,
    bearer,
    bearer_file,
    pinned_agent_cards,
    observe_pending,
)

API = "Bearer mas_api_test"
WORKER = "Bearer mas_worker_test"
OBSERVER = "Bearer independent_observer"


def caller(subject):
    payload = (
        base64.urlsafe_b64encode(
            json.dumps({"iss": "https://issuer.test", "sub": subject}).encode()
        )
        .decode()
        .rstrip("=")
    )
    return "Bearer header." + payload + ".synthetic-auth-fixture"


def template():
    return {
        "spec_dict": {
            "name": "Wire fixture",
            "nodes": [
                {
                    "rid": "agent-" + suffix,
                    "type": "a2a_agent_node",
                    "config": {
                        "type": "a2a_agent_node",
                        "base_url": "http://existing/",
                    },
                }
                for suffix in ("a", "b")
            ],
            "plan": [
                {"uid": "agent_" + suffix, "node": "agent-" + suffix}
                for suffix in ("a", "b")
            ],
        }
    }


class WireTests(unittest.TestCase):
    def start_server(self, server):
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()

        def close():
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)

        self.addCleanup(close)
        return server.server_port

    def setUp(self):
        self.calls, self.sessions = [], {}
        self.grants = {}
        self.submit_rejection = None
        self.truncate_rejection_body = False
        self.truncate_submit_response = False
        self.stream_release = threading.Event()
        self.stream_finished = threading.Event()
        self.stream_aborted = threading.Event()
        self.continuous_stream = False
        self.agent_rejection = None
        self.truncate_stream_response = False
        self.drip_stream_framing = False
        test = self

        class Backend(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle_request(self):
                length = int(self.headers.get("Content-Length", "0"))
                data = self.rfile.read(length)
                body = json.loads(data) if data else None
                test.calls.append((self.command, self.path, dict(self.headers), body))
                path = urlsplit(self.path)
                query = parse_qs(path.query)
                authorization = self.headers.get("Authorization")
                status, response = 200, None
                if path.path.endswith("session.user.list"):
                    status, response = (
                        (200, [])
                        if authorization in {caller("alice"), caller("bob")}
                        else (401, {"error": "reflected-secret-must-not-leak"})
                    )
                elif path.path.startswith("/_praxis/delegations/"):
                    if authorization != API:
                        status = 403
                    else:
                        key = self.headers["x-workflow-id"]
                        if path.path.endswith("initiate"):
                            test.assertEqual(
                                self.headers["x-workflow-subject-token"],
                                caller("alice")[7:],
                            )
                            test.grants[key] = "grant-" + key
                            status, response = (
                                201,
                                {"delegation_session_id": test.grants[key]},
                            )
                        elif path.path.endswith("revoke"):
                            status = 204
                        elif path.path.endswith("recover"):
                            response = {"delegation_session_id": test.grants[key]}
                elif path.path.endswith("available.blueprints.resolved.get"):
                    test.assertEqual(authorization, OBSERVER)
                    response = template()
                elif path.path.endswith("blueprint.save"):
                    test.assertEqual(authorization, OBSERVER)
                    status, response = 201, {"blueprint_id": uuid4().hex}
                elif path.path.endswith("user.session.create"):
                    test.assertEqual(authorization, caller("alice"))
                    response = uuid4().hex
                    test.sessions[response] = {"status": "QUEUED", "handle": None}
                elif path.path.endswith("user.session.submit"):
                    test.assertEqual(authorization, caller("alice"))
                    if test.submit_rejection:
                        self.send_response(test.submit_rejection)
                        if test.truncate_rejection_body:
                            self.send_header("Transfer-Encoding", "chunked")
                            self.end_headers()
                            self.wfile.write(b"20\r\npartial")
                            self.close_connection = True
                            return
                        self.send_header("Content-Type", "text/html")
                        self.send_header("Content-Length", "13")
                        self.end_headers()
                        self.wfile.write(b"invalid input")
                        return
                    session = test.sessions[body["sessionId"]]
                    session.update(status="RUNNING", handle=uuid4().hex)
                    status, response = (
                        202,
                        {
                            "sessionId": body["sessionId"],
                            "workflowId": session["handle"],
                        },
                    )
                    if test.truncate_submit_response:
                        self.send_response(status)
                        self.send_header("Transfer-Encoding", "chunked")
                        self.end_headers()
                        self.wfile.write(b'20\r\n{"sessionId":')
                        self.close_connection = True
                        return
                elif path.path.endswith("session.state.get"):
                    session = test.sessions[query["sessionId"][0]]
                    response = {
                        "turn_observability": {"turn_id": session["handle"]},
                        "output": "retained result",
                    }
                elif path.path.endswith("session.status.get"):
                    response = test.sessions[query["sessionId"][0]]["status"]
                elif path.path.endswith("session.cancel"):
                    response = {"sessionId": body["sessionId"], "status": "CANCELLED"}
                elif path.path.startswith(("/agent-a/", "/agent-b/")):
                    test.assertEqual(authorization, WORKER)
                    if test.agent_rejection:
                        self.send_response(test.agent_rejection)
                        self.send_header("Content-Type", "text/plain")
                        self.end_headers()
                        self.wfile.write(b"upstream-error-containing-secret")
                        return
                    if "text/event-stream" in self.headers.get("Accept", ""):
                        self.send_response(200)
                        self.send_header(
                            "Content-Type", "text/event-stream; charset=utf-8"
                        )
                        if test.truncate_stream_response or test.drip_stream_framing:
                            self.send_header("Transfer-Encoding", "chunked")
                        self.end_headers()
                        try:
                            if test.drip_stream_framing:
                                for _ in range(200):
                                    self.wfile.write(b"0")
                                    self.wfile.flush()
                                    time.sleep(0.01)
                                self.wfile.write(b"\r\n\r\n")
                                return
                            event = b'id: event-1\ndata: {"step":1}\n\n'
                            if test.truncate_stream_response:
                                self.wfile.write(
                                    f"{len(event):x}\r\n".encode()
                                    + event
                                    + b"\r\n40\r\npartial-event"
                                )
                                self.wfile.flush()
                                return
                            self.wfile.write(event)
                            self.wfile.flush()
                            if test.continuous_stream:
                                while not test.stream_release.wait(0.01):
                                    self.wfile.write(b": heartbeat\n\n")
                                    self.wfile.flush()
                            else:
                                test.stream_release.wait(5)
                                self.wfile.write(b'id: event-2\ndata: {"step":2}\n\n')
                                self.wfile.flush()
                        except (BrokenPipeError, ConnectionResetError):
                            test.stream_aborted.set()
                        finally:
                            test.stream_finished.set()
                            self.close_connection = True
                        return
                    response = {
                        "path": self.path,
                        "headers": dict(self.headers),
                        "body": body,
                    }
                else:
                    status = 404
                encoded = json.dumps(response).encode() if response is not None else b""
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            do_GET = handle_request
            do_POST = handle_request

        backend_port = self.start_server(ThreadingHTTPServer(("127.0.0.1", 0), Backend))
        self.addCleanup(self.stream_release.set)
        self.transport = HttpTransport(
            {
                "mas": f"http://127.0.0.1:{backend_port}",
                "praxis": f"http://127.0.0.1:{backend_port}",
            }
        )
        self.adapter = MasDelegationAdapter(
            self.transport,
            lambda: API,
            lambda: OBSERVER,
            "http://127.0.0.1:8090",
            agent_cards=pinned_agent_cards(),
        )
        self.api_port = self.start_server(
            Server(
                ("127.0.0.1", 0),
                Application(
                    "api",
                    self.transport,
                    lambda: WORKER,
                    self.adapter,
                    "source-blueprint",
                ),
            )
        )
        relay_transport = HttpTransport(
            {"adapter": f"http://127.0.0.1:{self.api_port}"}
        )
        self.relay_port = self.start_server(
            Server(
                ("127.0.0.1", 0), Application("worker", relay_transport, lambda: WORKER)
            )
        )

    def request(self, method, path, body=None, headers=None, port=None):
        connection = HTTPConnection("127.0.0.1", port or self.api_port, timeout=5)
        try:
            connection.request(
                method, path, None if body is None else json.dumps(body), headers or {}
            )
            response = connection.getresponse()
            raw = response.read()
            return response.status, json.loads(raw) if raw else None
        finally:
            connection.close()

    def start_run(self):
        status, run = self.request(
            "POST", PUBLIC_ROOT, {}, {"Authorization": caller("alice")}
        )
        self.assertEqual(status, 201, run)
        status, run = self.request(
            "POST",
            PUBLIC_ROOT + "/" + run["execution_id"] + "/submit",
            {"inputs": {"user_prompt": "call both Agents"}},
            {"Authorization": caller("alice")},
        )
        self.assertEqual(status, 202, run)
        return run

    def test_wire_lifecycle_owner_checks_relay_and_retained_results(self):
        run = self.start_run()
        path = "/runs/" + run["execution_id"] + "/agent-a/a2a/v1"
        status, _ = self.request(
            "POST", path, {"method": "SendMessage"}, {"Authorization": caller("alice")}
        )
        self.assertEqual(status, 403)
        malicious = {
            "Authorization": caller("alice"),
            "x-workflow-id": "forged",
            "x-workflow-delegation-session": "forged",
            "X-Delegation-Subject-Token": "must-not-forward",
            "X-Spiffe-Jwt-Svid": "untrusted",
            "A2A-Version": "1.0",
        }
        status, forwarded = self.request(
            "POST", path, {"method": "SendMessage"}, malicious, port=self.relay_port
        )
        self.assertEqual(status, 200, forwarded)
        downstream = {key.lower(): value for key, value in forwarded["headers"].items()}
        self.assertEqual(downstream["x-workflow-id"], run["execution_id"])
        self.assertEqual(
            downstream["x-workflow-delegation-session"], run["delegation_session_id"]
        )
        self.assertNotIn("x-delegation-subject-token", downstream)
        self.assertNotIn("x-spiffe-jwt-svid", downstream)
        self.assertEqual(forwarded["path"], "/agent-a/a2a/v1")
        status, _ = self.request(
            "GET",
            PUBLIC_ROOT + "/" + run["execution_id"],
            headers={"Authorization": caller("bob")},
        )
        self.assertEqual(status, 404)
        self.sessions[run["mas_session_id"]]["status"] = "COMPLETED"
        final = self.adapter.observe(run["execution_id"])
        self.assertEqual(final.phase, "REVOKED")
        self.assertEqual(self.request("POST", path, {}, port=self.relay_port)[0], 409)
        status, result = self.request(
            "GET",
            PUBLIC_ROOT + "/" + run["execution_id"] + "/state",
            headers={"Authorization": caller("alice")},
        )
        self.assertEqual((status, result["output"]), (200, "retained result"))

    def test_caller_validation_precedes_reservation_and_errors_are_redacted(self):
        status, body = self.request(
            "POST", PUBLIC_ROOT, {}, {"Authorization": "Bearer untrusted-token"}
        )
        self.assertEqual(status, 401)
        self.assertNotIn("reflected-secret", json.dumps(body))
        self.assertEqual(self.adapter.pending_runs(), ())
        self.assertFalse(self.grants)

    def test_lost_chunked_submit_response_reconciles_without_resubmitting(self):
        self.truncate_submit_response = True
        run = self.start_run()
        self.assertEqual(run["phase"], "UNKNOWN")
        self.assertFalse(run["mas_workflow_id"])
        self.sessions[run["mas_session_id"]]["status"] = "COMPLETED"
        final = self.adapter.observe(run["execution_id"])
        self.assertEqual((final.phase, final.outcome), ("REVOKED", "COMPLETED"))
        self.assertEqual(
            sum(path.endswith("user.session.submit") for _, path, _, _ in self.calls),
            1,
        )
        self.assertEqual(
            sum(path.endswith("/revoke") for _, path, _, _ in self.calls), 1
        )

    def test_non_json_schema_rejection_revokes_without_a_workflow(self):
        self.submit_rejection = 422
        run = self.start_run()
        self.assertEqual((run["phase"], run["outcome"]), ("REVOKED", "NOT_SUBMITTED"))
        self.assertFalse(run["mas_workflow_id"])
        self.assertEqual(self.adapter.pending_runs(), ())
        self.assertEqual(
            sum(path.endswith("/revoke") for _, path, _, _ in self.calls), 1
        )

    def test_truncated_rejection_bodies_preserve_definitive_status_and_cleanup(self):
        self.truncate_rejection_body = True
        for status in (401, 403, 422):
            with self.subTest(status=status):
                self.submit_rejection = status
                run = self.start_run()
                self.assertEqual(
                    (run["phase"], run["outcome"]), ("REVOKED", "NOT_SUBMITTED")
                )
                self.assertIsNone(self.sessions[run["mas_session_id"]]["handle"])
                self.assertEqual(
                    self.request(
                        "POST",
                        PUBLIC_ROOT + "/" + run["execution_id"] + "/submit",
                        {"inputs": {}},
                        {"Authorization": caller("alice")},
                    )[0],
                    409,
                )
        self.assertEqual(
            sum(path.endswith("user.session.submit") for _, path, _, _ in self.calls), 3
        )
        self.assertEqual(
            sum(path.endswith("/revoke") for _, path, _, _ in self.calls), 3
        )
        self.assertEqual(self.adapter.pending_runs(), ())

    def test_distinct_bridge_token_is_denied_without_initiating_a_grant(self):
        _, run = self.request(
            "POST", PUBLIC_ROOT, {}, {"Authorization": caller("alice")}
        )
        status, result = self.request(
            "POST",
            PUBLIC_ROOT + "/" + run["execution_id"] + "/submit",
            {"inputs": {}},
            {
                "Authorization": caller("alice"),
                "X-Delegation-Subject-Token": "other-subject",
            },
        )
        self.assertEqual(
            (status, result["error"]), (403, "verified_bridge_handoff_required")
        )
        self.assertFalse(self.grants)

    def test_concurrent_runs_keep_separate_wire_bindings(self):
        with ThreadPoolExecutor(max_workers=2) as executor:
            runs = list(executor.map(lambda _: self.start_run(), range(2)))
        self.assertNotEqual(
            runs[0]["delegation_session_id"], runs[1]["delegation_session_id"]
        )
        for run in (runs[1], runs[0]):
            status, forwarded = self.request(
                "POST",
                "/runs/" + run["execution_id"] + "/agent-b/a2a/v1",
                {},
                port=self.relay_port,
            )
            self.assertEqual(status, 200)
            headers = {
                key.lower(): value for key, value in forwarded["headers"].items()
            }
            self.assertEqual(
                headers["x-workflow-delegation-session"], run["delegation_session_id"]
            )
            self.assertEqual(headers["x-workflow-id"], run["execution_id"])

    def test_invalid_worker_paths_fail_closed(self):
        run = self.start_run()
        for suffix in ("/../agent-b", "/%2e%2e/agent-b", "//a2a/v1"):
            self.assertEqual(
                self.request(
                    "POST",
                    "/runs/" + run["execution_id"] + "/agent-a" + suffix,
                    {},
                    port=self.relay_port,
                )[0],
                404,
            )

    def open_stream(self, path, headers=None, port=None):
        connection = HTTPConnection("127.0.0.1", port or self.relay_port, timeout=3)
        connection.request(
            "GET", path, headers={"Accept": "text/event-stream", **(headers or {})}
        )
        self.addCleanup(connection.close)
        response = connection.getresponse()
        self.addCleanup(response.close)
        return connection, response

    def test_stream_first_event_reconnect_and_revocation_validate_each_request(self):
        run = self.start_run()
        path = "/runs/" + run["execution_id"] + "/agent-a/a2a/v1?taskId=task-one"
        malicious = {
            "Authorization": caller("bob"),
            "x-workflow-id": "forged",
            "x-workflow-delegation-session": "forged",
            "X-Delegation-Subject-Token": "must-not-forward",
            "X-Spiffe-Jwt-Svid": "untrusted",
            "A2A-Version": "1.0",
        }
        with patch.object(
            self.adapter, "egress_context", wraps=self.adapter.egress_context
        ) as lookup:
            _, response = self.open_stream(path, malicious)
            self.assertEqual(response.status, 200)
            self.assertEqual(
                response.getheader("Content-Type"), "text/event-stream; charset=utf-8"
            )
            self.assertIsNone(response.getheader("Content-Length"))
            self.assertEqual(response.fp.readline(), b"id: event-1\n")
            self.assertEqual(response.fp.readline(), b'data: {"step":1}\n')
            self.assertEqual(response.fp.readline(), b"\n")
            self.assertFalse(
                self.stream_finished.is_set(),
                "first event waited for stream completion",
            )
            self.stream_release.set()
            self.assertEqual(response.read(), b'id: event-2\ndata: {"step":2}\n\n')
            _, reconnected = self.open_stream(
                path, {**malicious, "Last-Event-ID": "event-1"}
            )
            self.assertEqual(reconnected.status, 200)
            reconnected.read()
            self.assertEqual(lookup.call_count, 2)
            streams = [call for call in self.calls if call[1].startswith("/agent-a/")]
            self.assertEqual(len(streams), 2)
            for _, target, headers, _ in streams:
                headers = {key.lower(): value for key, value in headers.items()}
                self.assertEqual(target, "/agent-a/a2a/v1?taskId=task-one")
                self.assertEqual(headers["authorization"], WORKER)
                self.assertEqual(headers["x-workflow-id"], run["execution_id"])
                self.assertEqual(
                    headers["x-workflow-delegation-session"],
                    run["delegation_session_id"],
                )
                self.assertNotIn("x-delegation-subject-token", headers)
                self.assertNotIn("x-spiffe-jwt-svid", headers)
            self.assertEqual(streams[-1][2]["Last-Event-Id"], "event-1")
            _, denied = self.open_stream(
                path, {"Authorization": caller("bob")}, port=self.api_port
            )
            self.assertEqual(denied.status, 403)
            self.assertEqual(
                lookup.call_count, 2, "lookup happened before Worker authentication"
            )
            self.sessions[run["mas_session_id"]]["status"] = "COMPLETED"
            self.adapter.observe(run["execution_id"])
            _, revoked = self.open_stream(path, {"Last-Event-ID": "event-2"})
            self.assertEqual(revoked.status, 409)
            self.assertEqual(lookup.call_count, 3)
            self.assertEqual(
                len([call for call in self.calls if call[1].startswith("/agent-a/")]), 2
            )

    def test_get_poll_preserves_context_and_rechecks_revoked_run(self):
        run = self.start_run()
        path = "/runs/" + run["execution_id"] + "/agent-b/tasks/task-one"
        status, payload = self.request(
            "GET", path, headers={"Authorization": caller("bob")}, port=self.relay_port
        )
        self.assertEqual(status, 200)
        headers = {key.lower(): value for key, value in payload["headers"].items()}
        self.assertEqual(headers["authorization"], WORKER)
        self.assertEqual(headers["x-workflow-id"], run["execution_id"])
        self.assertEqual(
            headers["x-workflow-delegation-session"], run["delegation_session_id"]
        )
        self.assertEqual(payload["path"], "/agent-b/tasks/task-one")
        self.sessions[run["mas_session_id"]]["status"] = "COMPLETED"
        self.adapter.observe(run["execution_id"])
        self.assertEqual(self.request("GET", path, port=self.relay_port)[0], 409)

    def test_client_abort_closes_both_upstream_streams(self):
        self.continuous_stream = True
        run = self.start_run()
        path = "/runs/" + run["execution_id"] + "/agent-a/a2a/v1"
        connection, response = self.open_stream(path)
        self.assertEqual(response.status, 200)
        self.assertEqual(response.fp.readline(), b"id: event-1\n")
        response.close()
        connection.close()
        self.assertTrue(
            self.stream_aborted.wait(3), "Agent stream survived downstream abort"
        )

    def test_stream_capacity_is_released_and_body_limit_closes_response(self):
        transport = HttpTransport(
            self.transport.services, max_streams=1, max_stream_bytes=40
        )
        headers = {"Authorization": WORKER, "Accept": "text/event-stream"}
        _, stream, _ = transport.raw(
            "praxis", "GET", "/agent-a/a2a/v1", headers, stream=True
        )
        try:
            with self.assertRaisesRegex(TransportError, "upstream_stream_capacity"):
                transport.raw("praxis", "GET", "/agent-a/a2a/v1", headers, stream=True)
            self.assertEqual(
                len([call for call in self.calls if call[1].startswith("/agent-a/")]), 1
            )
        finally:
            stream.close()
        self.stream_release.set()
        _, replacement, _ = transport.raw(
            "praxis", "GET", "/agent-a/a2a/v1", headers, stream=True
        )
        try:
            with self.assertRaisesRegex(TransportError, "upstream_response_too_large"):
                b"".join(replacement)
        finally:
            replacement.close()
        self.assertTrue(replacement.closed)
        self.assertTrue(transport._stream_slots.acquire(blocking=False))
        transport._stream_slots.release()

    def test_stream_deadline_releases_upstream_response_and_capacity(self):
        transport = HttpTransport(self.transport.services, max_stream_seconds=0.02)
        _, stream, _ = transport.raw(
            "praxis",
            "GET",
            "/agent-a/a2a/v1",
            {"Authorization": WORKER, "Accept": "text/event-stream"},
            stream=True,
        )
        release = threading.Timer(0.05, self.stream_release.set)
        release.start()
        self.addCleanup(release.join)
        with self.assertRaisesRegex(TransportError, "upstream_stream_deadline"):
            list(stream)
        self.assertTrue(stream.closed)

    def test_absolute_deadline_interrupts_dripped_chunk_framing(self):
        self.drip_stream_framing = True
        transport = HttpTransport(
            self.transport.services, timeout=0.5, max_streams=1, max_stream_seconds=0.1
        )
        _, stream, _ = transport.raw(
            "praxis",
            "GET",
            "/agent-a/a2a/v1",
            {"Authorization": WORKER, "Accept": "text/event-stream"},
            stream=True,
        )
        watchdog = stream.response._read_watchdog._watchdog
        started = time.monotonic()
        with self.assertRaisesRegex(TransportError, "upstream_stream_deadline"):
            list(stream)
        self.assertLess(time.monotonic() - started, 0.8)
        self.assertTrue(stream.closed)
        self.assertFalse(watchdog.is_alive())
        self.assertTrue(self.stream_aborted.wait(1))
        self.assertTrue(transport._stream_slots.acquire(blocking=False))
        transport._stream_slots.release()

    def test_watchdogs_stop_and_capacity_returns_on_eof_error_and_explicit_close(self):
        self.stream_release.set()
        transport = HttpTransport(self.transport.services, max_streams=1)
        for completion in ("eof", "framing_error", "close"):
            with self.subTest(completion=completion):
                self.truncate_stream_response = completion == "framing_error"
                _, stream, _ = transport.raw(
                    "praxis",
                    "GET",
                    "/agent-a/a2a/v1",
                    {"Authorization": WORKER, "Accept": "text/event-stream"},
                    stream=True,
                )
                watchdog = stream.response._read_watchdog._watchdog
                if completion == "close":
                    stream.close()
                elif completion == "framing_error":
                    with self.assertRaisesRegex(TransportError, "upstream_unavailable"):
                        list(stream)
                else:
                    self.assertIn(b"event-2", b"".join(stream))
                self.assertTrue(stream.closed)
                self.assertFalse(watchdog.is_alive())
                self.assertTrue(transport._stream_slots.acquire(blocking=False))
                transport._stream_slots.release()

    def test_inbound_read_deadline_does_not_limit_sse_duration(self):
        run = self.start_run()
        port = self.start_server(
            Server(
                ("127.0.0.1", 0),
                Application("api", self.transport, lambda: WORKER, self.adapter),
                request_read_timeout=0.05,
            )
        )
        connection = HTTPConnection("127.0.0.1", port, timeout=2)
        release = threading.Timer(0.2, self.stream_release.set)
        try:
            connection.request(
                "GET",
                "/runs/" + run["execution_id"] + "/agent-a/a2a/v1",
                headers={"Authorization": WORKER, "Accept": "text/event-stream"},
            )
            response = connection.getresponse()
            self.assertEqual(response.status, 200)
            release.start()
            data = response.read()
            self.assertIn(b"event-1", data)
            self.assertIn(b"event-2", data)
        finally:
            self.stream_release.set()
            release.cancel()
            if release.ident is not None:
                release.join()
            connection.close()

    def test_stream_idle_timeout_closes_upstream_without_reflected_errors(self):
        transport = HttpTransport(self.transport.services, timeout=0.05)
        _, stream, _ = transport.raw(
            "praxis",
            "GET",
            "/agent-a/a2a/v1",
            {"Authorization": WORKER, "Accept": "text/event-stream"},
            stream=True,
        )
        with self.assertRaisesRegex(TransportError, "upstream_unavailable"):
            list(stream)
        self.assertTrue(stream.closed)

    def test_streaming_request_does_not_reflect_upstream_rejection_body(self):
        run = self.start_run()
        self.agent_rejection = 403
        _, response = self.open_stream(
            "/runs/" + run["execution_id"] + "/agent-a/a2a/v1"
        )
        self.assertEqual(response.status, 403)
        self.assertEqual(
            json.loads(response.read()), {"error": "upstream_request_failed"}
        )

    def test_truncated_stream_ends_without_appending_a_second_http_response(self):
        self.truncate_stream_response = True
        run = self.start_run()
        _, response = self.open_stream(
            "/runs/" + run["execution_id"] + "/agent-a/a2a/v1"
        )
        self.assertEqual(response.status, 200)
        data = response.read()
        self.assertTrue(data.startswith(b'id: event-1\ndata: {"step":1}\n\n'))
        self.assertNotIn(b"HTTP/", data)
        self.assertNotIn(b"upstream_unavailable", data)
        self.assertEqual(
            self.adapter.get(run["execution_id"], run["owner_id"]).phase, "RUNNING"
        )

    def test_duplicate_credentials_and_framing_are_rejected(self):
        connection = HTTPConnection("127.0.0.1", self.api_port, timeout=5)
        try:
            connection.putrequest("POST", PUBLIC_ROOT)
            connection.putheader("Authorization", caller("alice"))
            connection.putheader("Authorization", caller("bob"))
            connection.putheader("Content-Length", "0")
            connection.endheaders()
            response = connection.getresponse()
            self.assertEqual(response.status, 400)
            response.read()
        finally:
            connection.close()

    def test_credential_file_rotation_is_read_on_each_request(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "worker-key"
            path.write_text("mas_first")
            read = bearer_file(path)
            self.assertEqual(read(), "Bearer mas_first")
            path.write_text("mas_rotated")
            self.assertEqual(read(), "Bearer mas_rotated")

    def test_bearer_validation_matches_core_token_limits(self):
        from mas_delegation.server import BoundaryError

        self.assertEqual(bearer("Bearer " + "a" * 16384), "Bearer " + "a" * 16384)
        for value in ("Bearer key:unsupported", "Bearer " + "a" * 16385):
            with self.subTest(value=value[:30]):
                with self.assertRaises(BoundaryError) as error:
                    bearer(value)
                self.assertEqual(error.exception.code, "invalid_bearer")


class RequestAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.watchdogs = []

        def record(*args, **kwargs):
            watchdog = SocketDeadline(*args, **kwargs)
            self.watchdogs.append((watchdog, watchdog._watchdog))
            return watchdog

        patcher = patch("mas_delegation.server.SocketDeadline", side_effect=record)
        patcher.start()
        self.addCleanup(patcher.stop)

    def tearDown(self):
        for _, timer in self.watchdogs:
            self.assertFalse(timer.is_alive(), "request watchdog outlived its handler")

    def server(
        self,
        max_handlers=8,
        application=None,
        request_read_timeout=30,
        idle_timeout=0.25,
    ):
        class ShortTimeoutHandler(Handler):
            timeout = idle_timeout

        class CountedServer(Server):
            def __init__(self):
                self.condition = threading.Condition()
                self.started = self.finished = 0
                super().__init__(
                    ("127.0.0.1", 0),
                    application,
                    max_handlers=max_handlers,
                    request_read_timeout=request_read_timeout,
                )
                self.RequestHandlerClass = ShortTimeoutHandler

            def process_request_thread(self, request, address):
                with self.condition:
                    self.started += 1
                    self.condition.notify_all()
                try:
                    super().process_request_thread(request, address)
                finally:
                    with self.condition:
                        self.finished += 1
                        self.condition.notify_all()

        server = CountedServer()
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()

        def close():
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

        self.addCleanup(close)
        return server

    def wait_count(self, server, field, value):
        with server.condition:
            self.assertTrue(
                server.condition.wait_for(lambda: getattr(server, field) >= value, 2)
            )

    def response(self, server, status):
        connection = HTTPConnection(*server.server_address, timeout=2)
        try:
            connection.request("GET", "/healthz")
            response = connection.getresponse()
            self.assertEqual(response.status, status)
            return json.loads(response.read())
        finally:
            connection.close()

    def test_default_and_configured_caps_apply_before_header_threads(self):
        for cap in (8, 2):
            with self.subTest(cap=cap):
                server = self.server(max_handlers=cap)
                peers = []
                try:
                    for _ in range(cap):
                        peer = socket.create_connection(
                            server.server_address, timeout=2
                        )
                        peers.append(peer)
                        peer.sendall(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n")
                    self.wait_count(server, "started", cap)
                    self.assertEqual(
                        self.response(server, 503),
                        {"error": "request_capacity_reached"},
                    )
                    self.assertEqual(server.started, cap)
                finally:
                    for peer in peers:
                        peer.close()
                self.wait_count(server, "finished", cap)
                self.assertEqual(self.response(server, 200), {"status": "ok"})

    def test_header_and_body_timeouts_release_admission_slots(self):
        for partial in (
            b"POST /_praxis/mas/runs HTTP/1.1\r\nHost: localhost\r\n",
            b"POST /_praxis/mas/runs HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\n12",
        ):
            with self.subTest(partial=partial):
                server = self.server(max_handlers=1)
                with socket.create_connection(server.server_address, timeout=2) as peer:
                    peer.sendall(partial)
                    self.wait_count(server, "started", 1)
                    self.assertEqual(
                        self.response(server, 503),
                        {"error": "request_capacity_reached"},
                    )
                    self.wait_count(server, "finished", 1)
                    wire = peer.recv(4096)
                    if b"Content-Length" in partial:
                        self.assertIn(b"503 Service Unavailable", wire)
                    else:
                        self.assertEqual(wire, b"")
                self.assertEqual(self.response(server, 200), {"status": "ok"})

    def test_absolute_request_deadline_interrupts_dripped_line_headers_and_body(self):
        for prefix in (
            b"G",
            b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nX-Slow: ",
            b"POST /_praxis/mas/runs HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1000\r\n\r\n",
        ):
            with self.subTest(prefix=prefix):
                server = self.server(
                    max_handlers=1, request_read_timeout=0.15, idle_timeout=0.6
                )
                stop, sent = threading.Event(), []
                started = time.monotonic()
                with socket.create_connection(server.server_address, timeout=2) as peer:
                    peer.sendall(prefix)

                    def drip():
                        while not stop.wait(0.01):
                            try:
                                peer.sendall(b"x")
                                sent.append(True)
                            except OSError:
                                return

                    thread = threading.Thread(target=drip, daemon=True)
                    thread.start()
                    try:
                        self.wait_count(server, "started", 1)
                        self.assertEqual(
                            self.response(server, 503),
                            {"error": "request_capacity_reached"},
                        )
                        try:
                            self.assertEqual(peer.recv(4096), b"")
                        except ConnectionResetError:
                            pass
                        self.wait_count(server, "finished", 1)
                        self.assertLess(time.monotonic() - started, 1)
                        self.assertGreaterEqual(len(sent), 3)
                    finally:
                        stop.set()
                        thread.join(timeout=1)
                self.assertTrue(self.watchdogs[-1][0].deadline_expired)
                self.assertEqual(self.response(server, 200), {"status": "ok"})

    def test_malformed_unsupported_and_short_requests_release_watchdogs_and_slots(self):
        for request, status in (
            (b"GET /healthz HTTP/BAD\r\n\r\n", b"400"),
            (b"PATCH /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n", b"501"),
            (
                b"POST /_praxis/mas/runs HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\n12",
                b"400",
            ),
        ):
            with self.subTest(request=request):
                server = self.server(max_handlers=1)
                with socket.create_connection(server.server_address, timeout=2) as peer:
                    peer.sendall(request)
                    peer.shutdown(socket.SHUT_WR)
                    wire = b""
                    while data := peer.recv(4096):
                        wire += data
                    self.assertIn(status, wire)
                self.wait_count(server, "finished", 1)
                self.assertEqual(self.response(server, 200), {"status": "ok"})

    def test_request_watchdog_stops_before_slow_upstream_work(self):
        class Application:
            def public(self, *args):
                time.sleep(0.15)
                return 200, {"status": "upstream_finished"}

        server = self.server(
            max_handlers=1, application=Application(), request_read_timeout=0.05
        )
        connection = HTTPConnection(*server.server_address, timeout=2)
        try:
            connection.request("GET", PUBLIC_ROOT)
            response = connection.getresponse()
            self.assertEqual(response.status, 200)
            self.assertEqual(
                json.loads(response.read()), {"status": "upstream_finished"}
            )
        finally:
            connection.close()
        self.wait_count(server, "finished", 1)
        self.assertFalse(self.watchdogs[0][0].deadline_expired)

    def test_blocked_public_auth_and_exception_release_admission(self):
        entered, release = threading.Event(), threading.Event()

        class Application:
            def public(self, *args):
                entered.set()
                release.wait(2)
                raise RuntimeError("credential-must-not-leak")

        server = self.server(max_handlers=1, application=Application())
        connection = HTTPConnection(*server.server_address, timeout=2)
        try:
            connection.request("GET", PUBLIC_ROOT)
            self.assertTrue(entered.wait(1))
            self.assertEqual(
                self.response(server, 503), {"error": "request_capacity_reached"}
            )
            self.assertEqual(server.started, 1)
            release.set()
            response = connection.getresponse()
            self.assertEqual(response.status, 500)
            self.assertEqual(json.loads(response.read()), {"error": "adapter_failure"})
            self.wait_count(server, "finished", 1)
            self.assertEqual(self.response(server, 200), {"status": "ok"})
        finally:
            release.set()
            connection.close()

    def test_thread_creation_failure_releases_admission(self):
        server = Server(("127.0.0.1", 0), None, max_handlers=1)
        self.addCleanup(server.server_close)
        first, second = socket.socketpair()
        self.addCleanup(first.close)
        self.addCleanup(second.close)
        with patch("threading.Thread.start", side_effect=RuntimeError("cannot_start")):
            with self.assertRaisesRegex(RuntimeError, "cannot_start"):
                server.process_request(first, ("127.0.0.1", 0))
        self.assertTrue(server._handler_slots.acquire(blocking=False))
        server._handler_slots.release()


class HeaderTimeoutTests(unittest.TestCase):
    def test_incomplete_headers_are_closed_before_entering_application(self):
        class ShortTimeoutHandler(Handler):
            timeout = 0.05

        server = ThreadingHTTPServer(("127.0.0.1", 0), ShortTimeoutHandler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with socket.create_connection(server.server_address, timeout=2) as peer:
                peer.sendall(b"POST /_praxis/mas/runs HTTP/1.1\r\nHost: localhost\r\n")
                self.assertEqual(peer.recv(1), b"")
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)


class ObservationSchedulingTests(unittest.TestCase):
    def test_slow_run_does_not_block_an_independent_terminal_observation(self):
        stop, release, fast_done = (
            threading.Event(),
            threading.Event(),
            threading.Event(),
        )

        class Adapter:
            def pending_runs(self):
                return ("slow", "fast")

            def observe(self, run_id):
                if run_id == "slow":
                    release.wait(3)
                else:
                    fast_done.set()

        monitor = threading.Thread(
            target=observe_pending, args=(Adapter(), stop, 0.01), daemon=True
        )
        monitor.start()
        try:
            self.assertTrue(
                fast_done.wait(1), "slow observation blocked the independent run"
            )
        finally:
            stop.set()
            release.set()
            monitor.join(timeout=2)
        self.assertFalse(monitor.is_alive())


if __name__ == "__main__":
    unittest.main()
