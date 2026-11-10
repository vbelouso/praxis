#!/usr/bin/env python3
"""Test per-run Agent URLs through unchanged MAS and its real A2A SDK.

Run with the reviewed MAS dependencies installed:
    python -B scripts/verify-mas-run-routing.py --mas-root /path/to/mas

The probe uses real MAS blueprint save/update routes, validation/resolution,
deployment serialization, node factory, provider, and A2A HTTP transport. Only
authentication, blueprint persistence, and the receiving HTTP service are test
fixtures. With --praxis-binary, requests traverse the real Praxis router before
reaching the receiver. The production delegation filter is not exercised.
No MAS workflow backend or live cluster is contacted. Only loopback HTTP is used.
"""

import argparse
import json
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.metadata import version
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4


REVIEWED_REVISION = "011ff75459fc8f29be086a3c0de6229957b41ad8"
SYNTHETIC_BEARER = "synthetic-worker-identity"


def run_probe(root, praxis_binary):
    sys.dont_write_bytecode = True
    sys.path[:0] = [
        str(root / "lib"),
        str(root / "adapters"),
        str(root / "global_utils" / "src"),
        str(root),
    ]

    from flask import Flask
    from inbound.flask.endpoints.blueprints import blueprints_bp
    from mas.blueprints.models.blueprint import BlueprintDocument, BlueprintSpec
    from mas.blueprints.resolver import BlueprintResolver
    from mas.blueprints.service import BlueprintService
    from mas.core.auth.models import AuthCredentials
    from mas.core.element_deps import ElementBuildContext
    from mas.core.enums import ResourceCategory
    from mas.core.execution_context import ExecutionContextHolder, RunContext
    from mas.elements.llms.common.chat.message import ChatMessage, Role
    from mas.elements.nodes.a2a_agent.a2a_agent_node_factory import A2AAgentNodeFactory
    from mas.elements.nodes.common.workload.task import Task
    from mas.engine.distributed.deployment_extractor import NodeDeploymentExtractor
    from mas.graph.models.workflow import RTStep, Step
    from mas.graph.models.step_context import StepContext
    from mas.session.domain.session_registry import SessionRegistry

    for name, module in tuple(sys.modules.items()):
        if name.split(".")[0] in {"mas", "inbound", "global_utils", "config"}:
            filename = getattr(module, "__file__", None)
            if filename and not Path(filename).resolve().is_relative_to(root):
                raise RuntimeError(
                    f"Imported {name} from outside the supplied checkout"
                )

    class BlueprintRepository:
        def __init__(self):
            self.documents = {}

        def save(self, *, identity, spec, rid_refs, metadata):
            blueprint_id = str(uuid4())
            self.documents[blueprint_id] = BlueprintDocument(
                blueprint_id=blueprint_id,
                identity=identity,
                spec_dict=spec.model_dump(mode="json"),
                rid_refs=list(rid_refs),
                metadata=dict(metadata),
            )
            return blueprint_id

        def load(self, blueprint_id):
            return self.documents[blueprint_id].model_copy(deep=True)

        def update(self, *, blueprint_id, spec, rid_refs):
            self.documents[blueprint_id] = self.load(blueprint_id).model_copy(
                update={
                    "spec_dict": spec.model_dump(mode="json"),
                    "rid_refs": list(rid_refs),
                }
            )
            return True

    class NoInventory:
        def __getattr__(self, name):
            raise AssertionError(
                f"Inline Agent settings must not fetch shared inventory: {name}"
            )

    class RoutingProbe(unittest.TestCase):
        def setUp(self):
            self.registrations = {
                "run-one": "delegation-one",
                "run-two": "delegation-two",
            }
            self.requests = []
            self.lock = threading.Lock()
            probe = self

            class Receiver(BaseHTTPRequestHandler):
                def log_message(self, *args):
                    pass

                def do_POST(self):
                    body = json.loads(
                        self.rfile.read(int(self.headers["Content-Length"]))
                    )
                    rpc = "method" in body
                    message = body.get("params", body)["message"]
                    parts = self.path.strip("/").split("/")
                    reference = parts[1] if parts[0] == "runs" else None
                    with probe.lock:
                        delegation = probe.registrations.get(reference)
                        probe.requests.append(
                            {
                                "path": self.path,
                                "reference": reference,
                                "delegation": delegation,
                                "context_id": message.get("contextId"),
                                "authenticated": self.headers.get("Authorization")
                                == f"Bearer {SYNTHETIC_BEARER}",
                            }
                        )
                    # A canonical address is deliberately accepted for the
                    # negative control: it demonstrates loss of the run label.
                    result = {
                        "task": {
                            "id": str(uuid4()),
                            "contextId": message.get("contextId", ""),
                            "status": {"state": "TASK_STATE_COMPLETED"},
                            "artifacts": [
                                {
                                    "artifactId": "evidence",
                                    "parts": [
                                        {
                                            "text": json.dumps(
                                                {
                                                    "reference": reference,
                                                    "delegation": delegation,
                                                }
                                            )
                                        }
                                    ],
                                }
                            ],
                        }
                    }
                    if rpc:
                        result = {"jsonrpc": "2.0", "id": body["id"], "result": result}
                    encoded = json.dumps(result).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(encoded)))
                    self.end_headers()
                    self.wfile.write(encoded)

            self.server = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
            self.server.daemon_threads = True
            self.thread = threading.Thread(
                target=self.server.serve_forever, daemon=True
            )
            self.thread.start()
            self.addCleanup(self.close_server)
            self.base = f"http://127.0.0.1:{self.server.server_port}"
            if praxis_binary:
                self.start_praxis(praxis_binary)
            self.repo = BlueprintRepository()
            self.service = BlueprintService(
                self.repo,
                BlueprintResolver(NoInventory(), NoInventory()),
            )
            self.app = Flask(__name__)
            self.app.config["admin_allowed_users"] = ["probe-user"]
            self.app.container = SimpleNamespace(
                blueprint_service=self.service,
                settings_service=None,
                token_validator=SimpleNamespace(
                    validate=lambda token: AuthCredentials(
                        token=token,
                        claims={"sub": "probe-user"},
                    )
                ),
            )
            self.app.register_blueprint(blueprints_bp, url_prefix="/blueprints")
            self.client = self.app.test_client()
            self.headers = {"Authorization": "Bearer synthetic-submitter"}

        def close_server(self):
            self.server.shutdown()
            self.server.server_close()
            self.thread.join(timeout=5)

        def start_praxis(self, binary):
            with socket.socket() as reserved:
                reserved.bind(("127.0.0.1", 0))
                port = reserved.getsockname()[1]
            config = {
                "listeners": [
                    {
                        "name": "run-routing-probe",
                        "address": f"127.0.0.1:{port}",
                        "filter_chains": ["proxy"],
                    }
                ],
                "filter_chains": [
                    {
                        "name": "proxy",
                        "filters": [
                            {
                                "filter": "router",
                                "routes": [{"path_prefix": "/", "cluster": "fixture"}],
                            },
                            {
                                "filter": "load_balancer",
                                "clusters": [
                                    {
                                        "name": "fixture",
                                        "endpoints": [
                                            f"127.0.0.1:{self.server.server_port}"
                                        ],
                                    }
                                ],
                            },
                        ],
                    }
                ],
                "insecure_options": {"allow_private_endpoints": True},
            }
            directory = self.enterContext(tempfile.TemporaryDirectory())
            path = Path(directory) / "praxis.yaml"
            path.write_text(json.dumps(config))
            validated = subprocess.run(
                [str(binary), "--validate", "-c", str(path)],
                capture_output=True,
                text=True,
                timeout=15,
            )
            self.assertEqual(validated.returncode, 0, validated.stderr)
            process = subprocess.Popen(
                [str(binary), "-c", str(path)],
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
                self.assertIsNone(
                    process.poll(), "Praxis exited before accepting requests"
                )
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    if time.monotonic() >= deadline:
                        self.fail("Praxis did not start before the deadline")
                    time.sleep(0.05)
            self.base = f"http://127.0.0.1:{port}"

        def draft(self, reference, protocol="JSONRPC", card_reference=None):
            nodes, plan = [], []
            for agent in ("agent-a", "agent-b"):
                address = f"{self.base}/runs/{reference}/{agent}"
                advertised = (
                    f"{self.base}/{agent}"
                    if card_reference == "canonical"
                    else f"{self.base}/runs/{card_reference or reference}/{agent}"
                )
                nodes.append(
                    {
                        "rid": agent,
                        "name": agent,
                        "type": "a2a_agent_node",
                        "config": {
                            "type": "a2a_agent_node",
                            "base_url": address,
                            "agent_card": {
                                "name": agent,
                                "description": "Loopback routing probe",
                                "version": "1.0",
                                "capabilities": {"streaming": False},
                                "default_input_modes": ["text/plain"],
                                "default_output_modes": ["text/plain"],
                                "supported_interfaces": [
                                    {
                                        "url": advertised,
                                        "protocol_binding": protocol,
                                        "protocol_version": "1.0",
                                    }
                                ],
                            },
                        },
                    }
                )
                plan.append({"uid": agent, "node": agent})
            return {"name": f"Isolated {reference}", "nodes": nodes, "plan": plan}

        def save(self, draft):
            response = self.client.post(
                "/blueprints/blueprint.save",
                headers=self.headers,
                json={"blueprintRaw": json.dumps(draft)},
            )
            self.assertEqual(response.status_code, 201, response.get_json())
            return response.get_json()["blueprint_id"]

        def snapshot(self, blueprint_id):
            resolved = self.service.load_resolved(blueprint_id)
            registry = SessionRegistry()
            for spec in resolved.nodes:
                registry.register(ResourceCategory.NODE, spec.rid.ref, None, None, spec)
            registry.freeze()
            extractor = NodeDeploymentExtractor(registry)
            snapshots = {}
            for step in resolved.plan:
                runtime_step = RTStep(
                    step=Step(
                        uid=step.uid,
                        category=ResourceCategory.NODE,
                        rid=step.node.ref,
                        type_key="a2a_agent_node",
                    ),
                    func=lambda state: state,
                )
                # This round trip is the real serialized deployment payload,
                # independent of the repository and configuration objects.
                snapshots[step.uid] = json.loads(
                    json.dumps(
                        extractor.serialize_node_blueprint(runtime_step),
                    )
                )
            return snapshots

        def build(self, serialized):
            spec = BlueprintSpec.model_validate(serialized).nodes[0]
            holder = ExecutionContextHolder()
            holder.run = RunContext(credentials=AuthCredentials(token=SYNTHETIC_BEARER))
            return A2AAgentNodeFactory().create(
                spec.config,
                retriever=None,
                deps=ElementBuildContext(execution_ctx=holder),
            )

        def send(self, node):
            response, metadata = node._delegate_without_streaming(
                ChatMessage(role=Role.USER, content="identical operation"),
                Task.create("probe", thread_id="shared-conversation"),
            )
            evidence = json.loads(response.content)
            self.assertTrue(metadata["is_success"])
            self.assertTrue(metadata["is_complete"])
            self.assertEqual(metadata["state"], "TASK_STATE_COMPLETED")
            return evidence

        def test_two_registered_runs_keep_their_labels_during_concurrent_calls(self):
            for protocol in ("JSONRPC", "mixed"):
                with self.subTest(protocol=protocol):
                    first_draft = self.draft("run-one")
                    second_draft = self.draft("run-two")
                    if protocol == "mixed":
                        for draft in (first_draft, second_draft):
                            for resource in draft["nodes"]:
                                interfaces = resource["config"]["agent_card"][
                                    "supported_interfaces"
                                ]
                                interfaces.insert(
                                    0,
                                    {**interfaces[0], "protocol_binding": "HTTP+JSON"},
                                )
                    first_id = self.save(first_draft)
                    second_id = self.save(second_draft)
                    self.assertNotEqual(first_id, second_id)
                    first = self.snapshot(first_id)
                    second = self.snapshot(second_id)
                    nodes = [
                        self.build(snapshot[agent])
                        for snapshot in (first, second)
                        for agent in ("agent-a", "agent-b")
                    ]
                    with ThreadPoolExecutor(max_workers=4) as executor:
                        results = list(executor.map(self.send, nodes))
                    self.assertEqual(
                        [result["reference"] for result in results],
                        ["run-one", "run-one", "run-two", "run-two"],
                    )
                    self.assertEqual(
                        [result["delegation"] for result in results],
                        [
                            "delegation-one",
                            "delegation-one",
                            "delegation-two",
                            "delegation-two",
                        ],
                    )
            self.assertEqual(len(self.requests), 8)
            self.assertTrue(all(request["authenticated"] for request in self.requests))
            self.assertEqual(
                {request["context_id"] for request in self.requests},
                {"shared-conversation"},
            )

        def test_delayed_first_run_rebuild_keeps_its_original_saved_snapshot(self):
            first_id = self.save(self.draft("run-one"))
            original = self.snapshot(first_id)
            second_id = self.save(self.draft("run-two"))
            self.send(self.build(self.snapshot(second_id)["agent-a"]))
            response = self.client.put(
                "/blueprints/blueprint.update",
                headers=self.headers,
                json={
                    "blueprintId": first_id,
                    "blueprintRaw": json.dumps(self.draft("run-two")),
                },
            )
            self.assertEqual(response.status_code, 200, response.get_json())
            self.assertIn(
                "run-two",
                self.service.load_resolved(first_id).nodes[0].config.base_url.path,
            )
            # Recreate an old worker's node after the new configuration exists.
            for agent in ("agent-a", "agent-b"):
                evidence = self.send(self.build(original[agent]))
                self.assertEqual(
                    evidence, {"reference": "run-one", "delegation": "delegation-one"}
                )
            self.assertEqual(original, self.snapshot(self.save(self.draft("run-one"))))

        def test_changing_only_base_url_does_not_override_the_advertised_card_url(self):
            blueprint_id = self.save(self.draft("run-one", card_reference="canonical"))
            node = self.build(self.snapshot(blueprint_id)["agent-a"])
            evidence = self.send(node)
            self.assertEqual(evidence, {"reference": None, "delegation": None})
            self.assertEqual(self.requests[-1]["path"], "/agent-a")

        def test_rest_only_card_is_rejected_by_the_baseline_default_transport(self):
            from mas.elements.common.exceptions import PluginConfigurationError

            blueprint_id = self.save(self.draft("run-one", protocol="HTTP+JSON"))
            with self.assertRaisesRegex(
                PluginConfigurationError, "no compatible transports"
            ):
                self.build(self.snapshot(blueprint_id)["agent-a"])
            self.assertEqual(self.requests, [])

        def test_baseline_agent_result_misclassifies_a_completed_response(self):
            # This documents an existing MAS limitation, not desired success
            # behavior. A passing routing probe is not full workflow acceptance.
            blueprint_id = self.save(self.draft("run-one"))
            node = self.build(self.snapshot(blueprint_id)["agent-a"])
            node.set_context(StepContext(uid="agent-a"))
            response, metadata = node._delegate_without_streaming(
                ChatMessage(role=Role.USER, content="completed operation"),
                Task.create("probe", thread_id="shared-conversation"),
            )
            self.assertTrue(metadata["is_success"])
            self.assertEqual(metadata["state"], "TASK_STATE_COMPLETED")
            self.assertNotIn("status", metadata)
            result = node._create_agent_result(response, metadata)
            self.assertFalse(result.success)
            self.assertEqual(result.execution_metadata["a2a_status"], "unknown")

    suite = unittest.defaultTestLoader.loadTestsFromTestCase(RoutingProbe)
    return unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mas-root", type=Path, required=True)
    parser.add_argument(
        "--praxis-binary",
        type=Path,
        help="forward the real MAS HTTP calls through this standard Praxis executable",
    )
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
        parser.error("MAS checkout must be clean before the probe")
    binary = args.praxis_binary.resolve(strict=True) if args.praxis_binary else None
    print(
        f"MAS baseline: {revision}; A2A SDK: {version('a2a-sdk')}; "
        f"receiver: loopback fixture; Praxis proxy: {bool(binary)}",
        flush=True,
    )
    try:
        success = run_probe(root, binary)
    finally:
        if subprocess.check_output(status_command, text=True):
            raise RuntimeError("MAS checkout is no longer clean after the probe")
    return 0 if success else 1


if __name__ == "__main__":
    sys.exit(main())
