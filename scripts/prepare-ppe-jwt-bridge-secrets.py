#!/usr/bin/env python3
"""Prepare Keycloak-backed Secrets for the Praxis PPE JWT bridge."""

import argparse
import base64
import json
import os
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request


def run(command, *, capture=False):
    result = subprocess.run(
        command,
        check=True,
        text=True,
        capture_output=capture,
    )
    return result.stdout.strip() if capture else None


def route_url(namespace, route_name):
    host = run(
        [
            "oc",
            "get",
            "route",
            route_name,
            "-n",
            namespace,
            "-o",
            "jsonpath={.spec.host}",
        ],
        capture=True,
    )
    return f"https://{host}"


def env_from_deployment(namespace, deployment, name):
    return run(
        [
            "oc",
            "exec",
            "-n",
            namespace,
            f"deployment/{deployment}",
            "--",
            "printenv",
            name,
        ],
        capture=True,
    )


def post_json(url, data, headers=None):
    body = urllib.parse.urlencode(data).encode()
    request = urllib.request.Request(url, data=body, headers=headers or {})
    try:
        with urllib.request.urlopen(request) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        detail = error.read().decode(errors="replace")
        raise RuntimeError(f"HTTP {error.code} from {url}: {detail}") from error


def get_json(url, token):
    request = urllib.request.Request(
        url,
        headers={"Authorization": f"Bearer {token}"},
    )
    try:
        with urllib.request.urlopen(request) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        detail = error.read().decode(errors="replace")
        raise RuntimeError(f"HTTP {error.code} from {url}: {detail}") from error


def admin_token(keycloak_url, namespace, deployment):
    username = env_from_deployment(namespace, deployment, "KC_BOOTSTRAP_ADMIN_USERNAME")
    password = env_from_deployment(namespace, deployment, "KC_BOOTSTRAP_ADMIN_PASSWORD")
    url = f"{keycloak_url}/realms/master/protocol/openid-connect/token"
    response = post_json(
        url,
        {
            "grant_type": "password",
            "client_id": "admin-cli",
            "username": username,
            "password": password,
        },
        {"Content-Type": "application/x-www-form-urlencoded"},
    )
    return response["access_token"]


def client_secret(keycloak_url, realm, client_id, token):
    clients_url = (
        f"{keycloak_url}/admin/realms/{realm}/clients"
        f"?clientId={urllib.parse.quote(client_id)}"
    )
    clients = get_json(clients_url, token)
    if not clients:
        raise RuntimeError(f"Client {client_id!r} not found")
    client_uuid = clients[0]["id"]
    secret_url = (
        f"{keycloak_url}/admin/realms/{realm}/clients/{client_uuid}/client-secret"
    )
    return get_json(secret_url, token)["value"]


def mint_external_jwt(
    keycloak_url,
    realm,
    external_client_id,
    external_client_secret,
    expected_audience,
):
    url = f"{keycloak_url}/realms/{realm}/protocol/openid-connect/token"
    client_credentials = post_json(
        url,
        {
            "grant_type": "client_credentials",
            "client_id": external_client_id,
            "client_secret": external_client_secret,
        },
        {"Content-Type": "application/x-www-form-urlencoded"},
    )
    exchanged = post_json(
        url,
        {
            "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
            "client_id": external_client_id,
            "client_secret": external_client_secret,
            "subject_token": client_credentials["access_token"],
            "subject_token_type": "urn:ietf:params:oauth:token-type:access_token",
            "requested_token_type": "urn:ietf:params:oauth:token-type:access_token",
            "audience": expected_audience,
        },
        {"Content-Type": "application/x-www-form-urlencoded"},
    )
    return exchanged["access_token"]


def decode_jwt(token):
    payload = token.split(".")[1]
    payload += "=" * (-len(payload) % 4)
    return json.loads(base64.urlsafe_b64decode(payload))


def apply_secret(namespace, name, key, value):
    manifest = {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {"name": name, "namespace": namespace},
        "type": "Opaque",
        "data": {key: base64.b64encode(value.encode()).decode()},
    }
    subprocess.run(
        ["oc", "apply", "-f", "-"],
        input=json.dumps(manifest),
        text=True,
        check=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--keycloak-url",
        default=os.environ.get("KEYCLOAK_URL"),
    )
    parser.add_argument(
        "--keycloak-namespace",
        default=os.environ.get("KEYCLOAK_NAMESPACE", "daboogie-keycloak"),
    )
    parser.add_argument(
        "--keycloak-deployment",
        default=os.environ.get("KEYCLOAK_DEPLOYMENT", "keycloak"),
    )
    parser.add_argument(
        "--keycloak-route",
        default=os.environ.get("KEYCLOAK_ROUTE", "keycloak"),
    )
    parser.add_argument(
        "--realm",
        default=os.environ.get("REALM", "ppe-jwt-bridge"),
    )
    parser.add_argument(
        "--target-namespace",
        default=os.environ.get("NAMESPACE", "ppe-jwt-bridge"),
    )
    parser.add_argument(
        "--external-client-id",
        default=os.environ.get("EXTERNAL_CLIENT_ID", "ppe-external-issuer"),
    )
    parser.add_argument(
        "--bridge-client-id",
        default=os.environ.get("BRIDGE_CLIENT_ID", "ppe-jwt-bridge"),
    )
    parser.add_argument(
        "--expected-audience",
        default=os.environ.get("EXPECTED_AUDIENCE", "ppe-jwt-bridge"),
    )
    args = parser.parse_args()

    keycloak_url = args.keycloak_url or route_url(
        args.keycloak_namespace,
        args.keycloak_route,
    )
    token = admin_token(
        keycloak_url,
        args.keycloak_namespace,
        args.keycloak_deployment,
    )
    external_secret = client_secret(
        keycloak_url,
        args.realm,
        args.external_client_id,
        token,
    )
    bridge_secret = client_secret(
        keycloak_url,
        args.realm,
        args.bridge_client_id,
        token,
    )
    external_jwt = mint_external_jwt(
        keycloak_url,
        args.realm,
        args.external_client_id,
        external_secret,
        args.expected_audience,
    )
    claims = decode_jwt(external_jwt)
    audience = claims.get("aud")
    if not isinstance(audience, list):
        audience = [audience]
    if audience != [args.expected_audience]:
        raise RuntimeError(
            f"External JWT must have exactly one audience "
            f"({args.expected_audience!r}); got {audience!r}"
        )

    apply_secret(
        args.target_namespace,
        "ppe-jwt-bridge-client",
        "client-secret",
        bridge_secret,
    )
    apply_secret(
        args.target_namespace,
        "external-jwt",
        "external-jwt",
        external_jwt,
    )
    print("Prepared Keycloak client and external JWT Secrets")
    print(f"Subject: {claims.get('sub')}")
    print(f"Expiration: {claims.get('exp')}")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"error: {error}", file=sys.stderr)
        sys.exit(1)
