#!/usr/bin/env python3
"""Probe unchanged MAS session APIs without a cluster or execution backend.

Run with a Python environment containing the reviewed MAS dependencies:
    python -B scripts/verify-mas-session-contract.py --mas-root /path/to/mas

The probe imports the supplied checkout, uses its real Flask routes, session
service, projector, lifecycle, and state models, and substitutes only external
dependencies: authentication, persistence, graph construction, and execution.
It makes no network calls and does not edit MAS. Successful assertions document
both usable API behavior and counterexamples; they do not prove live acceptance.
"""

import argparse
import subprocess
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch


REVIEWED_REVISION = "011ff75459fc8f29be086a3c0de6229957b41ad8"


def run_probe(root):
    sys.dont_write_bytecode = True
    sys.path[:0] = [
        str(root / "lib"),
        str(root / "adapters"),
        str(root / "global_utils" / "src"),
        str(root),
    ]

    from flask import Flask
    from inbound.flask.endpoints.sessions import sessions_bp
    from mas.core.auth.models import AuthCredentials
    from mas.core.element_deps import ElementBuildContext
    from mas.core.execution_context import ExecutionContextHolder, SessionContext
    from mas.engine.distributed.node_executor import NodeExecutor
    from mas.core.identity import Identity
    from mas.elements.llms.common.chat.message import ChatMessage, Role
    from mas.elements.nodes.a2a_agent.a2a_agent_node import A2AAgentNode
    from mas.elements.nodes.common.workload.task import Task
    from mas.elements.nodes.common.workload.thread import Thread
    from mas.elements.nodes.user_question.user_question import UserQuestionNode
    from mas.elements.providers.a2a_client.converter import A2AConverter
    from mas.elements.providers.mcp_server_client.config import McpProviderConfig
    from mas.elements.providers.mcp_server_client.mcp_provider_factory import (
        McpProviderFactory,
    )
    from mas.graph.state.graph_state import GraphState
    from mas.session.domain.session_record import SessionRecord
    from mas.session.execution.input_projector import SessionInputProjector
    from mas.session.execution.lifecycle import SessionLifecycle
    from mas.session.service import SessionService

    for name, module in tuple(sys.modules.items()):
        if name.split(".")[0] in {"mas", "inbound", "global_utils", "config"}:
            filename = getattr(module, "__file__", None)
            if filename and not Path(filename).resolve().is_relative_to(root):
                raise RuntimeError(
                    f"Imported {name} from outside the supplied checkout"
                )

    class Repository:
        """Use copies to model the persistence boundary, not shared objects."""

        def __init__(self, record):
            self.record = record.model_copy(deep=True)

        def fetch(self, session_id):
            assert session_id == self.record.run_id
            return self.record.model_copy(deep=True)

        def save(self, record):
            self.record = record.model_copy(deep=True)

    class Engine:
        """Record execution requests without importing or contacting Temporal."""

        def __init__(self):
            self.requests = []
            self.cancelled = []
            self.count = 0
            self.on_submit = None

        def generate_handle(self, session_id):
            self.count += 1
            return f"probe-{session_id}-{self.count}"

        def submit(self, session, request):
            self.requests.append(request)
            if self.on_submit:
                self.on_submit(request)

        def cancel(self, handle):
            self.cancelled.append(handle)

    class ContractProbe(unittest.TestCase):
        def setUp(self):
            self.session_id = "probe-session"
            identity = Identity.user("probe-user")
            record = SessionRecord(
                run_id=self.session_id,
                identity=identity,
                blueprint_id="probe-blueprint",
                execution_context=SessionContext(
                    session_id=self.session_id,
                    identity=identity,
                ),
            )
            self.repo = Repository(record)
            self.engine = Engine()

            def build_session(session_id):
                current = self.repo.fetch(session_id)
                return SimpleNamespace(
                    record=current,
                    execution_context=current.execution_context,
                )

            manager = SimpleNamespace(
                get_record=self.repo.fetch,
                get_session=build_session,
            )
            self.service = SessionService(
                manager,
                SessionInputProjector(self.repo),
                self.engine,
            )
            self.lifecycle = SessionLifecycle(self.repo)
            self.app = Flask(__name__)
            self.app.config["admin_allowed_users"] = ["probe-user"]
            self.app.container = SimpleNamespace(
                session_service=self.service,
                settings_service=None,
                token_validator=SimpleNamespace(
                    validate=lambda token: AuthCredentials(
                        token=token,
                        claims={"sub": "probe-user"},
                    )
                ),
            )
            self.app.register_blueprint(sessions_bp, url_prefix="/sessions")
            self.client = self.app.test_client()
            self.headers = {"Authorization": "Bearer synthetic-probe-credential"}

        def submit(self):
            return self.client.post(
                "/sessions/user.session.submit",
                headers=self.headers,
                json={"sessionId": self.session_id, "inputs": {"user_prompt": "probe"}},
            )

        def state(self):
            return self.client.get(
                "/sessions/session.state.get",
                headers=self.headers,
                query_string={"sessionId": self.session_id},
            ).get_json()

        def status(self):
            return self.client.get(
                "/sessions/session.status.get",
                headers=self.headers,
                query_string={"sessionId": self.session_id},
            ).get_json()

        def test_submit_exposes_session_and_original_workflow_id(self):
            response = self.submit()
            self.assertEqual(response.status_code, 202)
            body = response.get_json()
            self.assertEqual(body["sessionId"], self.session_id)
            self.assertEqual(body["workflowId"], self.repo.record.engine_handle)
            self.assertEqual(
                self.state()["turn_observability"]["turn_id"], body["workflowId"]
            )

        def test_later_submission_replaces_session_snapshot(self):
            first = self.submit().get_json()["workflowId"]
            second = self.submit().get_json()["workflowId"]
            self.assertNotEqual(first, second)
            self.assertEqual(self.state()["turn_observability"]["turn_id"], second)
            self.assertEqual(self.status(), "QUEUED")
            self.assertEqual(
                self.engine.requests[0].session_context.engine_handle, first
            )

        def test_execution_submission_precedes_http_response(self):
            seen = []

            def observe(request):
                seen.append(self.state()["turn_observability"]["turn_id"])
                self.assertEqual(seen[-1], request.session_context.engine_handle)

            self.engine.on_submit = observe
            response = self.submit()
            self.assertEqual(response.status_code, 202)
            self.assertEqual(seen, [response.get_json()["workflowId"]])

        def test_lost_submit_response_does_not_prove_execution_absent(self):
            def lose_response(request):
                raise TimeoutError("synthetic response loss after recording submission")

            self.engine.on_submit = lose_response
            self.assertEqual(self.submit().status_code, 500)
            self.assertEqual(len(self.engine.requests), 1)
            self.assertEqual(self.status(), "QUEUED")
            self.assertEqual(
                self.state()["turn_observability"]["turn_id"],
                self.engine.requests[0].session_context.engine_handle,
            )

        def test_live_dispatch_is_not_in_rest_snapshot_before_completion(self):
            self.submit()
            record = self.repo.fetch(self.session_id)
            self.lifecycle.begin(record, "public")
            running_state = record.graph_state.model_copy(deep=True)
            running_state.turn_observability["delegation_dispatches"] = {
                "task-one": {
                    "child_thread_id": "context-one",
                    "target_agent_uid": "agent_a",
                },
            }
            self.assertEqual(
                self.state()["turn_observability"]["delegation_dispatches"], {}
            )
            self.lifecycle.complete(record, running_state)
            self.assertEqual(self.status(), "COMPLETED")
            self.assertIn(
                "task-one", self.state()["turn_observability"]["delegation_dispatches"]
            )

        def test_failure_and_cancellation_do_not_publish_live_graph_state(self):
            for terminal in ("fail", "cancel"):
                with self.subTest(terminal=terminal):
                    self.setUp()
                    self.submit()
                    record = self.repo.fetch(self.session_id)
                    self.lifecycle.begin(record, "public")
                    running_state = record.graph_state.model_copy(deep=True)
                    running_state.turn_observability["delegation_dispatches"] = {
                        "live-task": {}
                    }
                    if terminal == "fail":
                        self.lifecycle.fail(record, RuntimeError("synthetic failure"))
                    else:
                        self.lifecycle.cancel(record)
                    self.assertIn(self.status(), {"FAILED", "CANCELLED"})
                    self.assertEqual(
                        self.state()["turn_observability"]["delegation_dispatches"], {}
                    )

        def test_later_session_status_does_not_describe_original_execution(self):
            original = self.submit().get_json()["workflowId"]
            record = self.repo.fetch(self.session_id)
            self.lifecycle.complete(record, record.graph_state)
            self.assertEqual(self.status(), "COMPLETED")
            later = self.submit().get_json()["workflowId"]
            self.assertNotEqual(original, later)
            self.assertEqual(self.status(), "QUEUED")

        def test_cancel_response_acknowledges_request_before_terminal_state(self):
            self.submit()
            record = self.repo.fetch(self.session_id)
            self.lifecycle.begin(record, "public")
            response = self.client.post(
                "/sessions/session.cancel",
                headers=self.headers,
                json={"sessionId": self.session_id},
            )
            self.assertEqual(response.status_code, 200)
            self.assertEqual(response.get_json()["status"], "CANCELLED")
            self.assertEqual(self.status(), "RUNNING")
            self.assertEqual(self.engine.cancelled, [record.engine_handle])

        def test_stream_projection_excludes_execution_binding_channels(self):
            projected = GraphState().get_streamable_state()
            for channel in (
                "threads",
                "workspaces",
                "inter_packets",
                "turn_observability",
            ):
                self.assertNotIn(channel, projected)

        def test_question_node_reuses_thread_but_generates_new_task_ids(self):
            thread = Thread.create("probe", "probe", "question")
            sent = []
            node = SimpleNamespace(
                uid="question",
                threads=SimpleNamespace(list_threads_by_initiator=lambda uid: [thread]),
                workspaces=Mock(),
                copy_graphstate_messages_to_workspace=Mock(),
                broadcast_task=lambda task: sent.append(task) or ["packet"],
            )
            UserQuestionNode._initiate_workflow(node, "first submission", GraphState())
            UserQuestionNode._initiate_workflow(node, "later submission", GraphState())
            self.assertEqual(sent[0].thread_id, sent[1].thread_id)
            self.assertNotEqual(sent[0].task_id, sent[1].task_id)

        def test_outbound_a2a_omits_internal_task_and_workflow_identity(self):
            from google.protobuf.json_format import MessageToDict

            message = ChatMessage(role=Role.USER, content="same delegated operation")
            converter = A2AConverter()
            transport = Mock(return_value=(message, {}))
            node = SimpleNamespace(
                a2a_provider=SimpleNamespace(send_message_sync=transport),
                _wait_for_completion=True,
                _poll_interval=1,
                _max_poll_attempts=1,
            )
            wire_messages = []
            tasks = [Task.create("probe", thread_id="reused-context") for _ in range(2)]
            self.assertNotEqual(tasks[0].task_id, tasks[1].task_id)
            for task in tasks:
                A2AAgentNode._delegate_without_streaming(node, message, task)
                kwargs = transport.call_args.kwargs
                self.assertNotIn("task_id", kwargs)
                self.assertNotIn("workflow_id", kwargs)
                wire = MessageToDict(
                    converter.to_a2a_message(
                        message,
                        context_id=kwargs["context_id"],
                    ),
                    preserving_proto_field_name=True,
                )
                self.assertTrue(wire.pop("message_id"))
                wire_messages.append(wire)
            self.assertEqual(wire_messages[0], wire_messages[1])

        def test_submit_preserves_caller_and_trace_context_without_new_fields(self):
            credentials = AuthCredentials(
                token="synthetic-submit-credential",
                claims={"sub": "submitter"},
            )
            with (
                patch("mas.session.service.get_trace_id", return_value="trace-fixture"),
                patch("mas.session.service.get_span_id", return_value="span-fixture"),
            ):
                self.service.submit(
                    self.session_id, {"user_prompt": "probe"}, credentials=credentials
                )
            request = self.engine.requests[-1]
            self.assertEqual(request.run_context.credentials, credentials)
            self.assertEqual(request.run_context.auth_token, credentials.token)
            self.assertEqual(
                request.run_context.trace_context,
                {
                    "trace_id": "trace-fixture",
                    "span_id": "span-fixture",
                },
            )
            self.assertEqual(
                set(request.run_context.model_dump()),
                {
                    "hitl_enabled",
                    "credentials",
                    "trace_context",
                },
            )
            self.assertNotIn(credentials.token, self.repo.record.model_dump_json())

        def test_mcp_caller_fallback_and_static_token_precedence_remain_intact(self):
            self.assertEqual(self.submit().status_code, 202)
            holder = ExecutionContextHolder()
            holder.run = self.engine.requests[-1].run_context
            deps = ElementBuildContext(execution_ctx=holder)
            factory = McpProviderFactory()
            config = McpProviderConfig(
                mcp_url="https://mcp.invalid/",
                additional_headers={"X-MCP-Fixture": "retained"},
            )
            headers = factory._build_headers(config, deps=deps)
            self.assertEqual(
                headers,
                {
                    "Authorization": self.headers["Authorization"],
                    "X-MCP-Fixture": "retained",
                },
            )
            static = config.model_copy(update={"bearer_token": "synthetic-static-mcp"})
            self.assertEqual(
                factory._build_headers(static, deps=deps)["Authorization"],
                "Bearer synthetic-static-mcp",
            )
            self.assertEqual(config.additional_headers, {"X-MCP-Fixture": "retained"})

        def test_tracing_uses_authenticated_submitter_before_session_owner(self):
            credentials = AuthCredentials(
                token="synthetic-submit-credential",
                claims={"sub": "different-submitter"},
            )
            self.service.submit(
                self.session_id, {"user_prompt": "probe"}, credentials=credentials
            )
            request = self.engine.requests[-1]
            owner = request.session_context.identity_id
            self.assertNotEqual(owner, credentials.user_id)
            self.assertEqual(
                NodeExecutor._trace_user_id(request.run_context, owner),
                credentials.user_id,
            )
            self.assertEqual(NodeExecutor._trace_user_id(None, owner), owner)

    suite = unittest.defaultTestLoader.loadTestsFromTestCase(ContractProbe)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return result.wasSuccessful()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mas-root", type=Path, required=True)
    args = parser.parse_args()
    root = args.mas_root.resolve(strict=True)
    revision = subprocess.check_output(
        ["git", "-C", str(root), "rev-parse", "HEAD"],
        text=True,
    ).strip()
    if revision != REVIEWED_REVISION:
        parser.error(
            f"Expected reviewed MAS revision {REVIEWED_REVISION}; got {revision}"
        )
    status_command = [
        "git",
        "-C",
        str(root),
        "status",
        "--porcelain",
        "--untracked-files=all",
    ]
    if subprocess.check_output(status_command, text=True):
        parser.error("MAS checkout must be clean before running this read-only probe")
    print(f"MAS baseline: {revision}", flush=True)
    try:
        with (
            patch(
                "socket.socket.connect",
                side_effect=AssertionError("Network access is forbidden"),
            ),
            patch(
                "socket.socket.connect_ex",
                side_effect=AssertionError("Network access is forbidden"),
            ),
            patch(
                "socket.getaddrinfo",
                side_effect=AssertionError("Network access is forbidden"),
            ),
        ):
            success = run_probe(root)
    finally:
        if subprocess.check_output(status_command, text=True):
            raise RuntimeError("MAS checkout is no longer clean after the probe")
    return 0 if success else 1


if __name__ == "__main__":
    sys.exit(main())
