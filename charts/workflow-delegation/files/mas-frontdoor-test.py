import json
import os
import ssl
import sys
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener

MAX_RESPONSE_BYTES = 1_048_576
API_PREFIX = "/api"
STREAM_READ_TIMEOUT_SECONDS = 30
HEARTBEAT_TIMEOUT_SECONDS = 20
EXECUTION_TIMEOUT_SECONDS = 120

OPENER = build_opener(ProxyHandler({}))


class CheckFailure(RuntimeError):
    pass


def require(condition, message):
    if not condition:
        raise CheckFailure(message)


def decode_json(raw, label):
    try:
        return json.loads(raw)
    except Exception as exc:
        raise CheckFailure(f"{label} returned invalid JSON") from exc


def call(base_url, method, path, payload=None, token=None, host=None, timeout=30):
    headers = {"Accept": "application/json"}
    if payload is not None:
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = "Bearer " + token
    if host:
        headers["Host"] = host
    body = None if payload is None else json.dumps(payload).encode("utf-8")
    request = Request(base_url + API_PREFIX + path, data=body, headers=headers, method=method)
    try:
        with OPENER.open(request, timeout=timeout) as response:
            raw = response.read(MAX_RESPONSE_BYTES + 1)
            status = response.status
            response_headers = response.headers
    except HTTPError as error:
        raw = error.read(MAX_RESPONSE_BYTES + 1)
        status = error.code
        response_headers = error.headers
    except (TimeoutError, URLError) as exc:
        raise CheckFailure(f"{method} {path} transport failed: {type(exc).__name__}") from exc
    require(len(raw) <= MAX_RESPONSE_BYTES, f"{method} {path} response exceeded the test size limit")
    return status, response_headers, raw


def get_access_token():
    issuer = os.environ["MAS_SSO_ISSUER"]
    form = urlencode({
        "grant_type": "password",
        "client_id": os.environ["MAS_CALLER_CLIENT_ID"],
        "username": os.environ["MAS_CALLER_USERNAME"],
        "password": os.environ["MAS_CALLER_PASSWORD"],
    }).encode("utf-8")
    request = Request(
        issuer + "/protocol/openid-connect/token",
        data=form,
        headers={"Content-Type": "application/x-www-form-urlencoded", "Accept": "application/json"},
        method="POST",
    )
    try:
        with OPENER.open(request, timeout=30) as response:
            raw = response.read(MAX_RESPONSE_BYTES + 1)
    except (HTTPError, TimeoutError, URLError) as exc:
        raise CheckFailure(f"test caller token request failed: {type(exc).__name__}") from exc
    require(len(raw) <= MAX_RESPONSE_BYTES, "token response exceeded the test size limit")
    token = decode_json(raw, "test caller token endpoint").get("access_token")
    require(isinstance(token, str) and token, "test caller token response has no access token")
    return token


def compare_unauthenticated_errors(direct_url, proxy_url, host):
    path = "/sessions/user.session.create"
    payload = {"blueprintId": "not-used-by-unauthenticated-request", "metadata": {}}
    direct_status, _, direct_raw = call(direct_url, "POST", path, payload, host=host)
    proxy_status, _, proxy_raw = call(proxy_url, "POST", path, payload)
    require(direct_status == 401 and proxy_status == direct_status, "missing-token status changed through Praxis")
    require(decode_json(direct_raw, "direct missing-token response") ==
            decode_json(proxy_raw, "proxied missing-token response"),
            "missing-token response body changed through Praxis")


def save_test_blueprint(direct_url, token, host):
    blueprint = {
        "name": "Praxis MAS front-door acceptance",
        "description": "Deterministic no-external-service Helm acceptance workflow.",
        "nodes": [
            {
                "rid": "test_question",
                "name": "Test question",
                "type": "user_question_node",
                "config": {"type": "user_question_node"},
            },
            {
                "rid": "test_mock_agent",
                "name": "Test mock agent",
                "type": "mock_agent_node",
                "config": {
                    "type": "mock_agent_node",
                    "echo_message": "Praxis MAS front-door acceptance completed.",
                },
            },
            {
                "rid": "test_final_answer",
                "name": "Test final answer",
                "type": "final_answer_node",
                "config": {"type": "final_answer_node"},
            },
        ],
        "plan": [
            {"uid": "test_question_step", "node": "test_question"},
            {"uid": "test_mock_agent_step", "after": "test_question_step", "node": "test_mock_agent"},
            {"uid": "test_final_answer_step", "after": "test_mock_agent_step", "node": "test_final_answer"},
        ],
    }
    status, _, raw = call(
        direct_url,
        "POST",
        "/blueprints/blueprint.save",
        {"blueprintRaw": json.dumps(blueprint)},
        token=token,
        host=host,
    )
    require(status == 201, f"direct blueprint save returned HTTP {status}")
    blueprint_id = decode_json(raw, "direct blueprint save").get("blueprint_id")
    require(isinstance(blueprint_id, str) and blueprint_id, "blueprint save response has no ID")
    return blueprint_id


def consume_events(base_url, session_id, token, host, stream):
    path = "/sessions/session.subscribe?" + urlencode({"sessionId": session_id})
    headers = {"Accept": "application/x-ndjson", "Authorization": "Bearer " + token}
    if host:
        headers["Host"] = host
    request = Request(base_url + API_PREFIX + path, headers=headers, method="GET")
    response = None
    try:
        response = OPENER.open(request, timeout=STREAM_READ_TIMEOUT_SECONDS)
        stream["status"] = response.status
        stream["content_type"] = response.headers.get("Content-Type", "")
        stream["buffering"] = response.headers.get("X-Accel-Buffering", "")
        stream["response"] = response
        stream["connected"].set()
        while True:
            line = response.readline()
            if not line:
                break
            event = decode_json(line, "MAS NDJSON stream")
            if not isinstance(event, dict):
                raise CheckFailure("MAS NDJSON event is not an object")
            if event.get("type") == "heartbeat":
                stream["heartbeat"].set()
            else:
                stream["application_events"] += 1
                stream["application_event"].set()
            if stream["heartbeat"].is_set() and stream["application_event"].is_set():
                break
    except (HTTPError, TimeoutError, URLError, OSError, CheckFailure) as exc:
        stream["error"] = type(exc).__name__
        stream["connected"].set()
    finally:
        if response is not None:
            response.close()


def run_session(base_url, token, host, blueprint_id, route_name, session_ids):
    status, _, raw = call(
        base_url,
        "POST",
        "/sessions/user.session.create",
        {"blueprintId": blueprint_id, "metadata": {}},
        token=token,
        host=host,
    )
    require(status == 200, f"{route_name} session create returned HTTP {status}")
    session_id = decode_json(raw, f"{route_name} session create")
    require(isinstance(session_id, str) and session_id, f"{route_name} session ID is invalid")
    session_ids.append(session_id)

    stream = {
        "connected": threading.Event(),
        "heartbeat": threading.Event(),
        "application_event": threading.Event(),
        "application_events": 0,
        "error": None,
        "response": None,
    }
    thread = threading.Thread(
        target=consume_events,
        args=(base_url, session_id, token, host, stream),
        daemon=True,
    )
    thread.start()
    require(stream["connected"].wait(15), f"{route_name} event subscription did not connect")
    require(stream.get("status") == 200, f"{route_name} event subscription returned HTTP {stream.get('status')}")
    require("application/x-ndjson" in stream.get("content_type", ""),
            f"{route_name} event subscription did not return NDJSON")
    require(stream.get("buffering", "").lower() == "no",
            f"{route_name} event subscription lost X-Accel-Buffering: no")

    if not stream["heartbeat"].wait(HEARTBEAT_TIMEOUT_SECONDS):
        if stream.get("response") is not None:
            stream["response"].close()
        raise CheckFailure(f"{route_name} event subscription did not forward a heartbeat")

    status, _, raw = call(
        base_url,
        "POST",
        "/sessions/user.session.submit",
        {
            "sessionId": session_id,
            "inputs": {"question": "Run the Praxis MAS front-door acceptance workflow."},
            "scope": "public",
        },
        token=token,
        host=host,
    )
    detail = raw.decode("utf-8", errors="replace").replace("\n", " ")[:300]
    require(status == 202, f"{route_name} session submit returned HTTP {status}: {detail}")
    submission = decode_json(raw, f"{route_name} session submit")
    require(submission.get("sessionId") == session_id, f"{route_name} submit changed session ID")
    require(isinstance(submission.get("workflowId"), str) and submission["workflowId"],
            f"{route_name} submit returned no Temporal workflow ID")

    deadline = time.monotonic() + EXECUTION_TIMEOUT_SECONDS
    final_status = None
    while time.monotonic() < deadline:
        status, _, raw = call(
            base_url,
            "GET",
            "/sessions/session.status.get?" + urlencode({"sessionId": session_id}),
            token=token,
            host=host,
        )
        require(status == 200, f"{route_name} session status returned HTTP {status}")
        final_status = decode_json(raw, f"{route_name} session status")
        if final_status == "COMPLETED":
            break
        if final_status in ("FAILED", "CANCELLED"):
            raise CheckFailure(f"{route_name} Temporal session ended with {final_status}")
        time.sleep(2)
    require(final_status == "COMPLETED", f"{route_name} Temporal session did not complete")

    thread.join(timeout=10)
    if thread.is_alive() and stream.get("response") is not None:
        stream["response"].close()
        thread.join(timeout=5)
    require(not thread.is_alive(), f"{route_name} event stream did not stop after client close")
    require(stream.get("error") is None, f"{route_name} event stream failed: {stream.get('error')}")
    require(stream["application_events"] > 0,
            f"{route_name} event stream contained no MAS workflow events")

    status, _, raw = call(
        base_url,
        "GET",
        "/sessions/session.state.get?" + urlencode({"sessionId": session_id}),
        token=token,
        host=host,
    )
    require(status == 200, f"{route_name} session state returned HTTP {status}")
    state = decode_json(raw, f"{route_name} session state")
    require(isinstance(state, dict), f"{route_name} session state is not an object")
    return session_id, submission["workflowId"], state


def best_effort_cleanup(direct_url, token, host, session_ids, blueprint_id):
    for session_id in session_ids:
        try:
            call(
                direct_url,
                "DELETE",
                "/sessions/session.delete?" + urlencode({"sessionId": session_id}),
                token=token,
                host=host,
            )
        except Exception:
            pass
    if blueprint_id:
        try:
            call(
                direct_url,
                "DELETE",
                "/blueprints/remove.blueprint?" + urlencode({"blueprintId": blueprint_id}),
                token=token,
                host=host,
            )
        except Exception:
            pass


def main():
    direct_url = os.environ["MAS_DIRECT_URL"].rstrip("/")
    proxy_url = os.environ["MAS_PROXY_URL"].rstrip("/")
    host = os.environ["MAS_PUBLIC_HOST"]
    token = get_access_token()
    session_ids = []
    blueprint_id = None
    try:
        compare_unauthenticated_errors(direct_url, proxy_url, host)
        blueprint_id = save_test_blueprint(direct_url, token, host)
        direct_session, direct_workflow, direct_state = run_session(
            direct_url, token, host, blueprint_id, "direct", session_ids,
        )
        proxy_session, proxy_workflow, proxy_state = run_session(
            proxy_url, token, None, blueprint_id, "Praxis", session_ids,
        )
        require(direct_state.keys() == proxy_state.keys(),
                "direct and proxied session state shapes differ")
        require(direct_workflow and proxy_workflow, "Temporal workflow IDs are missing")
        print(
            "MAS front-door acceptance passed: auth errors match, "
            "direct and Praxis sessions returned HTTP 202 and completed in Temporal, "
            "and both NDJSON streams forwarded a heartbeat and workflow events."
        )
    finally:
        best_effort_cleanup(direct_url, token, host, session_ids, blueprint_id)


if __name__ == "__main__":
    try:
        main()
    except CheckFailure as exc:
        print(str(exc), file=sys.stderr)
        sys.exit(1)
    except Exception:
        print("MAS front-door acceptance failed; inspect MAS, Praxis, and Temporal logs.", file=sys.stderr)
        sys.exit(1)
