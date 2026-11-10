"""Check one-shot MAS integration against its public JSON/HTTP contracts."""

from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from dataclasses import asdict
import json
from pathlib import Path
import sys
import threading
import unittest
from urllib.parse import parse_qs, urlsplit
from uuid import uuid4

sys.path.insert(
    0, str(Path(__file__).resolve().parents[1] / "charts/workflow-delegation/files")
)

from mas_delegation import (
    AdapterError,
    HttpResponse,
    MasDelegationAdapter,
    TransportError,
)
from mas_delegation.core import valid_bearer


CALLER = "Bearer original-caller-credential"
OBSERVER = "Bearer separate-mas-observer"
API = "Bearer mas_api_service_key"
TOKEN_A = "initial-rhbk-authorization"


def template():
    nodes = []
    plan = []
    for suffix in ("a", "b"):
        rid = "inventory-agent-" + suffix
        nodes.append(
            {
                "rid": rid,
                "type": "a2a_agent_node",
                "name": rid,
                "config": {
                    "type": "a2a_agent_node",
                    "base_url": f"http://agent-{suffix}/",
                    "bearer_token": "static-inventory-secret-must-not-be-copied",
                    "retriever": "$ref:existing-retriever",
                    "agent_card": {
                        "name": "Agent " + suffix,
                        "description": "Fixed integration fixture",
                        "version": "1.0",
                        "capabilities": {"streaming": False},
                        "default_input_modes": ["text/plain"],
                        "default_output_modes": ["text/plain"],
                        "supported_interfaces": [
                            {
                                "url": f"http://agent-{suffix}/a2a/jsonrpc",
                                "protocol_binding": "JSONRPC",
                            },
                            {
                                "url": f"http://agent-{suffix}/a2a/rest",
                                "protocol_binding": "HTTP+JSON",
                            },
                        ],
                    },
                },
            }
        )
        plan.append({"uid": "agent_" + suffix, "node": "$ref:" + rid})
    return {
        "spec_dict": {
            "name": "Fixed AB",
            "nodes": nodes,
            "plan": plan,
            "tools": [{"rid": "$ref:unchanged-mcp-inventory"}],
        },
        "identity": {"id": "original-template-owner"},
        "blueprint_id": "source-blueprint",
    }


class FixtureTransport:
    """Use exact upstream shapes; fixture storage models server boundaries."""

    def __init__(self):
        self.calls = []
        self.grants = {}
        self.sessions = {}
        self.blueprints = {}
        self.original = template()
        self.fail_initiate_once = False
        self.initiate_status = None
        self.fail_recover = False
        self.fail_save = False
        self.fail_submit_once = False
        self.submit_status = None
        self.fail_observation = False
        self.fail_revoke_once = False
        self.submit_entered = None
        self.submit_release = None
        self.lock = threading.RLock()

    def request(self, service, method, path, headers, body=None):
        with self.lock:
            self.calls.append(
                (service, method, path, deepcopy(headers), deepcopy(body))
            )
        endpoint = urlsplit(path).path
        query = parse_qs(urlsplit(path).query)
        if service == "praxis":
            if headers["Authorization"] != API:
                return HttpResponse(403)
            key = headers["x-workflow-id"]
            operation = endpoint.rsplit("/", 1)[1]
            if operation == "initiate":
                assert headers["x-workflow-subject-token"] == TOKEN_A
                assert headers["x-workflow-targets"] == "agent-a,agent-b"
                assert headers["x-workflow-scope"] == "agent.invoke"
                assert body is None
                if self.initiate_status in {400, 401, 403, 404, 405}:
                    return HttpResponse(self.initiate_status, {"error": TOKEN_A})
                self.grants[key] = "delegation-" + key
                if self.initiate_status == 503:
                    return HttpResponse(503, {"error": TOKEN_A})
                if self.fail_initiate_once:
                    self.fail_initiate_once = False
                    raise TransportError(
                        "a response containing secret material was lost"
                    )
                return HttpResponse(201, {"delegation_session_id": self.grants[key]})
            if operation == "recover":
                assert "x-workflow-subject-token" not in headers
                if self.fail_recover or key not in self.grants:
                    return HttpResponse(404)
                return HttpResponse(200, {"delegation_session_id": self.grants[key]})
            if operation == "revoke":
                assert headers["x-workflow-delegation-session"] == self.grants[key]
                if self.fail_revoke_once:
                    self.fail_revoke_once = False
                    raise TransportError("revoke response lost")
                return HttpResponse(204)
            raise AssertionError("Unexpected lifecycle endpoint")
        if endpoint.endswith("available.blueprints.resolved.get"):
            assert headers["Authorization"] == OBSERVER
            assert query == {"blueprintId": ["source-blueprint"]}
            return HttpResponse(200, deepcopy(self.original))
        if endpoint.endswith("blueprint.save"):
            if self.fail_save:
                return HttpResponse(500, {"error": TOKEN_A})
            assert headers["Authorization"] == OBSERVER
            assert body["metadata"] == {}
            blueprint_id = "private-blueprint-" + uuid4().hex
            self.blueprints[blueprint_id] = json.loads(body["blueprintRaw"])
            return HttpResponse(
                201, {"status": "success", "blueprint_id": blueprint_id}
            )
        if endpoint.endswith("user.session.create"):
            assert headers["Authorization"] == CALLER
            assert body["metadata"] == {} and body["hitlEnabled"] is False
            assert body["blueprintId"] in self.blueprints
            session_id = "session-" + uuid4().hex
            self.sessions[session_id] = {"status": "PENDING", "handle": None}
            return HttpResponse(200, session_id)
        if endpoint.endswith("user.session.submit"):
            assert headers["Authorization"] == CALLER
            assert body["scope"] == "public"
            session_id = body["sessionId"]
            session = self.sessions[session_id]
            if self.submit_status in {401, 403, 422}:
                return HttpResponse(self.submit_status, {"error": TOKEN_A})
            session.update(status="RUNNING", handle="workflow-" + session_id)
            if self.submit_status:
                return HttpResponse(self.submit_status, {"error": TOKEN_A})
            if self.submit_entered:
                self.submit_entered.set()
                assert self.submit_release.wait(timeout=5)
            if self.fail_submit_once:
                self.fail_submit_once = False
                raise TransportError("MAS accepted execution but its response was lost")
            return HttpResponse(
                202, {"sessionId": session_id, "workflowId": session["handle"]}
            )
        if endpoint.endswith("session.state.get"):
            assert headers["Authorization"] == OBSERVER
            if self.fail_observation:
                return HttpResponse(500, {"error": TOKEN_A})
            session = self.sessions[query["sessionId"][0]]
            return HttpResponse(
                200, {"turn_observability": {"turn_id": session["handle"]}}
            )
        if endpoint.endswith("session.status.get"):
            assert headers["Authorization"] == OBSERVER
            return HttpResponse(200, self.sessions[query["sessionId"][0]]["status"])
        if endpoint.endswith("session.cancel"):
            assert headers["Authorization"] == OBSERVER
            # Request acknowledgement deliberately leaves persisted state RUNNING.
            return HttpResponse(
                200, {"sessionId": body["sessionId"], "status": "CANCELLED"}
            )
        raise AssertionError(f"Unexpected fixture request: {service} {method} {path}")

    def operation_calls(self, name):
        return [call for call in self.calls if urlsplit(call[2]).path.endswith(name)]


class MasDelegationAdapterTests(unittest.TestCase):
    def setUp(self):
        self.transport = FixtureTransport()
        self.adapter = MasDelegationAdapter(
            self.transport,
            api_authorization=lambda: API,
            observer_authorization=lambda: OBSERVER,
            worker_base_url="http://127.0.0.1:8090",
        )

    def reserve(self, owner="owner-one"):
        return self.adapter.reserve(owner, "source-blueprint")

    def start(self, record=None):
        record = record or self.reserve()
        return self.adapter.start(
            record.execution_id,
            record.owner_id,
            CALLER,
            TOKEN_A,
            {"user_prompt": "Run A and B"},
        )

    def test_start_uses_header_lifecycle_and_preserves_original_mas_caller(self):
        record = self.start()
        self.assertEqual(record.phase, "RUNNING")
        self.assertEqual(record.mas_workflow_id, "workflow-" + record.mas_session_id)
        methods = [call[2] for call in self.transport.calls]
        self.assertLess(
            methods.index("/_praxis/delegations/initiate"),
            methods.index("/api/sessions/user.session.submit"),
        )
        blueprint = self.transport.blueprints[record.mas_blueprint_id]
        for target, node in zip(("agent-a", "agent-b"), blueprint["nodes"]):
            base = f"http://127.0.0.1:8090/runs/{record.execution_id}/{target}/"
            self.assertEqual(node["config"]["base_url"], base)
            self.assertNotIn("bearer_token", node["config"])
            self.assertEqual(node["config"]["retriever"], "$ref:existing-retriever")
            self.assertTrue(
                all(
                    interface["url"].startswith(base)
                    for interface in node["config"]["agent_card"][
                        "supported_interfaces"
                    ]
                )
            )
        self.assertEqual(
            blueprint["tools"], self.transport.original["spec_dict"]["tools"]
        )
        self.assertEqual(self.transport.original, template())
        encoded = json.dumps(asdict(record))
        for secret in (CALLER, OBSERVER, API, TOKEN_A):
            self.assertNotIn(secret, encoded)
        self.assertNotIn("identity", blueprint)

    def test_concurrent_runs_use_distinct_sessions_and_delayed_labels(self):
        records = [self.reserve("owner-" + str(index)) for index in range(6)]
        with ThreadPoolExecutor(max_workers=6) as executor:
            completed = list(executor.map(self.start, records))
        self.assertEqual(len({record.mas_session_id for record in completed}), 6)
        self.assertEqual(len({record.delegation_session_id for record in completed}), 6)
        first = completed[0]
        old_context = self.adapter.egress_context(first.execution_id, "agent-a")
        self.start()
        self.assertEqual(
            self.adapter.egress_context(first.execution_id, "agent-a"), old_context
        )
        self.assertEqual(old_context.headers()["x-workflow-id"], first.execution_id)
        self.assertNotEqual(old_context.execution_id, first.mas_workflow_id)

    def test_egress_can_start_before_submit_response_without_blocking(self):
        self.transport.submit_entered = threading.Event()
        self.transport.submit_release = threading.Event()
        record = self.reserve()
        with ThreadPoolExecutor(max_workers=1) as executor:
            future = executor.submit(self.start, record)
            self.assertTrue(self.transport.submit_entered.wait(timeout=5))
            context = self.adapter.egress_context(record.execution_id, "agent-a")
            self.assertEqual(
                context.delegation_session_id, "delegation-" + record.execution_id
            )
            self.assertIsNone(context.mas_workflow_id)
            self.transport.submit_release.set()
            self.assertEqual(future.result(timeout=5).phase, "RUNNING")

    def test_lost_initiate_response_recovers_without_creating_another_grant(self):
        self.transport.fail_initiate_once = True
        record = self.start()
        self.assertEqual(record.phase, "RUNNING")
        self.assertEqual(len(self.transport.operation_calls("initiate")), 1)
        self.assertEqual(len(self.transport.operation_calls("recover")), 1)

    def test_unresolved_initiate_is_recovered_and_revoked_without_submitting(self):
        self.transport.fail_initiate_once = self.transport.fail_recover = True
        reserved = self.reserve()
        with self.assertRaisesRegex(AdapterError, "initiate_unknown"):
            self.start(reserved)
        self.assertEqual(
            self.adapter.get(reserved.execution_id, reserved.owner_id).phase,
            "INITIATE_UNKNOWN",
        )
        self.assertFalse(self.transport.operation_calls("user.session.submit"))
        self.transport.fail_recover = False
        record = self.adapter.observe(reserved.execution_id)
        self.assertEqual(record.phase, "REVOKED")
        self.assertEqual(record.outcome, "NOT_SUBMITTED")
        self.assertEqual(len(self.transport.operation_calls("initiate")), 1)

    def test_lost_submit_never_resubmits_or_revokes_on_nonterminal_observation(self):
        self.transport.fail_submit_once = True
        record = self.start()
        self.assertEqual(record.phase, "UNKNOWN")
        for _ in range(2):
            observed = self.adapter.observe(record.execution_id)
            self.assertEqual(observed.phase, "UNKNOWN")
            self.assertEqual(
                observed.mas_workflow_id, "workflow-" + record.mas_session_id
            )
        with self.assertRaisesRegex(AdapterError, "run_already_started"):
            self.start(record)
        self.assertEqual(len(self.transport.operation_calls("user.session.submit")), 1)
        self.assertFalse(self.transport.operation_calls("revoke"))
        self.transport.sessions[record.mas_session_id]["status"] = "COMPLETED"
        self.assertEqual(self.adapter.observe(record.execution_id).phase, "REVOKED")

    def test_definitive_submit_rejection_revokes_without_a_staged_execution(self):
        for status in (401, 403, 422):
            with self.subTest(status=status):
                self.transport.submit_status = status
                record = self.start()
                self.assertEqual(record.phase, "REVOKED")
                self.assertEqual(record.outcome, "NOT_SUBMITTED")
                self.assertFalse(record.cleanup_pending)
                self.assertIsNone(record.mas_workflow_id)
                self.assertIsNone(
                    self.transport.sessions[record.mas_session_id]["handle"]
                )
                self.assertNotIn(TOKEN_A, json.dumps(asdict(record)))
                with self.assertRaisesRegex(AdapterError, "egress_denied"):
                    self.adapter.egress_context(record.execution_id, "agent-a")
                with self.assertRaisesRegex(AdapterError, "run_already_started"):
                    self.start(record)
        self.assertEqual(len(self.transport.operation_calls("user.session.submit")), 3)
        self.assertEqual(len(self.transport.operation_calls("revoke")), 3)

    def test_definitive_submit_rejection_retries_cleanup_without_submitting_again(
        self,
    ):
        self.transport.submit_status = 401
        self.transport.fail_revoke_once = True
        record = self.start()
        self.assertEqual(record.phase, "TERMINAL")
        self.assertEqual(record.outcome, "NOT_SUBMITTED")
        self.assertTrue(record.cleanup_pending)
        self.assertIn(record.execution_id, self.adapter.pending_runs())
        final = self.adapter.observe(record.execution_id)
        self.assertEqual(final.phase, "REVOKED")
        self.assertEqual(final.outcome, "NOT_SUBMITTED")
        self.assertEqual(len(self.transport.operation_calls("user.session.submit")), 1)
        self.assertEqual(len(self.transport.operation_calls("revoke")), 2)
        self.assertFalse(self.transport.operation_calls("session.state.get"))

    def test_post_staging_submit_rejections_retain_grant_until_confirmed_terminal(
        self,
    ):
        for status in (409, 500):
            with self.subTest(status=status):
                self.transport.submit_status = status
                record = self.start()
                self.assertEqual(record.phase, "UNKNOWN")
                self.assertIsNone(record.outcome)
                revocations = len(self.transport.operation_calls("revoke"))
                self.assertEqual(
                    self.adapter.observe(record.execution_id).phase, "UNKNOWN"
                )
                self.assertEqual(
                    len(self.transport.operation_calls("revoke")), revocations
                )
                self.transport.sessions[record.mas_session_id]["status"] = "COMPLETED"
                final = self.adapter.observe(record.execution_id)
                self.assertEqual((final.phase, final.outcome), ("REVOKED", "COMPLETED"))
        self.assertEqual(len(self.transport.operation_calls("user.session.submit")), 2)

    def test_completion_failure_and_confirmed_cancellation_revoke_exact_grant(self):
        for status in ("COMPLETED", "FAILED", "CANCELLED"):
            with self.subTest(status=status):
                record = self.start()
                self.transport.sessions[record.mas_session_id]["status"] = status
                observed = self.adapter.observe(record.execution_id)
                self.assertEqual(observed.phase, "REVOKED")
                self.assertEqual(observed.outcome, status)
                self.assertEqual(
                    self.transport.operation_calls("revoke")[-1][3]["x-workflow-id"],
                    record.execution_id,
                )
                with self.assertRaisesRegex(AdapterError, "egress_denied"):
                    self.adapter.egress_context(record.execution_id, "agent-b")

    def test_cancel_acknowledgement_does_not_revoke_running_execution(self):
        record = self.start()
        cancelled = self.adapter.request_cancel(record.execution_id, record.owner_id)
        self.assertTrue(cancelled.cancel_requested)
        self.assertEqual(cancelled.phase, "RUNNING")
        self.adapter.observe(record.execution_id)
        self.assertFalse(self.transport.operation_calls("revoke"))
        self.transport.sessions[record.mas_session_id]["status"] = "CANCELLED"
        self.assertEqual(self.adapter.observe(record.execution_id).outcome, "CANCELLED")

    def test_cleanup_retries_do_not_change_business_outcome_or_repeat_graph_work(self):
        record = self.start()
        self.transport.sessions[record.mas_session_id]["status"] = "FAILED"
        self.transport.fail_revoke_once = True
        first = self.adapter.observe(record.execution_id)
        self.assertEqual(first.phase, "TERMINAL")
        self.assertTrue(first.cleanup_pending)
        self.assertEqual(first.outcome, "FAILED")
        self.assertIn(record.execution_id, self.adapter.pending_runs())
        second = self.adapter.observe(record.execution_id)
        self.assertEqual(second.phase, "REVOKED")
        self.assertFalse(second.cleanup_pending)
        self.assertNotIn(record.execution_id, self.adapter.pending_runs())
        third = self.adapter.observe(record.execution_id)
        self.assertEqual(third.outcome, "FAILED")
        self.assertEqual(len(self.transport.operation_calls("user.session.submit")), 1)
        self.assertEqual(len(self.transport.operation_calls("revoke")), 2)
        self.assertFalse(any(call[1] == "DELETE" for call in self.transport.calls))

    def test_owner_reads_retained_result_after_revoke_with_current_observer(self):
        record = self.start()
        self.transport.sessions[record.mas_session_id]["status"] = "COMPLETED"
        self.adapter.observe(record.execution_id)
        state = self.adapter.read_state(record.execution_id, record.owner_id)
        self.assertEqual(state["turn_observability"]["turn_id"], record.mas_workflow_id)
        state["turn_observability"]["turn_id"] = "caller-mutated-copy"
        self.assertEqual(
            self.adapter.get(record.execution_id, record.owner_id).mas_workflow_id,
            record.mas_workflow_id,
        )
        with self.assertRaisesRegex(AdapterError, "run_not_found"):
            self.adapter.read_state(record.execution_id, "another-owner")
        self.transport.sessions[record.mas_session_id]["handle"] = "different-execution"
        with self.assertRaisesRegex(AdapterError, "execution_binding_mismatch"):
            self.adapter.read_state(record.execution_id, record.owner_id)
        self.assertFalse(any(call[1] == "DELETE" for call in self.transport.calls))

    def test_run_capacity_is_bounded_without_evicting_active_or_revoked_bindings(self):
        adapter = MasDelegationAdapter(
            self.transport,
            lambda: API,
            lambda: OBSERVER,
            "http://127.0.0.1:8090",
            max_runs=1,
        )
        first = adapter.reserve("owner", "source-blueprint")
        with self.assertRaisesRegex(AdapterError, "run_capacity_reached"):
            adapter.reserve("another-owner", "source-blueprint")
        self.assertEqual(adapter.get(first.execution_id, "owner"), first)

    def test_different_workflow_or_failed_observation_retains_grant(self):
        for failure in ("workflow_mismatch", "transport_failure"):
            with self.subTest(failure=failure):
                record = self.start()
                self.transport.sessions[record.mas_session_id]["status"] = "COMPLETED"
                self.transport.sessions[record.mas_session_id]["handle"] = (
                    "different-workflow"
                )
                self.transport.fail_observation = failure == "transport_failure"
                observed = self.adapter.observe(record.execution_id)
                self.assertEqual(observed.phase, "UNKNOWN")
                self.assertTrue(observed.error)
                self.assertEqual(observed.mas_workflow_id, record.mas_workflow_id)
        self.assertFalse(self.transport.operation_calls("revoke"))

    def test_definitive_pre_submit_failure_revokes_and_redacts_upstream_body(self):
        self.transport.fail_save = True
        record = self.reserve()
        with self.assertRaisesRegex(AdapterError, "pre_submit_failed") as captured:
            self.start(record)
        self.assertNotIn(TOKEN_A, str(captured.exception))
        observed = self.adapter.get(record.execution_id, record.owner_id)
        self.assertEqual(observed.phase, "REVOKED")
        self.assertEqual(observed.outcome, "NOT_SUBMITTED")
        self.assertFalse(self.transport.operation_calls("user.session.submit"))

    def test_owner_scope_targets_and_reserved_egress_fail_closed(self):
        record = self.reserve()
        with self.assertRaisesRegex(AdapterError, "run_not_found"):
            self.adapter.get(record.execution_id, "another-owner")
        with self.assertRaisesRegex(AdapterError, "run_not_found"):
            self.adapter.start(
                record.execution_id, "another-owner", CALLER, TOKEN_A, {}
            )
        with self.assertRaisesRegex(AdapterError, "egress_denied"):
            self.adapter.egress_context(record.execution_id, "agent-a")
        started = self.start(record)
        with self.assertRaisesRegex(AdapterError, "egress_denied"):
            self.adapter.egress_context(started.execution_id, "unconfigured-agent")

    def test_bad_inputs_and_unknown_inline_agent_fail_before_graph_submission(self):
        reserved = self.reserve()
        with self.assertRaisesRegex(AdapterError, "invalid_inputs"):
            self.adapter.start(
                reserved.execution_id,
                reserved.owner_id,
                CALLER,
                TOKEN_A,
                {"turn_observability": {"turn_id": "forged"}},
            )
        self.assertFalse(self.transport.calls)
        extra = deepcopy(self.transport.original["spec_dict"]["nodes"][0])
        extra["rid"] = "unexpected-a2a-node"
        self.transport.original["spec_dict"]["nodes"].append(extra)
        with self.assertRaisesRegex(AdapterError, "pre_submit_failed"):
            self.start(reserved)
        self.assertFalse(self.transport.operation_calls("user.session.submit"))

    def test_agent_uids_cannot_share_one_resource_and_silently_select_agent_b(self):
        draft = self.transport.original["spec_dict"]
        draft["nodes"] = draft["nodes"][:1]
        draft["plan"][1]["node"] = draft["plan"][0]["node"]
        reserved = self.reserve()
        with self.assertRaisesRegex(AdapterError, "pre_submit_failed"):
            self.start(reserved)
        final = self.adapter.get(reserved.execution_id, reserved.owner_id)
        self.assertEqual((final.phase, final.outcome), ("REVOKED", "NOT_SUBMITTED"))
        self.assertFalse(self.transport.operation_calls("blueprint.save"))
        self.assertFalse(self.transport.operation_calls("user.session.submit"))
        self.assertEqual(len(self.transport.operation_calls("revoke")), 1)

    def test_bearer_validation_is_shared_bounded_and_preserves_error_codes(self):
        valid = ("a", "abc._~+/-==", "a" * 16384)
        for token in valid:
            self.assertTrue(valid_bearer("Bearer " + token))
        invalid = (
            None,
            42,
            "Bearer ",
            "Basic abc",
            "bearer abc",
            "Bearer a b",
            "Bearer abc\n",
            "Bearer a=b",
            "Bearer token!",
            "Bearer \N{SNOWMAN}",
            "Bearer " + "a" * 16385,
        )
        reserved = self.reserve()
        for authorization in invalid:
            with self.subTest(authorization_type=type(authorization).__name__):
                self.assertFalse(valid_bearer(authorization))
                with self.assertRaisesRegex(AdapterError, "invalid_authorization"):
                    self.adapter.start(
                        reserved.execution_id,
                        reserved.owner_id,
                        authorization,
                        TOKEN_A,
                        {},
                    )
        for token in (None, "", "token!", "a" * 16385):
            with self.assertRaisesRegex(AdapterError, "invalid_initiating_token"):
                self.adapter.start(
                    reserved.execution_id, reserved.owner_id, CALLER, token, {}
                )
        self.assertFalse(self.transport.calls)
        self.assertEqual(
            self.adapter.get(reserved.execution_id, reserved.owner_id).phase, "RESERVED"
        )

    def test_cancel_never_targets_an_unconfirmed_or_changed_workflow(self):
        record = self.start()
        self.transport.sessions[record.mas_session_id]["handle"] = "another-workflow"
        with self.assertRaisesRegex(AdapterError, "cancel_unconfirmed"):
            self.adapter.request_cancel(record.execution_id, record.owner_id)
        self.assertFalse(self.transport.operation_calls("session.cancel"))
        self.assertFalse(self.transport.operation_calls("revoke"))

    def test_observer_reloads_authorization_for_every_request(self):
        record = self.start()
        supplied = []

        def current_observer():
            supplied.append(len(supplied))
            return OBSERVER

        self.adapter._observer_authorization = current_observer
        self.adapter.observe(record.execution_id)
        self.adapter.read_state(record.execution_id, record.owner_id)
        self.assertEqual(len(supplied), 4)
        self.assertTrue(
            all(
                call[3]["Authorization"] != CALLER
                for call in self.transport.operation_calls("session.state.get")
            )
        )

    def test_definitive_initiate_rejection_never_recovers_or_submits(self):
        for status in (400, 401, 403, 404, 405):
            with self.subTest(status=status):
                self.transport.initiate_status = status
                record = self.reserve()
                with self.assertRaisesRegex(
                    AdapterError, "initiate_rejected"
                ) as captured:
                    self.start(record)
                self.assertNotIn(TOKEN_A, str(captured.exception))
                current = self.adapter.get(record.execution_id, record.owner_id)
                self.assertEqual(current.phase, "REJECTED")
                self.assertEqual(current.outcome, "NOT_SUBMITTED")
                self.assertNotIn(record.execution_id, self.adapter.pending_runs())
        self.assertFalse(self.transport.operation_calls("recover"))
        self.assertFalse(self.transport.operation_calls("user.session.submit"))

    def test_503_initiate_response_can_follow_commit_and_must_recover(self):
        self.transport.initiate_status = 503
        record = self.start()
        self.assertEqual(record.phase, "RUNNING")
        self.assertEqual(len(self.transport.operation_calls("initiate")), 1)
        self.assertEqual(len(self.transport.operation_calls("recover")), 1)

    def test_service_provider_failure_before_http_is_definitive_and_redacted(self):
        for invalid in (False, True):
            with self.subTest(invalid=invalid):

                def unavailable():
                    if invalid:
                        return "invalid token " + TOKEN_A
                    raise FileNotFoundError(TOKEN_A)

                self.adapter._api_authorization = unavailable
                record = self.reserve()
                with self.assertRaisesRegex(
                    AdapterError, "initiate_rejected"
                ) as captured:
                    self.start(record)
                self.assertNotIn(TOKEN_A, str(captured.exception))
                self.assertEqual(
                    self.adapter.get(record.execution_id, record.owner_id).phase,
                    "REJECTED",
                )
        self.assertFalse(self.transport.calls)

    def test_provider_failure_during_recovery_retains_committed_grant_until_restored(
        self,
    ):
        for invalid in (False, True):
            with self.subTest(invalid=invalid):
                calls = []

                def interrupted_provider():
                    calls.append(True)
                    if len(calls) == 1:
                        return API
                    if invalid:
                        return "bad key " + TOKEN_A
                    raise FileNotFoundError(TOKEN_A)

                self.adapter._api_authorization = interrupted_provider
                self.transport.fail_initiate_once = True
                record = self.reserve()
                with self.assertRaisesRegex(
                    AdapterError, "initiate_unknown"
                ) as captured:
                    self.start(record)
                self.assertNotIn(TOKEN_A, str(captured.exception))
                unknown = self.adapter.get(record.execution_id, record.owner_id)
                self.assertEqual(unknown.phase, "INITIATE_UNKNOWN")
                self.assertIn(record.execution_id, self.adapter.pending_runs())
                self.assertEqual(self.adapter.observe(record.execution_id), unknown)
                self.adapter._api_authorization = lambda: API
                recovered = self.adapter.observe(record.execution_id)
                self.assertEqual(recovered.phase, "REVOKED")
                self.assertEqual(recovered.outcome, "NOT_SUBMITTED")
        self.assertEqual(len(self.transport.operation_calls("initiate")), 2)
        self.assertFalse(self.transport.operation_calls("user.session.submit"))

    def test_observer_provider_failure_retains_execution_and_retries_after_restore(
        self,
    ):
        record = self.start()
        self.transport.sessions[record.mas_session_id]["status"] = "COMPLETED"

        def unavailable():
            raise FileNotFoundError(TOKEN_A)

        self.adapter._observer_authorization = unavailable
        unknown = self.adapter.observe(record.execution_id)
        self.assertEqual(unknown.phase, "UNKNOWN")
        self.assertFalse(self.transport.operation_calls("revoke"))
        self.adapter._observer_authorization = lambda: OBSERVER
        recovered = self.adapter.observe(record.execution_id)
        self.assertEqual(recovered.phase, "REVOKED")
        self.assertEqual(recovered.outcome, "COMPLETED")
        self.assertEqual(len(self.transport.operation_calls("initiate")), 1)
        self.assertEqual(len(self.transport.operation_calls("user.session.submit")), 1)


if __name__ == "__main__":
    unittest.main()
