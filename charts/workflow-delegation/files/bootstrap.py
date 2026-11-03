"""Create an isolated test realm without overwriting an existing realm."""

import hashlib
import json
import os
import ssl
import sys
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import quote, urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, HTTPSHandler, Request, build_opener


class NoRedirect(HTTPRedirectHandler):
    """Prevent credential-bearing requests from following redirects."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise RuntimeError("RHBK redirected a bootstrap request")


def request(opener, method, url, body=None, token=None, form=False):
    """Send one bounded HTTPS request without logging response bodies."""
    headers = {"Content-Type": "application/x-www-form-urlencoded" if form else "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    data = None if body is None else (urlencode(body) if form else json.dumps(body)).encode()
    try:
        with opener.open(Request(url, data=data, headers=headers, method=method), timeout=20) as response:
            raw = response.read(1048577)
            if len(raw) > 1048576:
                raise RuntimeError("RHBK bootstrap response exceeds the size limit")
            return response.status, json.loads(raw) if raw else None
    except HTTPError as error:
        return error.code, None


def prepare_realm(realm, owner, username, password):
    """Bind the realm to a release and add credentials only in Job memory."""
    configuration = json.dumps({"realm": realm, "caller_username": username}, sort_keys=True).encode()
    attributes = realm.setdefault("attributes", {})
    attributes["workflowDelegationOwner"] = owner
    attributes["workflowDelegationConfig"] = hashlib.sha256(configuration).hexdigest()
    realm["users"] = [{"username": username, "enabled": True, "emailVerified": True,
                       "email": "acme-agent@workflow-delegation.example", "firstName": "ACME", "lastName": "Agent",
                       "requiredActions": [], "credentials": [
                           {"type": "password", "value": password, "temporary": False}]}]
    return realm


def verify_existing(existing, desired):
    """Refuse unowned realms and configuration changes requiring review."""
    actual = existing.get("attributes", {})
    expected = desired["attributes"]
    for key in ("workflowDelegationOwner", "workflowDelegationConfig"):
        if actual.get(key) != expected[key]:
            raise RuntimeError("Existing realm ownership or configuration differs; use a new realm or disable bootstrap")


def main():
    """Authenticate the administrator and import only an absent test realm."""
    base = os.environ["RHBK_BASE_URL"]
    parsed = urlsplit(base)
    if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password:
        raise RuntimeError("RHBK bootstrap requires an HTTPS base URL")
    if parsed.query or parsed.fragment or base.endswith("/"):
        raise RuntimeError("Invalid RHBK bootstrap base URL")
    opener = build_opener(NoRedirect(), HTTPSHandler(context=ssl.create_default_context()))
    realm = prepare_realm(json.loads(Path("/bootstrap/realm.json").read_text()),
                          os.environ["REALM_OWNER"], os.environ["CALLER_USERNAME"], os.environ["CALLER_PASSWORD"])
    admin_realm = quote(os.environ["RHBK_ADMIN_REALM"], safe="")
    status, response = request(opener, "POST", base + "/realms/" + admin_realm + "/protocol/openid-connect/token",
                               {"grant_type": "password", "client_id": os.environ["RHBK_ADMIN_CLIENT_ID"],
                                "username": os.environ["ADMIN_USERNAME"], "password": os.environ["ADMIN_PASSWORD"]},
                               form=True)
    if status != 200 or not response or not response.get("access_token"):
        raise RuntimeError("RHBK administrator authentication failed")
    token = response["access_token"]
    status, providers = request(opener, "GET", base + "/admin/realms/" + admin_realm +
                                "/authentication/client-authenticator-providers", token=token)
    if status != 200 or not any(p.get("id") == "federated-jwt" for p in (providers or [])):
        raise RuntimeError("RHBK federated-jwt support is required")
    url = base + "/admin/realms/" + quote(realm["realm"], safe="")
    status, existing = request(opener, "GET", url, token=token)
    if status == 200:
        verify_existing(existing, realm)
        print("Existing realm has this release owner and configuration fingerprint; no changes applied")
        return
    if status != 404:
        raise RuntimeError("RHBK realm lookup failed")
    status, _ = request(opener, "POST", base + "/admin/realms", realm, token=token)
    if status != 201:
        raise RuntimeError("RHBK realm creation failed; no existing realm was overwritten")
    print("Created the isolated workflow delegation realm")


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
    except Exception:
        # Library exceptions can contain response bodies or request details.
        print("Realm bootstrap failed; check endpoint, credentials, provider support, and realm ownership", file=sys.stderr)
        sys.exit(1)
