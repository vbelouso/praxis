"""Opt-in real MAS SDK composition, with fixture MAS/OAuth/Praxis peers.

Run with the reviewed MAS dependency environment and MAS_ROOT=/path/to/mas.
Only loopback networking is allowed. No MAS engine, Temporal, OAuth server, or
production Praxis filter is exercised; this is not workflow acceptance.
"""

import asyncio
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import importlib.abc
import ipaddress
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading
import unittest
from unittest.mock import patch
from urllib.parse import urlsplit
from uuid import uuid4
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import test_mas_delegation_server as wire
from mas_delegation.server import HttpTransport

REVIEWED_REVISION = "011ff75459fc8f29be086a3c0de6229957b41ad8"
MAS_ROOT = os.environ.get("MAS_ROOT")


class NoTemporal(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path=None, target=None):
        if "temporal" in fullname.lower():
            raise AssertionError("Temporal imports are forbidden in this probe")
        return None


@unittest.skipUnless(MAS_ROOT, "Set MAS_ROOT and use the MAS dependency Python")
class MasSdkCompositionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = Path(MAS_ROOT).resolve(strict=True)
        cls.status_command = [
            "git",
            "-C",
            str(cls.root),
            "status",
            "--porcelain",
            "--untracked-files=all",
        ]
        cls.assert_clean()
        revision = subprocess.check_output(
            ["git", "-C", str(cls.root), "rev-parse", "HEAD"], text=True
        ).strip()
        if revision != REVIEWED_REVISION:
            raise AssertionError("MAS_ROOT must contain the reviewed revision")
        cls.addClassCleanup(cls.assert_clean)
        old_path = list(sys.path)
        cls.addClassCleanup(sys.path.__setitem__, slice(None), old_path)
        sys.path[:0] = [
            str(cls.root / "lib"),
            str(cls.root / "adapters"),
            str(cls.root / "global_utils/src"),
            str(cls.root),
        ]
        guard = NoTemporal()
        sys.meta_path.insert(0, guard)
        cls.addClassCleanup(sys.meta_path.remove, guard)
        cls.enterClassContext(patch.object(sys, "dont_write_bytecode", True))

        original_connect = socket.socket.connect
        original_connect_ex = socket.socket.connect_ex
        original_lookup = socket.getaddrinfo

        def allowed(host):
            if host == "localhost":
                return
            try:
                if ipaddress.ip_address(host).is_loopback:
                    return
            except ValueError:
                pass
            raise AssertionError("Only loopback network access is allowed")

        def connect(sock, address):
            if not isinstance(address, tuple):
                raise AssertionError("Non-IP connections are forbidden")
            allowed(address[0])
            return original_connect(sock, address)

        def connect_ex(sock, address):
            if not isinstance(address, tuple):
                raise AssertionError("Non-IP connections are forbidden")
            allowed(address[0])
            return original_connect_ex(sock, address)

        def lookup(host, *args, **kwargs):
            allowed(host)
            return original_lookup(host, *args, **kwargs)

        for name, replacement in (
            ("socket.socket.connect", connect),
            ("socket.socket.connect_ex", connect_ex),
            ("socket.getaddrinfo", lookup),
        ):
            cls.enterClassContext(patch(name, replacement))
        # Dependencies must be installed in the selected interpreter; an opted-in
        # run fails on missing dependencies instead of silently reducing coverage.
        from a2a.client.errors import A2AClientError
        from mas.core.auth.models import AuthCredentials
        from mas.core.element_deps import ElementBuildContext
        from mas.core.execution_context import ExecutionContextHolder, RunContext
        from mas.elements.llms.common.chat.message import ChatMessage, Role
        from mas.elements.nodes.a2a_agent.a2a_agent_node_factory import (
            A2AAgentNodeFactory,
        )
        from mas.elements.nodes.a2a_agent.config import A2AAgentNodeConfig
        from mas.elements.nodes.common.workload.task import Task
        from mas.elements.providers.a2a_client.client import A2AClient

        cls.mas = {
            "A2AClientError": A2AClientError,
            "AuthCredentials": AuthCredentials,
            "ElementBuildContext": ElementBuildContext,
            "ExecutionContextHolder": ExecutionContextHolder,
            "RunContext": RunContext,
            "ChatMessage": ChatMessage,
            "Role": Role,
            "A2AAgentNodeFactory": A2AAgentNodeFactory,
            "A2AAgentNodeConfig": A2AAgentNodeConfig,
            "Task": Task,
            "A2AClient": A2AClient,
        }
        cls.assert_import_origins()

    @classmethod
    def assert_clean(cls):
        if subprocess.check_output(cls.status_command, text=True):
            raise AssertionError("The reviewed MAS checkout must remain clean")

    @classmethod
    def assert_import_origins(cls):
        for name, module in tuple(sys.modules.items()):
            if name.split(".")[0] in {"mas", "global_utils", "config"}:
                filename = getattr(module, "__file__", None)
                if filename and not Path(filename).resolve().is_relative_to(cls.root):
                    raise AssertionError(
                        "MAS module imported outside MAS_ROOT: " + name
                    )

    def setUp(self):
        self.peer = wire.WireTests(methodName="runTest")
        self.addCleanup(self.peer.doCleanups)
        self.peer.setUp()
        self.received = []
        self.received_lock = threading.Lock()
        self.polling = False
        self.tasks = {}
        self.contexts = {}
        test = self

        class AgentPeer(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                headers = {key.lower(): value for key, value in self.headers.items()}
                method = body["method"]
                task_id = (
                    str(uuid4()) if method == "SendMessage" else body["params"]["id"]
                )
                evidence = {
                    "execution_id": headers.get("x-workflow-id"),
                    "delegation_session_id": headers.get(
                        "x-workflow-delegation-session"
                    ),
                    "target": urlsplit(self.path).path.split("/")[1],
                    "authorization": headers.get("authorization"),
                    "rpc_method": method,
                    "task_id": task_id,
                    "client_port": self.client_address[1],
                    "context_id": body.get("params", {})
                    .get("message", {})
                    .get("contextId"),
                }
                status = 200
                with test.received_lock:
                    if method == "SendMessage":
                        test.tasks[task_id] = evidence
                    elif method == "GetTask":
                        original = test.tasks.get(task_id, {})
                        evidence["context_id"] = original.get("context_id")
                        binding = ("execution_id", "delegation_session_id", "target")
                        if any(evidence[key] != original.get(key) for key in binding):
                            status = 403
                    else:
                        status = 405
                    evidence["accepted"] = status == 200
                    test.received.append(evidence)
                task = {
                    "id": task_id,
                    "status": {
                        "state": "TASK_STATE_WORKING"
                        if test.polling and method == "SendMessage"
                        else "TASK_STATE_COMPLETED"
                    },
                    "artifacts": [
                        {
                            "artifactId": "binding",
                            "parts": [{"text": json.dumps(evidence)}],
                        }
                    ],
                }
                result = {
                    "jsonrpc": "2.0",
                    "id": body["id"],
                    "result": {"task": task} if method == "SendMessage" else task,
                }
                if status != 200:
                    result = {"error": "fixture_task_binding_denied"}
                encoded = json.dumps(result).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

        port = self.peer.start_server(ThreadingHTTPServer(("127.0.0.1", 0), AgentPeer))

        class PeerTransport(HttpTransport):
            """Stand in for Praxis routing; lifecycle remains the MAS peer fixture."""

            def raw(self, service, method, path, headers, body=None, stream=False):
                if service == "praxis" and path.startswith(("/agent-a/", "/agent-b/")):
                    service = "agents"
                return super().raw(service, method, path, headers, body, stream=stream)

        transport = PeerTransport(
            {**self.peer.transport.services, "agents": f"http://127.0.0.1:{port}"}
        )
        # These are fixture wiring changes before reservation; actual public
        # requests still traverse the production boundary, transport and relay.
        self.peer.adapter._transport = transport
        self.peer.transport.raw = transport.raw
        self.peer.adapter._worker_base_url = f"http://127.0.0.1:{self.peer.relay_port}"
        self.addCleanup(self.assert_import_origins)

    def draft(self, run):
        saves = [
            body
            for _, path, _, body in self.peer.calls
            if path.endswith("blueprint.save")
        ]
        return next(
            json.loads(body["blueprintRaw"])
            for body in saves
            if run["execution_id"] in body["blueprintRaw"]
        )

    def build(self, draft, suffix):
        config = self.mas["A2AAgentNodeConfig"].model_validate(
            next(
                node["config"]
                for node in draft["nodes"]
                if node["rid"] == "agent-" + suffix
            )
        )
        holder = self.mas["ExecutionContextHolder"]()
        holder.run = self.mas["RunContext"](
            credentials=self.mas["AuthCredentials"](token=wire.caller("alice")[7:])
        )
        node = self.mas["A2AAgentNodeFactory"]().create(
            config,
            retriever=None,
            deps=self.mas["ElementBuildContext"](execution_ctx=holder),
        )
        self.contexts[id(node)] = holder
        return node

    def send(self, node):
        response, metadata = node._delegate_without_streaming(
            self.mas["ChatMessage"](
                role=self.mas["Role"].USER, content="Execute fixture step"
            ),
            self.mas["Task"].create("composition", thread_id="shared-conversation"),
        )
        self.assertTrue(metadata["is_success"])
        self.assertEqual(metadata["state"], "TASK_STATE_COMPLETED")
        # This transport metadata is not the baseline node's AgentResult.success.
        return json.loads(response.content)

    def assert_binding(self, evidence, run, target):
        self.assertEqual(evidence["execution_id"], run["execution_id"])
        self.assertEqual(
            evidence["delegation_session_id"], run["delegation_session_id"]
        )
        self.assertEqual(evidence["target"], target)
        self.assertEqual(evidence["authorization"], wire.WORKER)
        self.assertNotEqual(evidence["authorization"], wire.caller("alice"))
        self.assertEqual(evidence["context_id"], "shared-conversation")
        self.assertTrue(evidence["accepted"])

    def reconnect(self, node, task_id):
        """Open a new real MAS/SDK client against the saved advertised interface."""

        async def read():
            provider = node.a2a_provider
            async with self.mas["A2AClient"](
                provider.base_url,
                agent_card=provider.agent_card,
                headers=provider.headers,
            ) as client:
                result = await client.get_task(task_id)
            self.assertTrue(result.is_success)
            return json.loads(result.task.artifacts[0].parts[0].text)

        return asyncio.run(read())

    def test_sdk_polling_and_reconnection_preserve_original_run_bindings(self):
        self.polling = True
        runs = [self.peer.start_run(), self.peer.start_run()]
        drafts = [self.draft(run) for run in runs]
        jobs = [
            (run, suffix, self.build(draft, suffix))
            for run, draft in zip(runs, drafts)
            for suffix in ("a", "b")
        ]
        with ThreadPoolExecutor(max_workers=4) as executor:
            results = list(executor.map(lambda job: self.send(job[2]), jobs))
        self.assertEqual(len(self.received), 8)
        for (run, suffix, node), result in zip(jobs, results):
            matching = [
                item for item in self.received if item["task_id"] == result["task_id"]
            ]
            self.assertEqual(
                [item["rpc_method"] for item in matching], ["SendMessage", "GetTask"]
            )
            self.assertNotEqual(matching[0]["client_port"], matching[1]["client_port"])
            for evidence in matching:
                self.assert_binding(evidence, run, "agent-" + suffix)
            self.assertEqual(
                self.contexts[id(node)].run.auth_token, wire.caller("alice")[7:]
            )
            self.assertEqual(
                node.a2a_provider.headers["Authorization"], wire.caller("alice")
            )

        original_task = results[0]["task_id"]
        rebuilt = self.build(deepcopy(drafts[0]), "a")
        reconnected = self.reconnect(rebuilt, original_task)
        self.assertEqual(reconnected["rpc_method"], "GetTask")
        self.assert_binding(reconnected, runs[0], "agent-a")
        # The fixture models a target's task access check: another run's grant
        # cannot read this task even though it uses the same initiating subject.
        with self.assertRaisesRegex(self.mas["A2AClientError"], "HTTP Error 403"):
            self.reconnect(self.build(drafts[1], "a"), original_task)
        denied = self.received[-1]
        self.assertFalse(denied["accepted"])
        self.assertEqual(denied["execution_id"], runs[1]["execution_id"])
        self.assertEqual(
            denied["delegation_session_id"], runs[1]["delegation_session_id"]
        )

    def test_concurrent_delayed_sdk_calls_and_original_run_revocation(self):
        first = self.peer.start_run()
        first_draft = deepcopy(self.draft(first))
        second = self.peer.start_run()
        second_draft = self.draft(second)
        for field in (
            "execution_id",
            "mas_session_id",
            "mas_workflow_id",
            "delegation_session_id",
        ):
            self.assertNotEqual(first[field], second[field])
        jobs = [
            (run, suffix, self.build(draft, suffix))
            for run, draft in ((first, first_draft), (second, second_draft))
            for suffix in ("a", "b")
        ]
        with ThreadPoolExecutor(max_workers=4) as executor:
            results = list(executor.map(lambda job: self.send(job[2]), jobs))
        for (run, suffix, _), evidence in zip(jobs, results):
            self.assert_binding(evidence, run, "agent-" + suffix)
        self.assert_binding(self.send(self.build(first_draft, "b")), first, "agent-b")
        self.peer.sessions[first["mas_session_id"]]["status"] = "COMPLETED"
        final = self.peer.adapter.observe(first["execution_id"])
        self.assertEqual((final.phase, final.outcome), ("REVOKED", "COMPLETED"))
        self.assertEqual(final.mas_workflow_id, first["mas_workflow_id"])
        revocations = [
            {name.lower(): value for name, value in headers.items()}
            for _, path, headers, _ in self.peer.calls
            if path.endswith("/revoke")
        ]
        self.assertEqual(len(revocations), 1)
        self.assertEqual(revocations[0]["x-workflow-id"], first["execution_id"])
        self.assertEqual(
            revocations[0]["x-workflow-delegation-session"],
            first["delegation_session_id"],
        )
        before = len(self.received)
        with self.assertRaisesRegex(self.mas["A2AClientError"], "HTTP Error 409"):
            self.send(self.build(first_draft, "a"))
        self.assertEqual(len(self.received), before)
        self.assert_binding(self.send(self.build(second_draft, "a")), second, "agent-a")
        self.assertEqual(
            self.peer.adapter.get(
                second["execution_id"],
                second["owner_id"],
            ).phase,
            "RUNNING",
        )


if __name__ == "__main__":
    unittest.main()
