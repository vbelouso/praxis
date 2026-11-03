#!/usr/bin/env python3
"""Independently verify a captured workflow-delegation run.

This tool deliberately ignores every claim the PoC makes about itself. It
re-derives each property from raw artifacts: the JWTs the hops actually
carried, the headers the agents actually received, and the HTTP statuses
Praxis actually returned. Token signatures are checked against the realm's
live JWKS, so the decisive evidence is signed by Keycloak and cannot be
produced by this repository.

The last check compares the PoC's own acceptance record against the facts
derived here. A disagreement is a hard failure: that is the lie detector.

Run --tamper to corrupt one input on purpose and watch the matching check go
red. A verifier that can only ever print PASS proves nothing.

Usage:
  verify-run.py [--evidence DIR] [--offline] [--tamper NAME] [--list-tampers]
"""

import argparse
import base64
import json
import pathlib
import sys
import urllib.request

RESET, RED, GREEN, YELLOW, BOLD, DIM = (
    "\033[0m", "\033[31m", "\033[32m", "\033[33m", "\033[1m", "\033[2m",
)

INTERNAL_HEADERS = [
    "x-workflow-id",
    "x-workflow-delegation-session",
    "x-workflow-targets",
    "x-workflow-scope",
    "x-workflow-subject-token",
]


def b64url(segment):
    """Decode one base64url JWT segment, tolerating absent padding."""
    return base64.urlsafe_b64decode(segment + "=" * (-len(segment) % 4))


def claims_of(jwt):
    """Decode a JWT payload without verifying it."""
    return json.loads(b64url(jwt.split(".")[1]))


def audiences_of(claims):
    """Return the aud claim as a list, whether it is a string or an array."""
    aud = claims.get("aud")
    if aud is None:
        return []
    return aud if isinstance(aud, list) else [aud]


class Report:
    """Collect check results and print them as they are decided."""

    def __init__(self):
        self.failures = 0
        self.checks = 0

    def check(self, name, passed, detail):
        """Record one verdict with the evidence it was derived from."""
        self.checks += 1
        if not passed:
            self.failures += 1
        mark = f"{GREEN}PASS{RESET}" if passed else f"{RED}FAIL{RESET}"
        print(f"  [{mark}] {name}")
        print(f"         {DIM}{detail}{RESET}")

    def note(self, text):
        """Record something this tool cannot establish."""
        print(f"  [{YELLOW}N/A {RESET}] {text}")


def load(evidence_dir):
    """Read the trace document, hop trace and self-reported record."""
    trace_doc = json.loads((evidence_dir / "latest-acme-agent-trace.json").read_text())
    log_dirs = sorted(evidence_dir.glob("logs-*"))
    if not log_dirs:
        sys.exit(f"no logs-* directory under {evidence_dir}")
    hops = json.loads((log_dirs[-1] / "trace.json").read_text())
    record_path = evidence_dir / "latest-acme-agent-result.json"
    record = json.loads(record_path.read_text()) if record_path.exists() else {}
    return trace_doc, hops, record, log_dirs[-1]


def fetch_jwks(issuer):
    """Fetch the realm's public keys from the issuer named inside the token.

    Returns `(None, url, reason)` when the realm cannot be reached. Being
    unable to check authenticity is reported, never silently passed.
    """
    url = f"{issuer}/protocol/openid-connect/certs"
    try:
        with urllib.request.urlopen(url, timeout=15) as response:
            return json.load(response), url, None
    except Exception as error:  # noqa: BLE001 - any failure blocks verification
        return None, url, str(error)


def verify_signature(jwt, jwks):
    """Verify an RS256 JWT against the matching JWKS key."""
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import padding, rsa

    header = json.loads(b64url(jwt.split(".")[0]))
    key = next((k for k in jwks["keys"] if k["kid"] == header.get("kid")), None)
    if key is None:
        return False, f"kid {header.get('kid')} absent from realm JWKS"
    signing_input, signature = jwt.rsplit(".", 1)
    public = rsa.RSAPublicNumbers(
        int.from_bytes(b64url(key["e"]), "big"),
        int.from_bytes(b64url(key["n"]), "big"),
    ).public_key()
    try:
        public.verify(
            b64url(signature), signing_input.encode(), padding.PKCS1v15(), hashes.SHA256()
        )
    except Exception as error:  # noqa: BLE001 - any failure means not authentic
        return False, f"signature rejected: {error}"
    return True, f"RS256 verified against live JWKS kid={header['kid']}"


TAMPERS = {
    "audience": "give Agent B a token whose aud says agent-a",
    "subject": "change Agent B's token subject so the root identity differs",
    "expiry": "claim Agent B was served before Token_A expired",
    "headers": "pretend an internal workflow header reached Agent A",
    "revocation": "claim the post-REVOKE ACQUIRE returned 200",
    "signature": "corrupt Agent B's token signature",
}


def apply_tamper(name, trace_doc, hops):
    """Corrupt one input so the matching check must fail."""
    agent_b = trace_doc["orchestrator_summary"]["agent_b"]["delegated_token"]
    hop = {h["role"]: h for h in hops if h["event"] == "delegated_request_accepted"}
    if name == "audience":
        agent_b["claims"]["aud"] = "agent-a"
        hop["agent-b"]["data"]["delegated_token"]["claims"]["aud"] = "agent-a"
    elif name == "subject":
        agent_b["claims"]["sub"] = "00000000-dead-beef-0000-000000000000"
    elif name == "expiry":
        trace_doc["caller"]["token_a"]["claims"]["exp"] = hop["agent-b"]["ts"] + 600
    elif name == "headers":
        hop["agent-a"]["data"]["received_headers"].append("x-workflow-subject-token")
    elif name == "revocation":
        for entry in hops:
            if entry["event"] == "praxis_acquire_after_revoke":
                entry["data"]["praxis_status"] = 200
    elif name == "signature":
        head, payload, sig = agent_b["raw"].split(".")
        flipped = ("A" if sig[0] != "A" else "B") + sig[1:]
        agent_b["raw"] = f"{head}.{payload}.{flipped}"
    else:
        sys.exit(f"unknown tamper {name}")
    print(f"{YELLOW}{BOLD}TAMPER ACTIVE:{RESET} {TAMPERS[name]}\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    here = pathlib.Path(__file__).resolve().parent
    parser.add_argument("--evidence", type=pathlib.Path, default=here.parent / "evidence")
    parser.add_argument("--requester-client-id", default="workflow-delegation",
                        help="expected RHBK requester client ID (azp)")
    parser.add_argument("--offline", action="store_true", help="skip live JWKS fetch")
    parser.add_argument("--tamper", help="corrupt one input to prove a check fires")
    parser.add_argument("--list-tampers", action="store_true")
    args = parser.parse_args()

    if args.list_tampers:
        for name, description in TAMPERS.items():
            print(f"  {name:<12} {description}")
        return 0

    trace_doc, hops, record, log_dir = load(args.evidence)
    if args.tamper:
        apply_tamper(args.tamper, trace_doc, hops)

    report = Report()
    summary = trace_doc["orchestrator_summary"]
    token_a = trace_doc["caller"]["token_a"]
    agents = {
        "agent-a": summary["agent_a"]["delegated_token"],
        "agent-b": summary["agent_b"]["delegated_token"],
    }
    served = {
        hop["role"]: hop
        for hop in hops
        if hop["event"] == "delegated_request_accepted"
    }

    print(f"{BOLD}Evidence{RESET}  {args.evidence}")
    print(f"{BOLD}Hop log {RESET}  {log_dir.name}")
    print(f"{BOLD}Raw tokens captured{RESET}  {trace_doc.get('tokens_captured')}\n")

    print(f"{BOLD}1. Authenticity — are these tokens really Keycloak's?{RESET}")
    if args.offline or not token_a.get("raw"):
        report.note("signature checks skipped (offline, or run captured without raw tokens)")
    else:
        issuer = claims_of(token_a["raw"])["iss"]
        jwks, url, reason = fetch_jwks(issuer)
        if jwks is None:
            report.check(
                "realm JWKS reachable", False,
                f"cannot confirm authenticity: {url} -> {reason}. "
                f"The realm must exist to verify signatures; re-import it and re-run.",
            )
        else:
            report.check("realm JWKS reachable", bool(jwks.get("keys")),
                         f"{len(jwks['keys'])} keys from {url}")
            for label, token in [("Token_A", token_a), *agents.items()]:
                ok, detail = verify_signature(token["raw"], jwks)
                report.check(f"{label} signature", ok, detail)

    print(f"\n{BOLD}2. Isolation — did each agent get only its own audience?{RESET}")
    for name, token in agents.items():
        auds = audiences_of(token["claims"])
        report.check(f"{name} aud == [{name}]", auds == [name], f"aud={auds}")
    report.check(
        "Agent A and Agent B received different tokens",
        agents["agent-a"]["claims"].get("jti") != agents["agent-b"]["claims"].get("jti"),
        f"jti {agents['agent-a']['claims'].get('jti')} vs {agents['agent-b']['claims'].get('jti')}",
    )

    print(f"\n{BOLD}3. Identity — was the root subject preserved end to end?{RESET}")
    root = token_a["claims"].get("sub")
    for name, token in agents.items():
        subject = token["claims"].get("sub")
        report.check(f"{name} sub == Token_A sub", subject == root and root is not None,
                     f"{subject} vs root {root}")
    for name, token in agents.items():
        azp = token["claims"].get("azp")
        report.check(f"{name} minted for the requester (azp)", azp == args.requester_client_id, f"azp={azp}")

    print(f"\n{BOLD}4. The point of the PoC — did delegation outlive Token_A?{RESET}")
    root_exp = token_a["claims"]["exp"]
    if "agent-b" in served:
        served_b = served["agent-b"]["ts"]
        report.check(
            "Agent B was served AFTER Token_A expired",
            served_b > root_exp,
            f"agent-b served at {served_b}, Token_A expired at {root_exp} "
            f"({served_b - root_exp:+d}s)",
        )
    else:
        report.note("no agent-b hop event found in the trace")
    report.check(
        "Agent B's credential outlives Token_A",
        agents["agent-b"]["claims"]["exp"] > root_exp,
        f"agent-b exp {agents['agent-b']['claims']['exp']} > Token_A exp {root_exp}",
    )

    print(f"\n{BOLD}5. Containment — did internal workflow headers leak?{RESET}")
    for name, hop in served.items():
        seen = [h.lower() for h in hop["data"].get("received_headers", [])]
        leaked = [h for h in INTERNAL_HEADERS if h in seen]
        report.check(f"{name} saw no internal headers", not leaked,
                     f"leaked={leaked or 'none'}; received={len(seen)} headers")

    print(f"\n{BOLD}6. Revocation — is the session actually dead afterwards?{RESET}")
    by_event = {hop["event"]: hop for hop in hops}
    revoke = by_event.get("praxis_revoke", {}).get("data", {}).get("praxis_status")
    after = by_event.get("praxis_acquire_after_revoke", {}).get("data", {}).get("praxis_status")
    report.check("REVOKE accepted (204)", revoke == 204, f"status={revoke}")
    report.check("ACQUIRE after REVOKE denied (403)", after == 403, f"status={after}")

    print(f"\n{BOLD}7. Lie detector — does the PoC's self-report match the facts above?{RESET}")
    if not record:
        report.note("no self-reported record found to cross-check")
    else:
        derived = {
            "agent_a_audience": audiences_of(agents["agent-a"]["claims"]),
            "agent_b_audience": audiences_of(agents["agent-b"]["claims"]),
            "root_subject_unchanged": all(
                t["claims"].get("sub") == root for t in agents.values()
            ),
            "revocation_denied": after == 403,
        }
        report.check(
            "self-reported agent_a.audience matches decoded token",
            [record["agent_a"]["audience"]] == derived["agent_a_audience"],
            f"claimed {record['agent_a']['audience']!r}, token says {derived['agent_a_audience']}",
        )
        report.check(
            "self-reported agent_b.audience matches decoded token",
            [record["agent_b"]["audience"]] == derived["agent_b_audience"],
            f"claimed {record['agent_b']['audience']!r}, token says {derived['agent_b_audience']}",
        )
        report.check(
            "self-reported root_subject_unchanged matches decoded tokens",
            record["agent_a"]["root_subject_unchanged"] == derived["root_subject_unchanged"]
            and record["agent_b"]["root_subject_unchanged"] == derived["root_subject_unchanged"],
            f"claimed true/true, tokens say {derived['root_subject_unchanged']}",
        )
        report.check(
            "self-reported revocation_denied_future_acquire matches Praxis status",
            record["revocation_denied_future_acquire"] == derived["revocation_denied"],
            f"claimed {record['revocation_denied_future_acquire']}, Praxis returned {after}",
        )

    print(f"\n{BOLD}Not established by this tool{RESET}")
    report.note("Praxis's FCA assertion and renewable refresh token never leave Praxis; "
                "only Keycloak's event log attests to those")
    report.note("the 'no internal headers' check trusts what each agent logged receiving")
    report.note("this verifies artifacts of a run, not that the cluster was otherwise untouched")

    verdict = f"{GREEN}{BOLD}ALL {report.checks} CHECKS PASSED{RESET}" if not report.failures \
        else f"{RED}{BOLD}{report.failures} of {report.checks} CHECKS FAILED{RESET}"
    print(f"\n{verdict}")
    if not args.tamper and not report.failures:
        print(f"{DIM}Do not trust this until you have seen it fail: "
              f"./verify-run.py --tamper audience{RESET}")
    return 1 if report.failures else 0


if __name__ == "__main__":
    sys.exit(main())
