#!/usr/bin/env python3
"""Check ACME service-account admission to the existing RHBK renewable flow.

This opt-in live probe creates two temporary identity pods using existing ACME
and Praxis service accounts. It leaves MAS, existing realm settings, and application
workloads unchanged. Run with oc access and PyJWT[crypto] installed locally.
No token is logged or written to disk. Evidence contains selected verified
claims and fixed error classifications. A failed renewable exchange exits 1.
The default mode checks admission only. --isolated-realm additionally tests
rotation, delayed acquisition, and temporary Agents with the isolated issuer;
it does not establish current-deployment or composed MAS acceptance.
"""

import base64
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from uuid import uuid4


ACCESS = "urn:ietf:params:oauth:token-type:access_token"
REFRESH = "urn:ietf:params:oauth:token-type:refresh_token"
EXCHANGE = "urn:ietf:params:oauth:grant-type:token-exchange"
ASSERTION_TYPE = "urn:ietf:params:oauth:client-assertion-type:jwt-spiffe"
OWNERSHIP_MARKER = "praxis-renewal-probe"


class ProbeFailure(Exception):
    pass


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Keep credentials at the configured endpoint, including on same-origin hops."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        fp.close()
        raise ProbeFailure("Credential-bearing HTTP redirects are forbidden")


AGENT_REQUEST_WORKER = r"""
import json,sys,urllib.request
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        fp.close()
        raise RuntimeError('Agent HTTP redirects are forbidden')
data=json.load(sys.stdin)
request=urllib.request.Request(data['url'],data=json.dumps(data['body']).encode(),headers=data['headers'])
opener=urllib.request.build_opener(NoRedirect())
with opener.open(request,timeout=25) as response:
    print(response.read().decode())
"""


WORKER = r"""
import json,sys,grpc
from google.protobuf import descriptor_pb2,descriptor_pool,message_factory
schema=descriptor_pb2.FileDescriptorProto(name='jwt_probe.proto',syntax='proto3')
for name,fields in [('Request', [('audience',1,9,3,None),('spiffe_id',2,9,1,None)]),('Svid',[('spiffe_id',1,9,1,None),('svid',2,9,1,None)]),('Response',[('svids',1,11,3,'.Svid')])]:
    message=schema.message_type.add(name=name)
    for field_name,number,kind,label,type_name in fields:
        field=message.field.add(name=field_name,number=number,type=kind,label=label)
        if type_name: field.type_name=type_name
pool=descriptor_pool.DescriptorPool(); pool.Add(schema)
Request=message_factory.GetMessageClass(pool.FindMessageTypeByName('Request'))
Response=message_factory.GetMessageClass(pool.FindMessageTypeByName('Response'))
options=json.load(sys.stdin)
with grpc.insecure_channel('unix:/run/spire/sockets/spire-agent.sock') as channel:
    call=channel.unary_unary('/SpiffeWorkloadAPI/FetchJWTSVID',request_serializer=Request.SerializeToString,response_deserializer=Response.FromString)
    response=call(Request(audience=[options['audience']],spiffe_id=options['spiffe_id']),metadata=(('workload.spiffe.io','true'),),timeout=15)
    assert len(response.svids)==1
    assert response.svids[0].spiffe_id==options['spiffe_id']
    print(json.dumps({'svid':response.svids[0].svid}))
"""


def oauth_error_evidence(body):
    """Emit a fixed error classification, never reflected OAuth response text."""
    if not isinstance(body, dict):
        body = {}
    code = body.get("error")
    known = {
        "invalid_request",
        "invalid_client",
        "invalid_grant",
        "unauthorized_client",
        "invalid_scope",
        "unsupported_grant_type",
        "access_denied",
    }
    reason = "unclassified"
    if (
        body.get("error_description")
        == "Refresh token not valid as requested_token_type because creating a new session is needed"
    ):
        reason = "subject_token_requires_new_session"
    elif body.get("error_description") == "requested_token_type unsupported":
        reason = "requested_token_type_unsupported"
    return {
        "oauth_error": code
        if isinstance(code, str) and code in known
        else "unrecognized",
        "reason": reason,
    }


def isolated_realm_configuration(
    name,
    requester,
    acme,
    providers,
    scopes,
    *,
    revoke_refresh_token=True,
    refresh_token_max_reuse=0,
):
    def clean_client(source):
        allowed = {
            "clientId",
            "enabled",
            "protocol",
            "publicClient",
            "clientAuthenticatorType",
            "serviceAccountsEnabled",
            "standardFlowEnabled",
            "directAccessGrantsEnabled",
            "fullScopeAllowed",
            "defaultClientScopes",
            "optionalClientScopes",
            "protocolMappers",
            "attributes",
        }
        value = json.loads(
            json.dumps({key: value for key, value in source.items() if key in allowed})
        )
        for mapper in value.get("protocolMappers", []):
            mapper.pop("id", None)
        return value

    requester, acme = clean_client(requester), clean_client(acme)
    requester.setdefault("attributes", {}).update(
        {
            "standard.token.exchange.enabled": "true",
            "standard.token.exchange.enableRefreshRequestedTokenType": "SAME_SESSION",
        }
    )
    acme.setdefault("attributes", {}).update(
        {"client_credentials.use_refresh_token": "true", "access.token.lifespan": "30"}
    )
    clean_scopes = []
    for scope in scopes:
        if scope.get("name") != "agent.invoke":
            continue
        clean = {
            key: value
            for key, value in scope.items()
            if key
            in {"name", "description", "protocol", "attributes", "protocolMappers"}
        }
        clean = json.loads(json.dumps(clean))
        for mapper in clean.get("protocolMappers", []):
            mapper.pop("id", None)
        clean_scopes.append(clean)
    clean_providers = json.loads(
        json.dumps(
            [
                {
                    key: value
                    for key, value in provider.items()
                    if key in {"alias", "providerId", "enabled", "config"}
                }
                for provider in providers
                if provider.get("alias") == "spiffe"
            ]
        )
    )
    if len(clean_providers) != 1:
        raise ProbeFailure("Source realm lacks the expected SPIFFE provider")
    return {
        "realm": name,
        "enabled": True,
        "sslRequired": "all",
        "attributes": {"CreateDefaultClientScopes": "true"},
        "revokeRefreshToken": revoke_refresh_token,
        "refreshTokenMaxReuse": refresh_token_max_reuse,
        "accessTokenLifespan": 45,
        "ssoSessionIdleTimeout": 300,
        "ssoSessionMaxLifespan": 600,
        "identityProviders": clean_providers,
        "clientScopes": clean_scopes,
        "clients": [
            requester,
            acme,
            *[
                {
                    "clientId": target,
                    "enabled": True,
                    "protocol": "openid-connect",
                    "publicClient": True,
                    "standardFlowEnabled": False,
                    "directAccessGrantsEnabled": False,
                    "serviceAccountsEnabled": False,
                }
                for target in ("agent-a", "agent-b")
            ],
        ],
    }


class Probe:
    def __init__(self, args):
        self.args = args
        self.opener = urllib.request.build_opener(NoRedirect())
        self.issuer = args.issuer.rstrip("/")
        self.probe_id = uuid4().hex
        self.suffix = self.probe_id[:8]
        self.created = []
        self.temporary_realm = None
        self.admin_token = None
        self.renewable_cleanup = None
        self.rotation_enforced = True
        self.server_base = self.issuer.rpartition("/realms/")[0]
        self.evidence = {
            "experiment": "SPIKE-04",
            "started_at": int(time.time()),
            "source_issuer": self.issuer,
            "namespace": args.namespace,
            "isolated_realm": args.isolated_realm,
            "events": [],
            "temporary_pods": [],
            "passed": False,
        }

    @property
    def token_url(self):
        return self.issuer + "/protocol/openid-connect/token"

    def oc(self, *args, input=None, timeout=40):
        result = subprocess.run(
            ["oc", *args, "-n", self.args.namespace, "--request-timeout=20s"],
            input=input,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if result.returncode:
            raise ProbeFailure("Cluster command failed: " + args[0])
        return result.stdout

    def event(self, name, **fields):
        record = {"step": name, "at": int(time.time()), **fields}
        self.evidence["events"].append(record)
        print(json.dumps(record), flush=True)

    def identity_pod(self, role):
        name = "praxis-renewal-" + role + "-" + self.suffix
        service_account = self.args.release + "-" + role
        startup = "import subprocess,sys,time; subprocess.check_call([sys.executable,'-m','pip','install','--target','/tmp/probe-deps','grpcio==1.84.0','protobuf==6.33.6']); print('PROBE_READY',flush=True); time.sleep(850)"
        manifest = {
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": name,
                "labels": {
                    "app.kubernetes.io/instance": self.args.release,
                    "praxis-test": "renewal-" + self.suffix,
                    OWNERSHIP_MARKER: self.probe_id,
                },
            },
            "spec": {
                "serviceAccountName": service_account,
                "automountServiceAccountToken": False,
                "restartPolicy": "Never",
                "terminationGracePeriodSeconds": 1,
                "activeDeadlineSeconds": 900,
                "securityContext": {"seccompProfile": {"type": "RuntimeDefault"}},
                "containers": [
                    {
                        "name": "probe",
                        "image": "registry.access.redhat.com/ubi9/python-312@sha256:03eb6c797d3023bfa218aea6c5a1db130e2d1766ef9a1f082d5285b88aaa25f7",
                        "command": ["python3", "-u", "-c", startup],
                        "env": [{"name": "PYTHONPATH", "value": "/tmp/probe-deps"}],
                        "securityContext": {
                            "allowPrivilegeEscalation": False,
                            "capabilities": {"drop": ["ALL"]},
                        },
                        "resources": {
                            "requests": {"cpu": "50m", "memory": "96Mi"},
                            "limits": {"cpu": "500m", "memory": "256Mi"},
                        },
                        "volumeMounts": [
                            {
                                "name": "spiffe",
                                "mountPath": "/run/spire/sockets",
                                "readOnly": True,
                            }
                        ],
                    }
                ],
                "volumes": [
                    {
                        "name": "spiffe",
                        "csi": {"driver": "csi.spiffe.io", "readOnly": True},
                    }
                ],
            },
        }
        self.created.append(name)
        self.evidence["temporary_pods"].append(name)
        self.oc("create", "-f", "-", input=json.dumps(manifest))
        deadline = time.monotonic() + 240
        while time.monotonic() < deadline:
            pod = json.loads(self.oc("get", "pod", name, "-o", "json"))
            phase = pod.get("status", {}).get("phase")
            if phase in ("Failed", "Succeeded"):
                self.event("probe_startup_failed", role=role, phase=phase)
                raise ProbeFailure("Temporary probe pod terminated before testing")
            if phase == "Running":
                log = self.oc("logs", name)
                if "PROBE_READY" in log:
                    self.event(
                        "probe_ready",
                        role=role,
                        pod=name,
                        image_ids=[
                            c.get("imageID")
                            for c in pod.get("status", {}).get("containerStatuses", [])
                        ],
                    )
                    return (
                        name,
                        f"spiffe://{self.args.trust_domain}/ns/{self.args.namespace}/sa/{service_account}",
                    )
            time.sleep(2)
        raise ProbeFailure("Temporary probe pod startup timed out")

    def assertion(self, identity, audience=None):
        name, spiffe_id = identity
        result = subprocess.run(
            [
                "oc",
                "exec",
                "-i",
                name,
                "-n",
                self.args.namespace,
                "--request-timeout=20s",
                "--",
                "python3",
                "-c",
                WORKER,
            ],
            input=json.dumps(
                {"audience": audience or self.issuer, "spiffe_id": spiffe_id}
            ),
            capture_output=True,
            text=True,
            timeout=40,
        )
        if result.returncode:
            raise ProbeFailure("JWT-SVID request failed for temporary identity pod")
        return json.loads(result.stdout)["svid"]

    def form(self, step, identity, fields, endpoint=None, allow_error=False):
        fields = {
            **fields,
            "client_assertion_type": ASSERTION_TYPE,
            "client_assertion": self.assertion(identity),
        }
        request = urllib.request.Request(
            endpoint or self.token_url,
            data=urllib.parse.urlencode(fields).encode(),
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        try:
            with self.opener.open(request, timeout=25) as response:
                body = json.load(response)
                self.event(
                    step,
                    http_status=response.status,
                    refresh_token_returned=bool(body.get("refresh_token")),
                    expires_in=body.get("expires_in")
                    if type(body.get("expires_in")) is int
                    else None,
                )
                return body
        except urllib.error.HTTPError as error:
            body = json.load(error)
            self.event(step, http_status=error.code, **oauth_error_evidence(body))
            if allow_error:
                return {"http_status": error.code, **oauth_error_evidence(body)}
            raise ProbeFailure(step + " rejected by RHBK") from None

    def verified(self, token, audience):
        import jwt

        key = jwt.PyJWKClient(
            self.issuer + "/protocol/openid-connect/certs"
        ).get_signing_key_from_jwt(token)
        claims = jwt.decode(
            token,
            key.key,
            algorithms=["RS256"],
            issuer=self.issuer,
            audience=audience,
            options={"require": ["iss", "sub", "aud", "iat", "exp"]},
        )
        return {
            k: claims[k]
            for k in ("iss", "sub", "aud", "iat", "exp", "scope", "azp")
            if k in claims
        }

    def admin_login(self):
        secret = json.loads(
            self.oc("get", "secret", self.args.admin_secret, "-o", "json")
        )["data"]
        fields = {
            name: base64.b64decode(secret[name]).decode()
            for name in ("username", "password")
        }
        request = urllib.request.Request(
            self.server_base + "/realms/master/protocol/openid-connect/token",
            data=urllib.parse.urlencode(
                {"grant_type": "password", "client_id": "admin-cli", **fields}
            ).encode(),
        )
        with self.opener.open(request, timeout=25) as response:
            self.admin_token = json.load(response)["access_token"]

    def admin(self, method, path, body=None, *, missing_ok=False):
        request = urllib.request.Request(
            self.server_base + "/admin/realms" + path,
            method=method,
            data=None if body is None else json.dumps(body).encode(),
            headers={
                "Authorization": "Bearer " + self.admin_token,
                "Content-Type": "application/json",
            },
        )
        try:
            with self.opener.open(request, timeout=25) as response:
                return (
                    json.load(response)
                    if response.status != 204
                    and response.headers.get("Content-Length") != "0"
                    and method != "POST"
                    else None
                )
        except urllib.error.HTTPError as error:
            if missing_ok and error.code == 404:
                error.close()
                return None
            try:
                body = json.load(error)
            except (ValueError, UnicodeError):
                body = {}
            message = str(body.get("errorMessage", "")).lower()
            categories = [
                value
                for value in (
                    "already exists",
                    "not found",
                    "client scope",
                    "protocol mapper",
                    "unrecognized",
                    "invalid",
                    "unknown",
                )
                if value in message
            ]
            self.event(
                "admin_request_rejected",
                method=method,
                path=path,
                http_status=error.code,
                categories=categories,
            )
            raise ProbeFailure(
                "Temporary realm administrative request failed"
            ) from None

    def isolate_realm(self):
        self.admin_login()
        source_name = self.issuer.rpartition("/realms/")[2]
        prefix = "/" + urllib.parse.quote(source_name, safe="")
        requester = self.admin(
            "GET",
            prefix
            + "/clients?"
            + urllib.parse.urlencode({"clientId": self.args.requester_client_id}),
        )[0]
        acme = self.admin("GET", prefix + "/clients?clientId=acme-agent-workload")[0]
        source_realm = self.admin("GET", prefix)
        self.source_policy = {
            "revokeRefreshToken": source_realm.get("revokeRefreshToken"),
            "acme_client_credentials_use_refresh_token": acme.get("attributes", {}).get(
                "client_credentials.use_refresh_token"
            ),
            "requester_refresh_requested_type": requester.get("attributes", {}).get(
                "standard.token.exchange.enableRefreshRequestedTokenType"
            ),
        }
        providers = self.admin("GET", prefix + "/identity-provider/instances")
        scopes = self.admin("GET", prefix + "/client-scopes")
        name = "praxis-renewal-" + self.suffix
        preserve_rotation = self.args.preserve_source_rotation
        realm = isolated_realm_configuration(
            name,
            requester,
            acme,
            providers,
            scopes,
            revoke_refresh_token=source_realm.get("revokeRefreshToken", False)
            if preserve_rotation
            else True,
            refresh_token_max_reuse=source_realm.get("refreshTokenMaxReuse", 0)
            if preserve_rotation
            else 0,
        )
        self.rotation_enforced = realm["revokeRefreshToken"]
        realm["attributes"][OWNERSHIP_MARKER] = self.probe_id
        # Creation can commit even when its response is lost. Cleanup must know
        # the intended name and verify the marker before deleting anything.
        self.temporary_realm = name
        self.admin("POST", "", realm)
        self.issuer = self.server_base + "/realms/" + name
        self.event(
            "isolated_realm_created",
            realm=name,
            source_policy=self.source_policy,
            test_policy={
                "revokeRefreshToken": realm["revokeRefreshToken"],
                "refreshTokenMaxReuse": realm["refreshTokenMaxReuse"],
                "acme_client_credentials_use_refresh_token": "true",
                "acme_access_token_lifespan_seconds": 30,
                "requester_refresh_requested_type": "SAME_SESSION",
            },
        )

    def agent_pod(self, target):
        deployment = json.loads(
            self.oc("get", "deployment", self.args.release + "-" + target, "-o", "json")
        )
        spec = deployment["spec"]["template"]["spec"]
        # Avoid selectors of the existing Agent Services and Deployments.
        name = "praxis-renewal-" + target + "-" + self.suffix
        spec.pop("nodeName", None)
        spec["restartPolicy"] = "Never"
        spec["terminationGracePeriodSeconds"] = 1
        spec["activeDeadlineSeconds"] = 600
        spec["automountServiceAccountToken"] = False
        container = spec["containers"][0]
        prefix = target.upper().replace("-", "_")
        overrides = {
            "E2E_CAPTURE_TOKENS": "false",
            prefix + "_OAUTH_ISSUER": self.issuer,
            prefix + "_JWKS_URL": self.issuer + "/protocol/openid-connect/certs",
        }
        container["env"] = [
            entry
            for entry in container.get("env", [])
            if entry["name"] not in overrides
        ] + [{"name": key, "value": value} for key, value in overrides.items()]
        manifest = {
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": name,
                "labels": {
                    "app.kubernetes.io/instance": self.args.release,
                    "praxis-test": "renewal-" + self.suffix,
                    OWNERSHIP_MARKER: self.probe_id,
                },
            },
            "spec": spec,
        }
        self.created.append(name)
        self.evidence["temporary_pods"].append(name)
        self.oc("create", "-f", "-", input=json.dumps(manifest))
        self.oc(
            "wait",
            "pod/" + name,
            "--for=condition=Ready",
            "--timeout=120s",
            timeout=140,
        )
        pod = json.loads(self.oc("get", "pod", name, "-o", "json"))
        self.event(
            "isolated_agent_ready",
            target=target,
            pod=name,
            image_ids=[
                c.get("imageID") for c in pod["status"].get("containerStatuses", [])
            ],
        )
        return pod["status"]["podIP"]

    def agent_call(self, identity, target, address, token, expected_claims):
        # Tokens cross only captured stdin/stdout, never CLI arguments or pod logs.
        payload = {
            "url": "http://" + address + ":8080/message:send",
            "headers": {
                "Authorization": "Bearer " + token,
                "x-spiffe-jwt-svid": self.assertion(identity, target),
                "Content-Type": "application/json",
                "A2A-Version": "1.0",
            },
            "body": {
                "message": {
                    "messageId": str(uuid4()),
                    "parts": [{"text": "SPIKE-04 isolated credential validation"}],
                }
            },
        }
        result = subprocess.run(
            [
                "oc",
                "exec",
                "-i",
                identity[0],
                "-n",
                self.args.namespace,
                "--request-timeout=20s",
                "--",
                "python3",
                "-c",
                AGENT_REQUEST_WORKER,
            ],
            input=json.dumps(payload),
            capture_output=True,
            text=True,
            timeout=40,
        )
        if result.returncode:
            raise ProbeFailure("Isolated Agent request failed")
        response = json.loads(result.stdout)
        task = response["task"]
        if task["status"]["state"] != "TASK_STATE_COMPLETED":
            raise ProbeFailure("Isolated Agent did not complete")
        returned = json.loads(task["artifacts"][0]["parts"][0]["text"])
        if (
            returned["subject"] != expected_claims["sub"]
            or returned["audience"] != target
            or not returned["internal_headers_absent"]
        ):
            raise ProbeFailure("Isolated Agent validation evidence mismatch")
        claims = returned["delegated_token"]["claims"]
        for field in ("iss", "sub", "aud", "iat", "exp", "scope"):
            if claims.get(field) != expected_claims.get(field):
                raise ProbeFailure("Isolated Agent verified a different token")
        self.event(
            "agent_validated",
            target=target,
            state=task["status"]["state"],
            caller_spiffe_id=returned["caller_spiffe_id"],
            internal_headers_absent=True,
            claims={
                key: claims[key] for key in ("iss", "sub", "aud", "iat", "exp", "scope")
            },
        )

    def run(self):
        if self.args.isolated_realm:
            self.isolate_realm()
        acme = self.identity_pod("acme-agent")
        praxis = self.identity_pod("praxis")
        agents = (
            {target: self.agent_pod(target) for target in ("agent-a", "agent-b")}
            if self.args.isolated_realm
            else {}
        )
        original = self.form(
            "acme_client_credentials", acme, {"grant_type": "client_credentials"}
        )
        if not self.args.isolated_realm and original.get("refresh_token"):
            self.renewable_cleanup = (acme, original["refresh_token"])
        initial = self.verified(original["access_token"], self.args.requester_client_id)
        self.event("initial_token_verified", claims=initial)
        inspected = self.form(
            "initiating_token_introspection",
            praxis,
            {"token": original["access_token"]},
            self.token_url + "/introspect",
        )
        if not inspected.get("active") or inspected.get("sub") != initial["sub"]:
            raise ProbeFailure("Initiating token subject/introspection mismatch")
        renewable = self.form(
            "establish_renewable",
            praxis,
            {
                "grant_type": EXCHANGE,
                "subject_token": original["access_token"],
                "subject_token_type": ACCESS,
                "requested_token_type": REFRESH,
                "audience": self.args.requester_client_id,
            },
        )
        if not renewable.get("refresh_token"):
            raise ProbeFailure("Renewable exchange did not return a refresh token")
        if not self.args.isolated_realm:
            # Admission is not the full SPIKE-04 acceptance result.
            self.renewable_cleanup = (praxis, renewable["refresh_token"])
            self.evidence["coverage"] = "renewable_admission_only"
            return
        current = renewable["refresh_token"]
        stale = current
        del original, renewable
        for target in ("agent-a", "agent-b"):
            if target == "agent-b":
                while time.time() <= initial["exp"] + 1:
                    remaining = max(0, int(initial["exp"] + 2 - time.time()))
                    self.event("waiting_for_initial_token_expiry", seconds=remaining)
                    time.sleep(min(remaining or 1, 15))
            fresh = self.form(
                "refresh_for_" + target,
                praxis,
                {"grant_type": "refresh_token", "refresh_token": current},
            )
            replacement = fresh.get("refresh_token")
            if self.rotation_enforced and (not replacement or replacement == current):
                raise ProbeFailure(
                    "Configured rotation did not replace the refresh token"
                )
            self.event(
                "refresh_rotation",
                target=target,
                replacement_returned=bool(replacement),
                value_changed=bool(replacement and replacement != current),
            )
            # RFC 6749 section 6: discard the old refresh token and replace it.
            current = replacement or current
            issued = self.form(
                "exchange_for_" + target,
                praxis,
                {
                    "grant_type": EXCHANGE,
                    "subject_token": fresh["access_token"],
                    "subject_token_type": ACCESS,
                    "requested_token_type": ACCESS,
                    "audience": target,
                },
            )
            claims = self.verified(issued["access_token"], target)
            if (
                claims["sub"] != initial["sub"]
                or "agent.invoke" not in claims.get("scope", "").split()
            ):
                raise ProbeFailure("Target token subject or scope mismatch")
            if target == "agent-b" and claims["iat"] <= initial["exp"]:
                raise ProbeFailure(
                    "Second target was acquired before initiating token expiry"
                )
            self.event(
                "target_token_verified",
                target=target,
                claims=claims,
                initial_token_exp=initial["exp"],
            )
            self.agent_call(
                praxis, target, agents[target], issued["access_token"], claims
            )
        if self.rotation_enforced:
            replay = self.form(
                "consumed_refresh_token_replay",
                praxis,
                {"grant_type": "refresh_token", "refresh_token": stale},
                allow_error=True,
            )
            if (
                replay.get("http_status") != 400
                or replay.get("oauth_error") != "invalid_grant"
            ):
                raise ProbeFailure("Consumed refresh token was not rejected")
        self.evidence["coverage"] = "isolated_realm_renewal_and_agent_validation"
        self.evidence["rotation_enforced"] = self.rotation_enforced

    def cleanup(self):
        cleanup = self.evidence["cleanup"] = {}
        if self.renewable_cleanup:
            identity, token = self.renewable_cleanup
            try:
                request = urllib.request.Request(
                    self.issuer + "/protocol/openid-connect/logout",
                    data=urllib.parse.urlencode(
                        {
                            "refresh_token": token,
                            "client_assertion_type": ASSERTION_TYPE,
                            "client_assertion": self.assertion(identity),
                        }
                    ).encode(),
                    headers={"Content-Type": "application/x-www-form-urlencoded"},
                )
                with self.opener.open(request, timeout=25) as response:
                    if response.status != 204:
                        raise ProbeFailure("Test grant logout failed")
                cleanup["test_grant"] = "logged_out"
            except Exception:
                cleanup["test_grant"] = "logout_failed"
                self.evidence["passed"] = False
        if self.temporary_realm:
            try:
                self.admin_login()
                path = "/" + self.temporary_realm
                realm = self.admin("GET", path, missing_ok=True)
                if realm is None:
                    cleanup["temporary_realm"] = "not_found"
                elif realm.get("attributes", {}).get(OWNERSHIP_MARKER) == self.probe_id:
                    self.admin("DELETE", path)
                    cleanup["temporary_realm"] = "deleted"
                else:
                    cleanup["temporary_realm"] = "ownership_mismatch"
                    self.evidence["passed"] = False
            except Exception:
                cleanup["temporary_realm"] = "deletion_failed"
                self.evidence["passed"] = False
        if self.created:
            # Check markers even after a confirmed create: a conflicting or
            # replaced resource must never be deleted merely by its name.
            try:
                response = self.oc(
                    "get", "pod", *self.created, "--ignore-not-found", "-o", "json"
                )
                document = json.loads(response) if response.strip() else {"items": []}
                pods = document.get("items", [document])
                existing = {pod["metadata"]["name"]: pod for pod in pods}
                owned = []
                for name in self.created:
                    pod = existing.get(name)
                    if pod is None:
                        cleanup[name] = "not_found"
                    elif (
                        pod.get("metadata", {}).get("labels", {}).get(OWNERSHIP_MARKER)
                        == self.probe_id
                    ):
                        owned.append(name)
                    else:
                        cleanup[name] = "ownership_mismatch"
                        self.evidence["passed"] = False
            except Exception:
                cleanup.update({name: "deletion_unverified" for name in self.created})
                self.evidence["passed"] = False
                return
            if not owned:
                return
            try:
                self.oc(
                    "delete",
                    "pod",
                    *owned,
                    "--ignore-not-found",
                    "--wait=true",
                    "--timeout=45s",
                    timeout=55,
                )
                cleanup.update({name: "deleted" for name in owned})
            except Exception:
                for name in owned:
                    try:
                        remaining = self.oc(
                            "get", "pod", name, "--ignore-not-found", "-o", "name"
                        )
                        cleanup[name] = (
                            "deletion_failed" if remaining.strip() else "deleted"
                        )
                    except Exception:
                        cleanup[name] = "deletion_unverified"
                self.evidence["passed"] = False


def arguments():
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--namespace", required=True)
    parser.add_argument("--release", required=True)
    parser.add_argument("--issuer", required=True)
    parser.add_argument("--trust-domain", required=True)
    parser.add_argument("--requester-client-id", required=True)
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="new file for redacted evidence; existing files are never overwritten",
    )
    parser.add_argument(
        "--isolated-realm",
        action="store_true",
        help="create and remove a temporary realm with persistent service-account sessions and refresh rotation; never modify the source realm",
    )
    parser.add_argument(
        "--admin-secret",
        default="rhbk-admin",
        help="username/password Secret used only with --isolated-realm",
    )
    parser.add_argument(
        "--preserve-source-rotation",
        action="store_true",
        help="with --isolated-realm, retain the source realm's refresh-rotation policy instead of enforcing rotation in the test",
    )
    args = parser.parse_args()
    if args.preserve_source_rotation and not args.isolated_realm:
        parser.error("--preserve-source-rotation requires --isolated-realm")
    issuer = urllib.parse.urlsplit(args.issuer)
    if "/realms/" not in issuer.path or not issuer.path.rpartition("/realms/")[2].strip(
        "/"
    ):
        parser.error("issuer must include /realms/<realm>")
    if (
        issuer.scheme != "https"
        or not issuer.hostname
        or issuer.username
        or issuer.password
        or issuer.query
        or issuer.fragment
    ):
        parser.error(
            "issuer must be an HTTPS URL without credentials, query, or fragment"
        )
    if args.output.exists() or not args.output.parent.is_dir():
        parser.error("output must name a new file in an existing directory")
    return args


def main():
    args = arguments()
    # Reserve the evidence path before any cluster mutation.
    descriptor = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    probe = Probe(args)
    try:
        probe.run()
        probe.evidence["passed"] = True
    except Exception as error:
        failure = (
            str(error) if isinstance(error, ProbeFailure) else type(error).__name__
        )
        probe.evidence["failure"] = failure
        print(json.dumps({"failure": failure}), flush=True)
    finally:
        probe.cleanup()
        probe.evidence["finished_at"] = int(time.time())
        with os.fdopen(descriptor, "w") as output:
            json.dump(probe.evidence, output, indent=2)
        print("Redacted evidence: " + str(args.output), flush=True)
    return 0 if probe.evidence["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
