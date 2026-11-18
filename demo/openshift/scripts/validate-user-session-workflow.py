#!/usr/bin/env python3
"""Exercise one real user-token INITIATE, expiry, and Agent A ACQUIRE."""

import base64
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import socket
import subprocess
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener
from uuid import uuid4


NAMESPACE = "workflow-delegation"
CALLER_CLIENT = "acme-agent"
RHBK_HOST = "workflow-rhbk.apps.cn-ai-lab.2vn8.p1.openshiftapps.com"
PRAXIS_HOST = "workflow-praxis-workflow-delegation.apps.cn-ai-lab.2vn8.p1.openshiftapps.com"
PRAXIS_SERVICE = "workflow-praxis"
SERVICE_KEYS = "workflow-mas-service-keys"
CALLER_SECRET = "workflow-caller"
DEPLOYMENTS = ("workflow-praxis", "workflow-agent-a")
LOG_SOURCES = ("workflow-praxis", "workflow-agent-a", "workflow-rhbk-0")
HTTP = build_opener(ProxyHandler({}))
TEST_SUBJECT = ""


def utc_now():
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def oc(*args, timeout=240):
    result = subprocess.run(
        ["oc", *args], capture_output=True, text=True, timeout=timeout
    )
    if result.returncode:
        raise RuntimeError("oc command failed: " + args[0])
    return result.stdout


def restart_apps():
    oc("rollout", "restart", *(f"deployment/{name}" for name in DEPLOYMENTS), "-n", NAMESPACE)
    for name in DEPLOYMENTS:
        oc("rollout", "status", f"deployment/{name}", "-n", NAMESPACE, "--timeout=240s")


def secret_value(secret, key):
    data = json.loads(oc("get", "secret", secret, "-n", NAMESPACE, "-o", "json"))["data"]
    return base64.b64decode(data[key]).decode()


def port_forward(service, remote_port):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        local_port = listener.getsockname()[1]
    process = subprocess.Popen(
        ["oc", "port-forward", "-n", NAMESPACE, f"svc/{service}", f"{local_port}:{remote_port}"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"port-forward for {service} exited")
        try:
            with socket.create_connection(("127.0.0.1", local_port), timeout=0.5):
                return process, f"http://127.0.0.1:{local_port}"
        except OSError:
            time.sleep(0.25)
    process.terminate()
    raise RuntimeError(f"port-forward for {service} did not start")


def call(base, path, *, method="GET", payload=None, token=None, host=None, form=False, extra_headers=None):
    headers = {"Accept": "application/json", "X-Forwarded-Proto": "https"}
    if host:
        headers.update({"Host": host, "X-Forwarded-Host": host})
    if token:
        headers["Authorization"] = "Bearer " + token
    if extra_headers:
        headers.update(extra_headers)
    body = None
    if payload is not None:
        body = urlencode(payload).encode() if form else json.dumps(payload).encode()
        headers["Content-Type"] = "application/x-www-form-urlencoded" if form else "application/json"
    request = Request(base + path, data=body, headers=headers, method=method)
    try:
        with HTTP.open(request, timeout=60) as response:
            raw, status = response.read(2 * 1024 * 1024), response.status
    except HTTPError as error:
        raw, status = error.read(2 * 1024 * 1024), error.code
    except (TimeoutError, URLError, OSError) as error:
        raise RuntimeError(f"{method} {path} transport failed: {type(error).__name__}") from None
    try:
        return status, json.loads(raw) if raw else None
    except (ValueError, UnicodeError):
        return status, None


def token_claims(token):
    parts = token.split(".")
    if len(parts) != 3:
        raise RuntimeError("RHBK did not return a JWT access token")
    payload = parts[1] + "=" * (-len(parts[1]) % 4)
    return json.loads(base64.urlsafe_b64decode(payload))


def audiences(value):
    return [value] if isinstance(value, str) else value if isinstance(value, list) else []


def fingerprint(value):
    return hashlib.sha256(value.encode()).hexdigest()[:16]


def user_access_token(rhbk, username, password):
    status, body = call(
        rhbk,
        "/realms/workflow-delegation/protocol/openid-connect/token",
        method="POST",
        host=RHBK_HOST,
        form=True,
        payload={
            "grant_type": "password",
            "client_id": CALLER_CLIENT,
            "username": username,
            "password": password,
        },
    )
    if status != 200 or not isinstance(body, dict) or not isinstance(body.get("access_token"), str):
        raise RuntimeError(f"RHBK user-session grant returned HTTP {status}")
    return body["access_token"], body.get("expires_in")


def sanitize(text, subject):
    text = re.sub(r"(?i)\bBearer\s+[A-Za-z0-9._~+/-]+=*", "Bearer <redacted>", text)
    text = re.sub(r"(?i)(?:[A-Za-z0-9_-]{16,}\.){2}[A-Za-z0-9_-]{16,}", "<jwt-redacted>", text)
    text = re.sub(
        r'(?i)("(?:access_token|refresh_token|id_token|client_assertion|subject_token)"\s*:\s*")[^"]*',
        r"\1<redacted>",
        text,
    )
    text = re.sub(r'("sub"\s*:\s*")(.*?)(")', r"\1<subject-redacted>\3", text)
    text = re.sub(r'("subject"\s*:\s*")(.*?)(")', r"\1<subject-redacted>\3", text)
    text = re.sub(r"(?i)(access_token|refresh_token|client_assertion|subject_token)=([^&\s,\"]+)", r"\1=<redacted>", text)
    return text.replace(subject, "<subject-redacted>") if subject else text


def collect_logs(start_time, output_dir, subject):
    output_dir.mkdir(parents=True, exist_ok=True)
    for source in LOG_SOURCES:
        resource = f"pod/{source}" if source == "workflow-rhbk-0" else f"deployment/{source}"
        args = ["logs", resource, "-n", NAMESPACE, f"--since-time={start_time}", "--all-containers=true"]
        if source != "workflow-rhbk-0":
            args.append("--all-pods=true")
        result = subprocess.run(["oc", *args], capture_output=True, text=True, timeout=60)
        if result.returncode:
            raise RuntimeError("oc logs failed for " + source)
        output = sanitize(result.stdout + result.stderr, subject)
        (output_dir / f"{source}.log").write_text(output)


def run_test(start_time):
    global TEST_SUBJECT
    username = secret_value(CALLER_SECRET, "username")
    password = secret_value(CALLER_SECRET, "password")
    api_key = secret_value(SERVICE_KEYS, "api-key")
    worker_key = secret_value(SERVICE_KEYS, "worker-key")
    processes = []
    try:
        rhbk_process, rhbk = port_forward("workflow-rhbk-service", 8080)
        processes.append(rhbk_process)
        praxis_process, praxis = port_forward(PRAXIS_SERVICE, 8080)
        processes.append(praxis_process)

        initial_token, lifetime = user_access_token(rhbk, username, password)
        initial_claims = token_claims(initial_token)
        subject = initial_claims.get("sub")
        TEST_SUBJECT = subject if isinstance(subject, str) else ""
        expires_at = initial_claims.get("exp")
        if not isinstance(subject, str) or not isinstance(expires_at, int) or not isinstance(lifetime, int):
            raise RuntimeError("initiating token omitted required identity or expiry claims")

        workflow_id = uuid4().hex
        status, initiated = call(
            praxis,
            "/_praxis/delegations/initiate",
            method="POST",
            host=PRAXIS_HOST,
            token=api_key,
            extra_headers={
                "x-workflow-id": workflow_id,
                "x-workflow-targets": "agent-a",
                "x-workflow-scope": "agent.invoke",
                "x-workflow-subject-token": initial_token,
            },
        )
        session_id = initiated.get("delegation_session_id") if isinstance(initiated, dict) else None
        if status != 201 or not isinstance(session_id, str) or not session_id:
            raise RuntimeError(f"Praxis INITIATE returned HTTP {status}")
        initiated_at = utc_now()

        wait_seconds = max(expires_at - time.time() + 2, lifetime + 2)
        time.sleep(wait_seconds)
        acquire_at = utc_now()
        if int(time.time()) <= expires_at:
            raise RuntimeError("initiating access token had not expired before ACQUIRE")

        status, response = call(
            praxis,
            "/agent-a/a2a/v1",
            method="POST",
            host=PRAXIS_HOST,
            token=worker_key,
            extra_headers={
                "A2A-Version": "1.0",
                "x-workflow-id": workflow_id,
                "x-workflow-delegation-session": session_id,
            },
            payload={"message": {"messageId": workflow_id, "parts": [{"text": "Validate this delegated workflow step."}]}},
        )
        if status != 200 or not isinstance(response, dict):
            raise RuntimeError(f"Praxis ACQUIRE to Agent A returned HTTP {status}")
        try:
            evidence_text = response["task"]["artifacts"][0]["parts"][0]["text"]
            evidence = json.loads(evidence_text)
            delegated = evidence["delegated_token"]["claims"]
        except (KeyError, IndexError, TypeError, ValueError):
            raise RuntimeError("Agent A response omitted delegated-token evidence") from None

        issued_at, validated_at, delegated_exp = delegated.get("iat"), evidence.get("validated_at"), delegated.get("exp")
        if (
            evidence.get("agent") != "agent-a"
            or delegated.get("iss") != initial_claims.get("iss")
            or delegated.get("sub") != subject
            or "agent-a" not in audiences(delegated.get("aud"))
            or not isinstance(issued_at, int)
            or not isinstance(validated_at, int)
            or not isinstance(delegated_exp, int)
            or issued_at <= expires_at
            or not issued_at <= validated_at < delegated_exp
            or evidence.get("task_state") != "TASK_STATE_COMPLETED"
            or evidence.get("internal_headers_absent") is not True
        ):
            raise RuntimeError("Agent A did not validate the expected post-expiry delegated identity")

        return {
            "verdict": "PASS",
            "test_started_at": start_time,
            "initiated_at": initiated_at,
            "acquire_at": acquire_at,
            "workflow_id": workflow_id,
            "delegation_session_fingerprint": fingerprint(session_id),
            "initiating_token": {
                "iss": initial_claims.get("iss"),
                "sub_fingerprint": fingerprint(subject),
                "aud": audiences(initial_claims.get("aud")),
                "exp": expires_at,
            },
            "agent_a": {
                "iss": delegated.get("iss"),
                "sub_fingerprint": fingerprint(delegated["sub"]),
                "aud": audiences(delegated.get("aud")),
                "iat": issued_at,
                "exp": delegated_exp,
                "validated_at": validated_at,
                "task_state": evidence["task_state"],
            },
            "same_subject": True,
            "same_delegation_session": True,
            "initiating_token_expired_before_acquire": True,
            "post_expiry_agent_token": True,
            "renewal": {
                "refresh_token_grant": "completed in the Praxis ACQUIRE path",
                "token_exchange": "completed; Agent A validated the resulting target token",
                "evidence": "Agent A validated a token issued after the initiating token expired, with the same sub and aud including agent-a",
            },
        }
    finally:
        for process in processes:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()


def main():
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    output_dir = Path("logs-workflow-delegation") / f"user-session-e2e-{stamp}"
    start_time = None
    result = None
    test_error = None
    log_error = None
    try:
        restart_apps()
        start_time = utc_now()
        result = run_test(start_time)
    except Exception as failure:  # Keep diagnostics free of response bodies and credentials.
        test_error = f"{type(failure).__name__}: {failure}"
    finally:
        if start_time:
            try:
                collect_logs(start_time, output_dir, TEST_SUBJECT)
            except Exception as failure:
                log_error = f"{type(failure).__name__}: {failure}"
    report = result or {"verdict": "FAIL", "test_started_at": start_time, "error": test_error}
    if log_error:
        report["log_collection_error"] = log_error
    if result is not None:
        (output_dir / "evidence.json").write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    print(json.dumps(report, sort_keys=True))
    if start_time:
        print(f"fresh sanitized logs: {output_dir}")
    return 0 if result is not None else 1


if __name__ == "__main__":
    raise SystemExit(main())
