#!/usr/bin/env python3
"""Verify Keycloak recorded the JWT import and token exchange events."""

import argparse
import json
import os
import sys
import urllib.parse
import urllib.request


EXPECTED_EVENTS = {"JWT_AUTHORIZATION_GRANT", "TOKEN_EXCHANGE"}


def expected_events_present(events):
    return EXPECTED_EVENTS.issubset({event.get("type") for event in events})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--keycloak-url", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument(
        "--admin-client-id",
        default=os.environ.get("KEYCLOAK_ADMIN_CLIENT_ID"),
    )
    parser.add_argument(
        "--admin-client-secret",
        default=os.environ.get("KEYCLOAK_ADMIN_CLIENT_SECRET"),
    )
    args = parser.parse_args()

    token_url = f"{args.keycloak_url.rstrip('/')}/realms/master/protocol/openid-connect/token"
    data = urllib.parse.urlencode({
        "grant_type": "client_credentials",
        "client_id": args.admin_client_id,
        "client_secret": args.admin_client_secret,
    }).encode()
    with urllib.request.urlopen(token_url, data=data, timeout=30) as response:
        token = json.load(response)["access_token"]

    events_url = (
        f"{args.keycloak_url.rstrip('/')}/admin/realms/{args.realm}/events"
    )
    request = urllib.request.Request(events_url, headers={
        "Authorization": f"Bearer {token}",
    })
    with urllib.request.urlopen(request, timeout=30) as response:
        events = json.load(response)

    if not expected_events_present(events):
        print(
            "FAIL: expected JWT_AUTHORIZATION_GRANT and TOKEN_EXCHANGE events",
            file=sys.stderr,
        )
        return 1
    print("PASS: Keycloak recorded the JWT import and token exchange events")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
