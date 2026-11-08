#!/usr/bin/env python3
"""Exercise MAS session creation, execution, and NDJSON through Praxis.

Run with:

    python3 scripts/mas-frontdoor-cli-check.py --token-file /path/to/access-token.txt

The token file should contain a raw access token or a token response JSON
object with an ``access_token`` field. The script creates a temporary
blueprint and session, runs the workflow, then attempts to delete both
resources. The token is not printed or written to disk.

Use --blueprint-file to load a native MAS JSON or YAML blueprint instead of
the built-in forwarding check. Inline resource definitions do not require
separate Inventory entries. Fill in the template's model and endpoint values
before running it. MAS receives and stores the blueprint, so keep OAuth
tokens and JWT-SVIDs out of it. --keep-blueprint retains it for later UI use;
the temporary execution session is still deleted.

Use the printed User-Agent to correlate the request in Praxis and MAS logs:

    oc logs deployment/workflow-praxis -n workflow-delegation --since=10m | rg 'praxis-mas-cli-'
    oc logs deployment/workflow-mas-api -n workflow-delegation --since=10m | rg 'praxis-mas-cli-'
"""

import argparse
import json
import threading
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

BASE_URL = (
    "https://workflow-mas-workflow-delegation.apps.cn-ai-lab.2vn8.p1.openshiftapps.com/api"
)
TOKEN = ""
USER_AGENT = "praxis-mas-cli-" + time.strftime("%Y%m%d%H%M%S", time.gmtime())


def call(method, path, payload=None, accept="application/json", timeout=30):
    headers = {
        "Accept": accept,
        "Authorization": "Bearer " + TOKEN,
        "User-Agent": USER_AGENT,
    }
    body = None
    if payload is not None:
        headers["Content-Type"] = "application/json"
        body = json.dumps(payload).encode("utf-8")

    request = Request(BASE_URL + path, data=body, headers=headers, method=method)
    try:
        with urlopen(request, timeout=timeout) as response:
            return response.status, response.headers, response.read()
    except HTTPError as error:
        raise RuntimeError(f"{method} {path}: HTTP {error.code}") from None


def read_events(session_id, stream, connected, heartbeat, app_event, stop, response_box):
    path = "/sessions/session.subscribe?" + urlencode({"sessionId": session_id})
    request = Request(
        BASE_URL + path,
        headers={
            "Accept": "application/x-ndjson",
            "Authorization": "Bearer " + TOKEN,
            "User-Agent": USER_AGENT,
        },
        method="GET",
    )
    try:
        response = urlopen(request, timeout=30)
        response_box["response"] = response
        stream["status"] = response.status
        stream["content_type"] = response.headers.get("Content-Type", "")
        connected.set()
        for line in response:
            if stop.is_set():
                break
            event = json.loads(line)
            if event.get("type") == "heartbeat":
                heartbeat.set()
            else:
                app_event.set()
    except HTTPError as error:
        stream["status"] = error.code
        stream["error"] = f"HTTP {error.code}"
        connected.set()
    except Exception as error:
        if not stop.is_set():
            stream["error"] = type(error).__name__
        connected.set()


def main():
    global TOKEN, BASE_URL

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--token-file",
        required=True,
        help="file containing the access token; its contents are never displayed",
    )
    parser.add_argument(
        "--blueprint-file",
        type=Path,
        help="native MAS JSON/YAML blueprint; defaults to the built-in forwarding check",
    )
    parser.add_argument(
        "--blueprint-id",
        help="update this existing MAS blueprint instead of creating a new one",
    )
    parser.add_argument(
        "--delete-blueprint-id",
        help="delete this MAS blueprint and exit",
    )
    parser.add_argument("--base-url", default=BASE_URL, help="MAS API URL through Praxis")
    parser.add_argument(
        "--question",
        default="Confirm this request passed through Praxis.",
        help="question submitted to the workflow",
    )
    parser.add_argument(
        "--timeout", type=int, default=120, help="workflow completion timeout in seconds"
    )
    parser.add_argument(
        "--keep-blueprint", action="store_true", help="retain the saved blueprint for UI use"
    )
    parser.add_argument(
        "--upload-only",
        action="store_true",
        help="save or update the supplied blueprint, then exit without creating a session",
    )
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    if args.upload_only and not args.blueprint_file:
        parser.error("--upload-only requires --blueprint-file")
    if args.blueprint_id and not args.blueprint_file:
        parser.error("--blueprint-id requires --blueprint-file")
    if args.delete_blueprint_id and (
        args.blueprint_file or args.blueprint_id or args.upload_only or args.keep_blueprint
    ):
        parser.error("--delete-blueprint-id cannot be combined with blueprint upload options")

    BASE_URL = args.base_url.rstrip("/")
    token_path = Path(args.token_file).expanduser()
    try:
        token_content = token_path.read_text(encoding="utf-8").strip()
    except OSError:
        raise SystemExit(f"Cannot read token file: {token_path}") from None

    try:
        token_document = json.loads(token_content)
    except json.JSONDecodeError:
        token_document = None
    if isinstance(token_document, dict):
        value = token_document.get("access_token")
        TOKEN = value.strip() if isinstance(value, str) else ""
    else:
        TOKEN = token_content
    if TOKEN.lower().startswith("bearer "):
        TOKEN = TOKEN[7:].strip()
    if not TOKEN:
        raise SystemExit("Token file is empty or has no access_token value.")

    if args.delete_blueprint_id:
        call(
            "DELETE",
            "/blueprints/remove.blueprint?"
            + urlencode({"blueprintId": args.delete_blueprint_id}),
        )
        print(f"blueprint_deleted={args.delete_blueprint_id}")
        return

    blueprint_id = None
    session_id = None
    response_box = {}
    stop = threading.Event()
    connected = threading.Event()
    heartbeat = threading.Event()
    app_event = threading.Event()
    stream = {"status": None, "content_type": "", "error": None}
    thread = None

    try:
        blueprint = {
            "name": "Praxis CLI front-door check",
            "description": "Temporary API forwarding check.",
            "nodes": [
                {
                    "rid": "test_question",
                    "name": "Test question",
                    "type": "user_question_node",
                    "config": {"type": "user_question_node"},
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
                {
                    "uid": "test_final_answer_step",
                    "after": "test_question_step",
                    "node": "test_final_answer",
                },
            ],
        }

        blueprint_raw = json.dumps(blueprint)
        if args.blueprint_file:
            try:
                blueprint_raw = args.blueprint_file.expanduser().read_text(encoding="utf-8")
            except OSError:
                raise RuntimeError("Cannot read blueprint file") from None
            if not blueprint_raw.strip():
                raise RuntimeError("Blueprint file is empty")

        if args.blueprint_id:
            status, _, raw = call(
                "PUT",
                "/blueprints/blueprint.update",
                {"blueprintId": args.blueprint_id, "blueprintRaw": blueprint_raw},
            )
            if status != 200:
                raise RuntimeError(f"Blueprint update returned HTTP {status}")
            blueprint_id = args.blueprint_id
        else:
            status, _, raw = call(
                "POST",
                "/blueprints/blueprint.save",
                {"blueprintRaw": blueprint_raw},
            )
            if status != 201:
                raise RuntimeError(f"Blueprint save returned HTTP {status}")
            blueprint_id = json.loads(raw)["blueprint_id"]
        print(f"blueprint_id={blueprint_id}", flush=True)
        if args.upload_only:
            print("blueprint_updated=true" if args.blueprint_id else "blueprint_uploaded=true")
            return

        status, _, raw = call(
            "POST",
            "/sessions/user.session.create",
            {"blueprintId": blueprint_id, "metadata": {}},
        )
        if status != 200:
            raise RuntimeError(f"Session create returned HTTP {status}")
        session_id = json.loads(raw)

        thread = threading.Thread(
            target=read_events,
            args=(session_id, stream, connected, heartbeat, app_event, stop, response_box),
            daemon=True,
        )
        thread.start()
        if not connected.wait(15) or stream["status"] != 200:
            raise RuntimeError(f"Event subscription failed: {stream['error'] or stream['status']}")
        if "application/x-ndjson" not in stream["content_type"]:
            raise RuntimeError(f"Unexpected event content type: {stream['content_type']}")
        if not heartbeat.wait(20):
            raise RuntimeError("No NDJSON heartbeat received")

        status, _, raw = call(
            "POST",
            "/sessions/user.session.submit",
            {
                "sessionId": session_id,
                "inputs": {"question": args.question},
                "scope": "public",
            },
        )
        if status != 202:
            raise RuntimeError(f"Session submit returned HTTP {status}")
        workflow_id = json.loads(raw)["workflowId"]

        deadline = time.monotonic() + args.timeout
        state = None
        while time.monotonic() < deadline:
            _, _, raw = call(
                "GET",
                "/sessions/session.status.get?"
                + urlencode({"sessionId": session_id}),
            )
            state = json.loads(raw)
            if state == "COMPLETED":
                break
            if state in ("FAILED", "CANCELLED"):
                raise RuntimeError(f"Workflow ended with {state}")
            time.sleep(2)

        if state != "COMPLETED":
            raise RuntimeError(f"Timed out; final state was {state}")
        if not app_event.wait(15):
            raise RuntimeError("No application event received on the NDJSON stream")

        print(f"user_agent={USER_AGENT}")
        print(f"session_id={session_id}")
        print(f"workflow_id={workflow_id}")
        print(f"submit_http=202 state={state} ndjson=received")
    finally:
        stop.set()
        if "response" in response_box:
            response_box["response"].close()
        if thread:
            thread.join(timeout=5)
        if session_id:
            try:
                call(
                    "DELETE",
                    "/sessions/session.delete?" + urlencode({"sessionId": session_id}),
                )
            except Exception:
                pass
        if blueprint_id and not args.keep_blueprint and not args.upload_only and not args.blueprint_id:
            try:
                call(
                    "DELETE",
                    "/blueprints/remove.blueprint?"
                    + urlencode({"blueprintId": blueprint_id}),
                )
            except Exception:
                pass


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        raise SystemExit(str(error)) from None
