"""One-shot MAS session lifecycle; MAS retains all graph orchestration.

The adapter stores identifiers and outcomes, never caller or OAuth credentials.
Its host authenticates ingress and Worker calls independently of run selectors,
prevents direct resubmission to these sessions, and schedules ``observe`` calls.
Storage is intentionally process-local, matching the initial Praxis PoC boundary.
"""

from copy import deepcopy
from dataclasses import dataclass, replace
import json
import re
import threading
from typing import Any, Callable, Protocol
from urllib.parse import urlencode, urlsplit
from uuid import uuid4


TARGETS = ("agent-a", "agent-b")
TERMINAL = frozenset({"COMPLETED", "FAILED", "CANCELLED"})
NONTERMINAL = frozenset({"PENDING", "QUEUED", "RUNNING", "LOCKED", "IN_USE"})
IDENTIFIER = re.compile(r"[A-Za-z0-9_-]{1,256}\Z")
BEARER_TOKEN = re.compile(r"[A-Za-z0-9._~+/-]+=*\Z")
MAX_BEARER_TOKEN_LENGTH = 16384


def valid_bearer(value: Any) -> bool:
    """Check the shared Bearer syntax and bound credentials to 16 KiB."""
    return (
        isinstance(value, str)
        and value.startswith("Bearer ")
        and len(value) <= MAX_BEARER_TOKEN_LENGTH + len("Bearer ")
        and BEARER_TOKEN.fullmatch(value[len("Bearer ") :]) is not None
    )


class AdapterError(Exception):
    """A fixed diagnostic code safe for an HTTP error or log."""

    def __init__(self, code: str, execution_id: str | None = None):
        super().__init__(code)
        self.code = code
        self.execution_id = execution_id


class TransportError(Exception):
    """The transport cannot establish whether the upstream handled a request."""


class _CredentialUnavailable(TransportError):
    pass


class _UpstreamRejection(AdapterError):
    def __init__(self, service, status):
        super().__init__("upstream_request_failed")
        self.service, self.status = service, status


@dataclass(frozen=True)
class HttpResponse:
    status: int
    body: Any = None


class Transport(Protocol):
    def request(
        self,
        service: str,
        method: str,
        path: str,
        headers: dict[str, str],
        body: Any = None,
    ) -> HttpResponse: ...


@dataclass(frozen=True)
class RunRecord:
    execution_id: str
    owner_id: str
    source_blueprint_id: str
    phase: str = "RESERVED"
    delegation_session_id: str | None = None
    mas_blueprint_id: str | None = None
    mas_session_id: str | None = None
    mas_workflow_id: str | None = None
    outcome: str | None = None
    cleanup_pending: bool = False
    cancel_requested: bool = False
    error: str | None = None


@dataclass(frozen=True)
class EgressContext:
    execution_id: str
    delegation_session_id: str
    target: str
    mas_workflow_id: str | None

    def headers(self) -> dict[str, str]:
        return {
            "x-workflow-id": self.execution_id,
            "x-workflow-delegation-session": self.delegation_session_id,
            "x-workflow-scope": "agent.invoke",
        }


class MasDelegationAdapter:
    """Bind an independent grant to exactly one fresh MAS session/submission.

    ``api_authorization`` returns the initiation-service Bearer credential.
    ``observer_authorization`` returns a current MAS-accepted admin Bearer; it
    is fetched again on every request so expiry does not force Token_A reuse.
    The transport must impose timeouts and normalize network failures to
    TransportError without including request headers or bodies in diagnostics.
    """

    def __init__(
        self,
        transport: Transport,
        api_authorization: Callable[[], str],
        observer_authorization: Callable[[], str],
        worker_base_url: str,
        agent_node_uids: dict[str, str] | None = None,
        agent_cards: dict[str, dict] | None = None,
        max_runs: int = 10000,
    ):
        base = urlsplit(worker_base_url)
        if (
            base.scheme not in {"http", "https"}
            or not base.hostname
            or base.username
            or base.password
            or base.query
            or base.fragment
        ):
            raise AdapterError("invalid_worker_base_url")
        uids = agent_node_uids or {"agent-a": "agent_a", "agent-b": "agent_b"}
        if set(uids) != set(TARGETS) or len(set(uids.values())) != len(TARGETS):
            raise AdapterError("invalid_agent_uids")
        if isinstance(max_runs, bool) or not isinstance(max_runs, int) or max_runs <= 0:
            raise AdapterError("invalid_run_limit")
        self._transport = transport
        self._api_authorization = api_authorization
        self._observer_authorization = observer_authorization
        self._worker_base_url = worker_base_url.rstrip("/")
        self._agent_uids = dict(uids)
        self._agent_cards = deepcopy(agent_cards or {})
        self._max_runs = max_runs
        self._lock = threading.RLock()
        self._runs: dict[str, RunRecord] = {}
        self._operations: dict[str, threading.Lock] = {}

    def reserve(self, owner_id: str, source_blueprint_id: str) -> RunRecord:
        if not isinstance(owner_id, str) or not owner_id or len(owner_id) > 1024:
            raise AdapterError("invalid_owner")
        self._identifier(source_blueprint_id)
        record = RunRecord(uuid4().hex, owner_id, source_blueprint_id)
        with self._lock:
            if len(self._runs) >= self._max_runs:
                raise AdapterError("run_capacity_reached")
            self._runs[record.execution_id] = record
            self._operations[record.execution_id] = threading.Lock()
        return record

    def get(self, execution_id: str, owner_id: str) -> RunRecord:
        with self._lock:
            record = self._record(execution_id)
            if record.owner_id != owner_id:
                raise AdapterError("run_not_found")
            return record

    def pending_runs(self) -> tuple[str, ...]:
        with self._lock:
            return tuple(
                key
                for key, record in self._runs.items()
                if record.phase
                not in {"RESERVED", "REJECTED", "REVOKED", "INITIALIZING"}
            )

    def start(
        self,
        execution_id: str,
        owner_id: str,
        caller_authorization: str,
        initiating_token: str,
        inputs: dict,
    ) -> RunRecord:
        """Submit graph work at most once; a second call always conflicts."""
        self._authorization(caller_authorization)
        if not isinstance(initiating_token, str) or not valid_bearer(
            "Bearer " + initiating_token
        ):
            raise AdapterError("invalid_initiating_token")
        if not isinstance(inputs, dict) or "turn_observability" in inputs:
            raise AdapterError("invalid_inputs")
        with self._operation(execution_id):
            record = self.get(execution_id, owner_id)
            if record.phase != "RESERVED":
                raise AdapterError("run_already_started", execution_id)
            self._update(execution_id, phase="INITIALIZING")
            try:
                grant = self._initiate(execution_id, initiating_token)
            except (AdapterError, TransportError) as error:
                if (
                    isinstance(error, AdapterError)
                    and error.code == "initiate_rejected"
                ):
                    self._update(
                        execution_id,
                        phase="REJECTED",
                        outcome="NOT_SUBMITTED",
                        error="initiate_rejected",
                    )
                    raise AdapterError("initiate_rejected", execution_id) from None
                # A response can be lost after a committed INITIATE. RECOVER
                # never establishes another grant or needs retained Token_A.
                self._update(
                    execution_id, phase="INITIATE_UNKNOWN", error="initiate_unknown"
                )
                raise AdapterError("initiate_unknown", execution_id) from None
            self._update(execution_id, delegation_session_id=grant)
            try:
                document = self._mas(
                    "GET",
                    "/api/blueprints/available.blueprints.resolved.get?"
                    + urlencode({"blueprintId": record.source_blueprint_id}),
                )
                blueprint = self._blueprint(document, execution_id)
                saved = self._mas(
                    "POST",
                    "/api/blueprints/blueprint.save",
                    {"blueprintRaw": json.dumps(blueprint), "metadata": {}},
                )
                blueprint_id = self._field(saved, "blueprint_id")
                self._update(
                    execution_id,
                    mas_blueprint_id=blueprint_id,
                )
                session_id = self._mas(
                    "POST",
                    "/api/sessions/user.session.create",
                    {"blueprintId": blueprint_id, "metadata": {}, "hitlEnabled": False},
                    authorization=caller_authorization,
                )
                self._identifier(session_id)
                self._update(execution_id, mas_session_id=session_id)
            except (AdapterError, TransportError):
                # No submit attempt exists. Revocation here cannot interrupt a
                # workflow. MAS artifacts remain available for history/results.
                self._update(
                    execution_id,
                    phase="TERMINAL",
                    outcome="NOT_SUBMITTED",
                    cleanup_pending=True,
                    error="pre_submit_failed",
                )
                self._cleanup(execution_id)
                raise AdapterError("pre_submit_failed", execution_id) from None
            self._update(execution_id, phase="SUBMITTING")
            try:
                submitted = self._mas(
                    "POST",
                    "/api/sessions/user.session.submit",
                    {
                        "sessionId": session_id,
                        "inputs": deepcopy(inputs),
                        "scope": "public",
                    },
                    authorization=caller_authorization,
                )
                if (
                    not isinstance(submitted, dict)
                    or submitted.get("sessionId") != session_id
                ):
                    raise AdapterError("invalid_submit_response")
                workflow_id = self._field(submitted, "workflowId")
            except (AdapterError, TransportError) as error:
                if (
                    isinstance(error, _UpstreamRejection)
                    and error.service == "mas"
                    and error.status in {401, 403, 422}
                ):
                    # MAS authentication/body validation rejects these before
                    # calling submit, so no execution can have been staged.
                    self._update(
                        execution_id,
                        phase="TERMINAL",
                        outcome="NOT_SUBMITTED",
                        cleanup_pending=True,
                        error="submit_rejected",
                    )
                    return self._cleanup(execution_id)
                # Even HTTP 500 may follow staging and an execution attempt.
                # Public status is reconciled later; graph work is never retried.
                return self._update(
                    execution_id, phase="UNKNOWN", error="submit_outcome_unknown"
                )
            return self._update(
                execution_id, phase="RUNNING", mas_workflow_id=workflow_id, error=None
            )

    def observe(self, execution_id: str) -> RunRecord:
        """Reconcile and clean up without resubmitting or retaining credentials."""
        with self._operation(execution_id):
            record = self._record(execution_id)
            if record.phase == "INITIATE_UNKNOWN":
                try:
                    grant = self._recover(execution_id)
                except (AdapterError, TransportError):
                    return record
                self._update(
                    execution_id,
                    delegation_session_id=grant,
                    phase="TERMINAL",
                    outcome="NOT_SUBMITTED",
                    cleanup_pending=True,
                )
                return self._cleanup(execution_id)
            if record.phase in {"TERMINAL", "REVOKED"}:
                return self._cleanup(execution_id)
            if record.phase not in {"RUNNING", "UNKNOWN"} or not record.mas_session_id:
                return record
            query = urlencode({"sessionId": record.mas_session_id})
            try:
                before = self._mas("GET", "/api/sessions/session.state.get?" + query)
                status = self._mas("GET", "/api/sessions/session.status.get?" + query)
                after = self._mas("GET", "/api/sessions/session.state.get?" + query)
                handles = (self._turn_id(before), self._turn_id(after))
                if not handles[0] or handles[0] != handles[1]:
                    raise AdapterError("execution_binding_mismatch")
                if record.mas_workflow_id and handles[0] != record.mas_workflow_id:
                    raise AdapterError("execution_binding_mismatch")
                if not isinstance(status, str) or status not in TERMINAL | NONTERMINAL:
                    raise AdapterError("invalid_session_status")
            except (AdapterError, TransportError):
                return self._update(
                    execution_id, phase="UNKNOWN", error="observation_unconfirmed"
                )
            self._update(execution_id, mas_workflow_id=handles[0], error=None)
            if status in TERMINAL:
                self._update(
                    execution_id,
                    phase="TERMINAL",
                    outcome=status,
                    cleanup_pending=True,
                )
                return self._cleanup(execution_id)
            # Staged QUEUED state after an ambiguous submit is not evidence the
            # engine accepted or rejected it. Preserve that uncertainty.
            return self._record(execution_id)

    def request_cancel(self, execution_id: str, owner_id: str) -> RunRecord:
        with self._operation(execution_id):
            record = self.get(execution_id, owner_id)
            if record.phase not in {"RUNNING", "UNKNOWN"} or not record.mas_session_id:
                raise AdapterError("run_not_cancellable", execution_id)
            try:
                state = self._mas(
                    "GET",
                    "/api/sessions/session.state.get?"
                    + urlencode({"sessionId": record.mas_session_id}),
                )
                if (
                    not record.mas_workflow_id
                    or self._turn_id(state) != record.mas_workflow_id
                ):
                    raise AdapterError("execution_binding_mismatch")
                acknowledged = self._mas(
                    "POST",
                    "/api/sessions/session.cancel",
                    {"sessionId": record.mas_session_id},
                )
                if (
                    not isinstance(acknowledged, dict)
                    or acknowledged.get("sessionId") != record.mas_session_id
                    or acknowledged.get("status") != "CANCELLED"
                ):
                    raise AdapterError("invalid_cancel_response")
            except (AdapterError, TransportError):
                raise AdapterError("cancel_unconfirmed", execution_id) from None
            # This is only an acknowledgement. observe must confirm the stored
            # terminal state and original handle before revocation.
            return self._update(execution_id, cancel_requested=True)

    def read_state(self, execution_id: str, owner_id: str) -> dict:
        """Read the owner's retained MAS result without copying it into records."""
        with self._operation(execution_id):
            record = self.get(execution_id, owner_id)
            if not record.mas_session_id or not record.mas_workflow_id:
                raise AdapterError("state_unconfirmed", execution_id)
            try:
                state = self._mas(
                    "GET",
                    "/api/sessions/session.state.get?"
                    + urlencode({"sessionId": record.mas_session_id}),
                )
                if self._turn_id(state) != record.mas_workflow_id:
                    raise AdapterError("execution_binding_mismatch", execution_id)
                return state
            except TransportError:
                raise AdapterError("state_unavailable", execution_id) from None

    def egress_context(self, execution_id: str, target: str) -> EgressContext:
        """Resolve a selector only after the host authenticates its Worker."""
        with self._lock:
            record = self._record(execution_id)
            if (
                target not in TARGETS
                or record.phase not in {"SUBMITTING", "RUNNING", "UNKNOWN"}
                or not record.delegation_session_id
            ):
                raise AdapterError("egress_denied")
            return EgressContext(
                record.execution_id,
                record.delegation_session_id,
                target,
                record.mas_workflow_id,
            )

    def _initiate(self, execution_id: str, token: str) -> str:
        try:
            response = self._praxis(
                "initiate", execution_id, {"x-workflow-subject-token": token}
            )
            return self._field(response, "delegation_session_id")
        except _UpstreamRejection as error:
            # The Praxis filter rejects context/authentication/policy before
            # mutation with these statuses. 503 can follow partial creation.
            if error.service == "praxis" and error.status in {400, 401, 403, 404, 405}:
                raise AdapterError("initiate_rejected") from None
        except _CredentialUnavailable:
            # No first HTTP request was possible. A provider failure during
            # RECOVER below still propagates as unknown, preserving any grant.
            raise AdapterError("initiate_rejected") from None
        except AdapterError as error:
            if error.code == "invalid_authorization":
                raise AdapterError("initiate_rejected") from None
        except TransportError:
            pass
        return self._recover(execution_id)

    def _recover(self, execution_id: str) -> str:
        return self._field(
            self._praxis("recover", execution_id), "delegation_session_id"
        )

    def _cleanup(self, execution_id: str) -> RunRecord:
        record = self._record(execution_id)
        if record.cleanup_pending:
            try:
                self._praxis(
                    "revoke",
                    execution_id,
                    {"x-workflow-delegation-session": record.delegation_session_id},
                )
            except (AdapterError, TransportError):
                return self._update(execution_id, error="revoke_pending")
            record = self._update(
                execution_id, phase="REVOKED", cleanup_pending=False, error=None
            )
        # Keep both MAS artifacts. Deleting the private blueprint can break
        # session reconstruction; deleting the session discards graph results.
        return record

    def _blueprint(self, document: Any, execution_id: str) -> dict:
        if not isinstance(document, dict) or not isinstance(
            document.get("spec_dict"), dict
        ):
            raise AdapterError("invalid_blueprint")
        draft = deepcopy(document["spec_dict"])
        nodes, plan = draft.get("nodes"), draft.get("plan")
        if not isinstance(nodes, list) or not isinstance(plan, list):
            raise AdapterError("invalid_blueprint")
        if not all(isinstance(item, dict) for item in nodes + plan):
            raise AdapterError("invalid_blueprint")
        rewritten = set()
        for target, uid in self._agent_uids.items():
            steps = [step for step in plan if step.get("uid") == uid]
            if len(steps) != 1 or not isinstance(steps[0].get("node"), str):
                raise AdapterError("invalid_agent_plan")
            rid = steps[0]["node"].removeprefix("$ref:")
            if rid in rewritten:
                raise AdapterError("shared_agent_resource")
            resources = [node for node in nodes if node.get("rid") == rid]
            if len(resources) != 1:
                raise AdapterError("unresolved_agent_resource")
            resource = resources[0]
            config = resource.get("config")
            if resource.get("type") != "a2a_agent_node" or not isinstance(config, dict):
                raise AdapterError("invalid_agent_resource")
            card = deepcopy(self._agent_cards.get(target, config.get("agent_card")))
            if not isinstance(card, dict):
                raise AdapterError("pinned_agent_card_required")
            base = f"{self._worker_base_url}/runs/{execution_id}/{target}"
            interfaces = card.get(
                "supported_interfaces", card.get("supportedInterfaces")
            )
            if not isinstance(interfaces, list) or not interfaces:
                raise AdapterError("invalid_agent_card")
            for interface in interfaces:
                if not isinstance(interface, dict) or not isinstance(
                    interface.get("url"), str
                ):
                    raise AdapterError("invalid_agent_card")
                endpoint = urlsplit(interface["url"])
                if endpoint.query or endpoint.fragment:
                    raise AdapterError("invalid_agent_card")
                interface["url"] = base + "/" + endpoint.path.lstrip("/")
            if "url" in card:
                card["url"] = base + "/"
            config["base_url"] = base + "/"
            config["agent_card"] = card
            # Delegated nodes authenticate through the local Worker gateway.
            # A static inventory bearer must not be copied into a private draft.
            config.pop("bearer_token", None)
            rewritten.add(rid)
        if any(
            node.get("type") == "a2a_agent_node" and node.get("rid") not in rewritten
            for node in nodes
        ):
            raise AdapterError("unexpected_agent_resource")
        return draft

    def _mas(self, method: str, path: str, body=None, authorization=None):
        return self._request(
            "mas",
            method,
            path,
            {
                "Authorization": self._service_authorization(
                    self._observer_authorization
                )
                if authorization is None
                else self._authorization(authorization)
            },
            body,
        )

    def _praxis(self, operation: str, execution_id: str, extra=None):
        headers = {
            "Authorization": self._service_authorization(self._api_authorization),
            "x-workflow-id": execution_id,
        }
        if operation in {"initiate", "recover"}:
            headers.update(
                {
                    "x-workflow-targets": ",".join(TARGETS),
                    "x-workflow-scope": "agent.invoke",
                }
            )
        headers.update(extra or {})
        return self._request(
            "praxis", "POST", "/_praxis/delegations/" + operation, headers
        )

    def _request(self, service, method, path, headers, body=None):
        response = self._transport.request(service, method, path, headers, body)
        if not isinstance(response, HttpResponse) or not isinstance(
            response.status, int
        ):
            raise AdapterError("invalid_upstream_response")
        if not 200 <= response.status < 300:
            # Never reflect upstream error bodies: they can include credentials.
            raise _UpstreamRejection(service, response.status)
        return response.body

    def _service_authorization(self, provider):
        try:
            return self._authorization(provider())
        except Exception:
            # Mounted-file/refresh-provider errors belong to the integration
            # boundary; arbitrary exception text must not expose credentials.
            raise _CredentialUnavailable("service_authorization_unavailable") from None

    def _operation(self, execution_id):
        with self._lock:
            self._record(execution_id)
            return self._operations[execution_id]

    def _record(self, execution_id):
        with self._lock:
            try:
                return self._runs[execution_id]
            except KeyError:
                raise AdapterError("run_not_found") from None

    def _update(self, execution_id, **changes):
        with self._lock:
            record = replace(self._record(execution_id), **changes)
            self._runs[execution_id] = record
            return record

    @staticmethod
    def _authorization(value):
        if not valid_bearer(value):
            raise AdapterError("invalid_authorization")
        return value

    @staticmethod
    def _identifier(value):
        if not isinstance(value, str) or not IDENTIFIER.fullmatch(value):
            raise AdapterError("invalid_upstream_identifier")
        return value

    @classmethod
    def _field(cls, body, key):
        if not isinstance(body, dict):
            raise AdapterError("invalid_upstream_response")
        return cls._identifier(body.get(key))

    @classmethod
    def _turn_id(cls, state):
        if not isinstance(state, dict):
            raise AdapterError("invalid_session_state")
        turn = state.get("turn_observability")
        if not isinstance(turn, dict):
            raise AdapterError("invalid_session_state")
        return cls._identifier(turn.get("turn_id"))
