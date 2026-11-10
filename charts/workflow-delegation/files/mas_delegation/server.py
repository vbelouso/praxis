"""Praxis lifecycle HTTP boundary; MAS retains all graph orchestration."""

import base64
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict
import hmac
from http.client import HTTPConnection, HTTPException, HTTPResponse, HTTPSConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import re
import socket
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import (
    HTTPHandler,
    HTTPRedirectHandler,
    HTTPSHandler,
    Request,
    build_opener,
)

from .core import (
    AdapterError,
    HttpResponse,
    MasDelegationAdapter,
    TransportError,
    valid_bearer,
)

MAX_BODY = 10 * 1024 * 1024
PUBLIC_ROOT = "/_praxis/mas/runs"
RUN_PATH = re.compile(r"/runs/([a-f0-9]{32})/(agent-[ab])(?P<suffix>/.*)?\Z")
PUBLIC_RUN_PATH = re.compile(
    PUBLIC_ROOT + r"/([a-f0-9]{32})(?:/(submit|cancel|state))?\Z"
)
FORWARD_HEADERS = ("Content-Type", "Accept", "A2A-Version", "Last-Event-ID")
STREAM_CHUNK = 16 * 1024


def pinned_agent_cards():
    """Pin the fixed demo Agents' non-streaming JSON-RPC interface contract."""
    return {
        target: {
            "name": target,
            "description": "Fixed workflow delegation demo Agent",
            "version": "0.1.0",
            "capabilities": {"streaming": False},
            "default_input_modes": ["text/plain"],
            "default_output_modes": ["text/plain", "application/json"],
            "supported_interfaces": [
                {
                    "url": f"http://{target}/a2a/v1",
                    "protocol_binding": "JSONRPC",
                    "protocol_version": "1.0",
                }
            ],
        }
        for target in ("agent-a", "agent-b")
    }


class BoundaryError(Exception):
    def __init__(self, status, code):
        super().__init__(code)
        self.status, self.code = status, code


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class SocketDeadline:
    """Interrupt socket reads at a fixed deadline without closing buffered files."""

    def __init__(self, sock, read_deadline):
        self.deadline = time.monotonic() + read_deadline
        self.deadline_expired = False
        self._deadline_socket = sock
        self._watchdog_lock = threading.Lock()
        self._watchdog_closed = False
        self._watchdog = None
        self._watchdog = threading.Timer(read_deadline, self._expire)
        self._watchdog.daemon = True
        try:
            self._watchdog.start()
        except BaseException:
            self.close()
            raise

    def _expire(self):
        with self._watchdog_lock:
            if not self._watchdog_closed:
                self.deadline_expired = True
                try:
                    # A concurrent file.close can wait on a buffered reader's
                    # lock. Socket shutdown instead interrupts that reader.
                    self._deadline_socket.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def close(self):
        with self._watchdog_lock:
            if self._watchdog_closed:
                return
            self._watchdog_closed = True
            watchdog, self._watchdog = self._watchdog, None
            if watchdog:
                watchdog.cancel()
        if (
            watchdog
            and watchdog.ident is not None
            and watchdog is not threading.current_thread()
        ):
            watchdog.join()


class DeadlineResponse(HTTPResponse):
    """Own the upstream response and its absolute socket-read deadline."""

    def __init__(self, sock, *args, read_deadline, **kwargs):
        self._read_watchdog = None
        super().__init__(sock, *args, **kwargs)
        try:
            self._read_watchdog = SocketDeadline(sock, read_deadline)
        except BaseException:
            super().close()
            raise

    @property
    def deadline(self):
        return self._read_watchdog.deadline

    @property
    def deadline_expired(self):
        return self._read_watchdog.deadline_expired

    def close(self):
        if self._read_watchdog is not None:
            self._read_watchdog.close()
        super().close()


class _DeadlineConnection:
    def __init__(self, *args, read_deadline, **kwargs):
        self._read_deadline = read_deadline
        super().__init__(*args, **kwargs)

    def response_class(self, *args, **kwargs):
        return DeadlineResponse(*args, read_deadline=self._read_deadline, **kwargs)


class DeadlineHTTPConnection(_DeadlineConnection, HTTPConnection):
    pass


class DeadlineHTTPSConnection(_DeadlineConnection, HTTPSConnection):
    pass


class DeadlineHTTPHandler(HTTPHandler):
    def http_open(self, request):
        return self.do_open(
            DeadlineHTTPConnection, request, read_deadline=request.praxis_read_deadline
        )


class DeadlineHTTPSHandler(HTTPSHandler):
    def https_open(self, request):
        return self.do_open(
            DeadlineHTTPSConnection,
            request,
            context=self._context,
            read_deadline=request.praxis_read_deadline,
        )


class StreamingBody:
    """Own one upstream SSE response until completion or downstream abort."""

    def __init__(self, response, release, max_bytes):
        self.response = response
        self.release = release
        self.max_bytes = max_bytes
        self.deadline = response.deadline
        self.closed = False

    def __iter__(self):
        received = 0
        try:
            while True:
                if time.monotonic() >= self.deadline:
                    raise TransportError("upstream_stream_deadline")
                # read1 returns available bytes instead of buffering an event
                # until a large read is satisfied or the upstream completes.
                data = self.response.read1(
                    min(STREAM_CHUNK, self.max_bytes - received + 1)
                )
                if self.response.deadline_expired or time.monotonic() >= self.deadline:
                    raise TransportError("upstream_stream_deadline")
                if not data:
                    return
                received += len(data)
                if received > self.max_bytes:
                    raise TransportError("upstream_response_too_large")
                if time.monotonic() >= self.deadline:
                    raise TransportError("upstream_stream_deadline")
                yield data
        except (URLError, OSError, TimeoutError, ValueError, HTTPException):
            if self.response.deadline_expired:
                raise TransportError("upstream_stream_deadline") from None
            raise TransportError("upstream_unavailable") from None
        finally:
            self.close()

    def close(self):
        if not self.closed:
            self.closed = True
            try:
                self.response.close()
            except (OSError, HTTPException):
                pass
            finally:
                self.release()


def bearer(value):
    if not valid_bearer(value):
        raise BoundaryError(401, "invalid_bearer")
    return value


def bearer_file(path):
    """Reread mounted credentials on every use to support external rotation."""

    def read():
        try:
            value = Path(path).read_text().strip()
        except OSError:
            raise BoundaryError(503, "service_credential_unavailable") from None
        return bearer(value if value.startswith("Bearer ") else "Bearer " + value)

    return read


def owner_from_accepted_bearer(authorization):
    """Read claims only AFTER MAS accepted this exact JWT, never authenticate it."""
    try:
        parts = authorization[7:].split(".")
        if len(parts) != 3:
            raise ValueError
        claims = json.loads(
            base64.urlsafe_b64decode(parts[1] + "=" * (-len(parts[1]) % 4))
        )
        issuer, subject = claims["iss"], claims["sub"]
        if not all(isinstance(value, str) and value for value in (issuer, subject)):
            raise ValueError
        return json.dumps([issuer, subject], separators=(",", ":"))
    except (ValueError, KeyError, TypeError, UnicodeError):
        raise BoundaryError(401, "caller_identity_unavailable") from None


class HttpTransport:
    def __init__(
        self,
        services,
        timeout=20,
        max_streams=16,
        max_stream_bytes=MAX_BODY,
        max_stream_seconds=300,
    ):
        self.services = {}
        for name, address in services.items():
            url = urlsplit(address)
            if (
                url.scheme not in {"http", "https"}
                or not url.hostname
                or url.username
                or url.password
                or url.query
                or url.fragment
            ):
                raise ValueError("invalid_service_address")
            self.services[name] = address.rstrip("/")
        self.timeout = timeout
        self.opener = build_opener(
            NoRedirect(), DeadlineHTTPHandler(), DeadlineHTTPSHandler()
        )
        if max_streams <= 0 or max_stream_bytes <= 0 or max_stream_seconds <= 0:
            raise ValueError("invalid_stream_limit")
        self._stream_slots = threading.BoundedSemaphore(max_streams)
        self._max_stream_bytes = max_stream_bytes
        self._max_stream_seconds = max_stream_seconds

    def raw(self, service, method, path, headers, body=None, stream=False):
        parsed = urlsplit(path)
        if (
            not path.startswith("/")
            or parsed.scheme
            or parsed.netloc
            or path.startswith("//")
        ):
            raise BoundaryError(400, "invalid_upstream_path")
        request = Request(
            self.services[service] + path, data=body, headers=headers, method=method
        )
        request.praxis_read_deadline = (
            self._max_stream_seconds if stream else self.timeout
        )
        owns_slot = False
        try:
            if stream:
                # Bound egress before sending a possibly mutating Agent request.
                # Successful SSE transfers ownership to its StreamingBody.
                if not self._stream_slots.acquire(blocking=False):
                    raise TransportError("upstream_stream_capacity")
                owns_slot = True
            try:
                response = self.opener.open(request, timeout=self.timeout)
            except HTTPError as error:
                response = error
            if not 200 <= response.status < 300:
                with response:
                    # The status already proves rejection. Reading unused error
                    # bodies could turn malformed framing into a lost outcome.
                    return (
                        response.status,
                        b'{"error":"upstream_request_failed"}',
                        "application/json",
                    )
            content_type = response.headers.get("Content-Type", "application/json")
            if "\r" in content_type or "\n" in content_type:
                response.close()
                raise TransportError("upstream_invalid_content_type")
            if (
                stream
                and 200 <= response.status < 300
                and content_type.split(";", 1)[0].strip().lower() == "text/event-stream"
            ):
                result = (
                    response.status,
                    StreamingBody(
                        response,
                        self._stream_slots.release,
                        self._max_stream_bytes,
                    ),
                    content_type,
                )
                owns_slot = False
                return result
            with response:
                data = response.read(MAX_BODY + 1)
                if response.deadline_expired:
                    raise TransportError("upstream_unavailable")
                if len(data) > MAX_BODY:
                    raise TransportError("upstream_response_too_large")
                return (
                    response.status,
                    data,
                    content_type,
                )
        except (URLError, OSError, TimeoutError, ValueError, HTTPException):
            raise TransportError("upstream_unavailable") from None
        finally:
            if owns_slot:
                self._stream_slots.release()

    def request(self, service, method, path, headers, body=None):
        headers = {**headers, "Accept": "application/json"}
        if body is not None:
            headers["Content-Type"] = "application/json"
        status, data, _ = self.raw(
            service,
            method,
            path,
            headers,
            None if body is None else json.dumps(body).encode(),
        )
        if not 200 <= status < 300:
            # Error bodies are never used. Preserve definitive rejection statuses
            # even when a framework returns HTML instead of JSON.
            return HttpResponse(status)
        try:
            return HttpResponse(status, json.loads(data) if data else None)
        except (ValueError, UnicodeError):
            raise TransportError("upstream_invalid_json") from None


class Application:
    def __init__(
        self, mode, transport, worker_authorization, adapter=None, blueprint_id=None
    ):
        if mode not in {"api", "worker"}:
            raise ValueError("invalid_adapter_mode")
        self.mode, self.transport, self.worker_authorization = (
            mode,
            transport,
            worker_authorization,
        )
        self.adapter, self.blueprint_id = adapter, blueprint_id

    def owner(self, authorization):
        authorization = bearer(authorization)
        # MAS require_auth validates signature, configured issuer/audience and expiry.
        response = self.transport.request(
            "mas",
            "GET",
            "/api/sessions/session.user.list",
            {"Authorization": authorization},
        )
        if response.status in {401, 403}:
            raise BoundaryError(response.status, "caller_not_authorized")
        if response.status != 200 or not isinstance(response.body, list):
            raise BoundaryError(503, "caller_validation_unavailable")
        return owner_from_accepted_bearer(authorization)

    def egress(self, method, path, headers, body):
        parsed = urlsplit(path)
        match = RUN_PATH.fullmatch(parsed.path)
        segments = parsed.path[1:].split("/")
        if (
            parsed.scheme
            or parsed.netloc
            or parsed.fragment
            or not match
            or "%" in parsed.path
            or any(part in {".", "..", ""} for part in segments[:-1])
        ):
            raise BoundaryError(404, "route_not_found")
        selected = {key: headers[key] for key in FORWARD_HEADERS if key in headers}
        if self.mode == "worker":
            selected["Authorization"] = self.worker_authorization()
            return self.transport.raw(
                "adapter", method, path, selected, body, stream=True
            )
        supplied = bearer(headers.get("Authorization"))
        if not hmac.compare_digest(supplied, self.worker_authorization()):
            raise BoundaryError(403, "worker_not_authorized")
        context = self.adapter.egress_context(match[1], match[2])
        selected.update(context.headers())
        selected["Authorization"] = self.worker_authorization()
        upstream = "/" + match[2] + (match["suffix"] or "/")
        if parsed.query:
            upstream += "?" + parsed.query
        return self.transport.raw(
            "praxis", method, upstream, selected, body, stream=True
        )

    def public(self, method, path, headers, body):
        if self.mode != "api":
            raise BoundaryError(404, "route_not_found")
        parsed = urlsplit(path)
        match = PUBLIC_RUN_PATH.fullmatch(path)
        if (
            parsed.query
            or parsed.fragment
            or parsed.scheme
            or parsed.netloc
            or (path != PUBLIC_ROOT and not match)
        ):
            raise BoundaryError(404, "route_not_found")
        authorization = bearer(headers.get("Authorization"))
        owner = self.owner(authorization)
        try:
            payload = json.loads(body) if body else {}
        except (ValueError, UnicodeError):
            raise BoundaryError(400, "invalid_json") from None
        if not isinstance(payload, dict):
            raise BoundaryError(400, "invalid_json")
        if path == PUBLIC_ROOT:
            if method != "POST":
                raise BoundaryError(405, "method_not_allowed")
            if payload:
                raise BoundaryError(400, "reserve_requires_empty_body")
            return 201, asdict(self.adapter.reserve(owner, self.blueprint_id))
        run_id, operation = match.groups()
        if method == "GET" and operation is None:
            return 200, asdict(self.adapter.get(run_id, owner))
        if method == "GET" and operation == "state":
            return 200, self.adapter.read_state(run_id, owner)
        if method == "POST" and operation == "submit":
            if set(payload) != {"inputs"} or not isinstance(payload["inputs"], dict):
                raise BoundaryError(400, "invalid_inputs")
            token = headers.get("X-Delegation-Subject-Token", authorization[7:])
            # A distinct bridge token requires an authenticated subject-mapping
            # handoff. The initial ACME profile uses the accepted RHBK bearer.
            if (
                not isinstance(token, str)
                or not token.isascii()
                or not hmac.compare_digest(token, authorization[7:])
            ):
                raise BoundaryError(403, "verified_bridge_handoff_required")
            return 202, asdict(
                self.adapter.start(
                    run_id, owner, authorization, token, payload["inputs"]
                )
            )
        if method == "POST" and operation == "cancel":
            if payload:
                raise BoundaryError(400, "cancel_requires_empty_body")
            return 202, asdict(self.adapter.request_cancel(run_id, owner))
        raise BoundaryError(405, "method_not_allowed")


class Handler(BaseHTTPRequestHandler):
    # StreamRequestHandler applies this before parsing the request line/headers.
    timeout = 30

    def log_message(self, *args):
        # Paths, tokens, upstream bodies and arbitrary exceptions are not logged.
        pass

    def handle_one_request(self):
        self._request_watchdog = SocketDeadline(
            self.connection, getattr(self.server, "request_read_timeout", 30)
        )
        try:
            super().handle_one_request()
        except OSError:
            if not self._request_watchdog.deadline_expired:
                raise
            self.close_connection = True
        finally:
            # Covers parse errors, unsupported methods, idle header timeouts and
            # disconnected clients that never reach the body reader.
            self._request_watchdog.close()

    def read_request_body(self):
        try:
            if (
                self.headers.get("Transfer-Encoding")
                or len(self.headers.get_all("Content-Length", [])) > 1
            ):
                raise BoundaryError(400, "invalid_framing")
            for header in ("Authorization", "X-Delegation-Subject-Token"):
                if len(self.headers.get_all(header, [])) > 1:
                    raise BoundaryError(400, "ambiguous_credentials")
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                raise BoundaryError(400, "invalid_content_length") from None
            if not 0 <= length <= MAX_BODY:
                raise BoundaryError(413, "request_too_large")
            body = self.rfile.read(length)
            if len(body) != length:
                raise BoundaryError(400, "incomplete_body")
        finally:
            # Upstream calls and SSE responses have their own limits. Reading
            # the request must not impose a deadline on their duration.
            self._request_watchdog.close()
        return body

    def handle_request(self):
        try:
            body = self.read_request_body()
            if (
                self._request_watchdog.deadline_expired
                or time.monotonic() >= self._request_watchdog.deadline
            ):
                self.close_connection = True
                return
            if self.path == "/healthz" and self.command == "GET":
                return self.respond(200, b'{"status":"ok"}', "application/json")
            app = self.server.application
            if self.path.startswith("/runs/"):
                status, data, content_type = app.egress(
                    self.command, self.path, self.headers, body
                )
            else:
                status, payload = app.public(
                    self.command, self.path, self.headers, body
                )
                data, content_type = json.dumps(payload).encode(), "application/json"
            self.respond(status, data, content_type)
        except BoundaryError as error:
            self.respond(
                error.status,
                json.dumps({"error": error.code}).encode(),
                "application/json",
            )
        except AdapterError as error:
            payload = {"error": error.code}
            if error.execution_id:
                payload["execution_id"] = error.execution_id
            self.respond(
                404 if error.code == "run_not_found" else 409,
                json.dumps(payload).encode(),
                "application/json",
            )
        except (TransportError, OSError, TimeoutError):
            self.respond(503, b'{"error":"upstream_unavailable"}', "application/json")
        except Exception:
            self.respond(500, b'{"error":"adapter_failure"}', "application/json")

    def respond(self, status, data, content_type):
        if isinstance(data, StreamingBody):
            return self.respond_stream(status, data, content_type)
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError):
            pass
        self.close_connection = True

    def respond_stream(self, status, stream, content_type):
        # Once SSE headers are sent, failures close the stream. Appending a JSON
        # exception or attempting a second HTTP response would corrupt events.
        self.close_connection = True
        try:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.flush()
            for chunk in stream:
                self.wfile.write(chunk)
                self.wfile.flush()
        except (TransportError, OSError, TimeoutError):
            pass
        finally:
            stream.close()

    do_GET = handle_request
    do_POST = handle_request
    do_DELETE = handle_request


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address, application, max_handlers=8, request_read_timeout=30):
        if (
            isinstance(max_handlers, bool)
            or not isinstance(max_handlers, int)
            or max_handlers <= 0
        ):
            raise ValueError("invalid_handler_limit")
        if (
            isinstance(request_read_timeout, bool)
            or not isinstance(request_read_timeout, (int, float))
            or not math.isfinite(request_read_timeout)
            or request_read_timeout <= 0
        ):
            raise ValueError("invalid_request_read_timeout")
        self.request_read_timeout = request_read_timeout
        self._handler_slots = threading.BoundedSemaphore(max_handlers)
        super().__init__(address, Handler)
        self.application = application

    def process_request(self, request, client_address):
        if not self._handler_slots.acquire(blocking=False):
            body = b'{"error":"request_capacity_reached"}'
            try:
                request.settimeout(0.1)
                request.sendall(
                    (
                        "HTTP/1.1 503 Service Unavailable\r\n"
                        "Content-Type: application/json\r\n"
                        f"Content-Length: {len(body)}\r\n"
                        "Cache-Control: no-store\r\nConnection: close\r\n\r\n"
                    ).encode()
                    + body
                )
            except OSError:
                pass
            finally:
                self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self._handler_slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._handler_slots.release()


def observe_pending(adapter, stop, interval):
    """Give independent runs bounded observation slots without starvation."""
    executor = ThreadPoolExecutor(max_workers=8)
    queue, queued, running = deque(), set(), {}
    try:
        while not stop.wait(interval):
            for run_id, future in tuple(running.items()):
                if future.done():
                    try:
                        future.result()
                    except Exception:
                        # Preserve the grant and retry. Never log arbitrary
                        # provider/upstream exceptions or resubmit graph work.
                        pass
                    del running[run_id]
            pending = adapter.pending_runs()
            available = set(pending)
            for run_id in pending:
                if run_id not in queued and run_id not in running:
                    queue.append(run_id)
                    queued.add(run_id)
            while queue and len(running) < 8:
                run_id = queue.popleft()
                queued.remove(run_id)
                if run_id in available:
                    running[run_id] = executor.submit(adapter.observe, run_id)
    finally:
        executor.shutdown(wait=False, cancel_futures=True)


def main():
    mode = os.environ["MAS_DELEGATION_MODE"]
    worker_auth = bearer_file(os.environ["MAS_WORKER_KEY_FILE"])
    worker_auth()
    if mode == "worker":
        transport = HttpTransport({"adapter": os.environ["MAS_ADAPTER_URL"]})
        application = Application(mode, transport, worker_auth)
    elif mode == "api":
        transport = HttpTransport(
            {"mas": os.environ["MAS_URL"], "praxis": os.environ["PRAXIS_URL"]}
        )
        api_auth = bearer_file(os.environ["MAS_API_KEY_FILE"])
        observer_auth = bearer_file(os.environ["MAS_OBSERVER_BEARER_FILE"])
        api_auth()
        observer_auth()
        adapter = MasDelegationAdapter(
            transport,
            api_auth,
            observer_auth,
            os.environ["MAS_WORKER_BASE_URL"],
            agent_node_uids={
                "agent-a": os.environ.get("MAS_AGENT_A_UID", "agent_a"),
                "agent-b": os.environ.get("MAS_AGENT_B_UID", "agent_b"),
            },
            agent_cards=pinned_agent_cards(),
        )
        application = Application(
            mode, transport, worker_auth, adapter, os.environ["MAS_SOURCE_BLUEPRINT_ID"]
        )
    else:
        raise ValueError("invalid_adapter_mode")
    host, port = os.environ["LISTEN_ADDR"].rsplit(":", 1)
    if mode == "worker" and host != "127.0.0.1":
        raise ValueError("worker_relay_must_bind_loopback")
    server = Server((host, int(port)), application)
    stop = threading.Event()
    if mode == "api":
        threading.Thread(
            target=observe_pending, args=(adapter, stop, 2), daemon=True
        ).start()
    try:
        server.serve_forever()
    finally:
        stop.set()
        server.server_close()


if __name__ == "__main__":
    main()
