#!/usr/bin/env python3
"""Collect Helm workload logs without copying Kubernetes Secrets."""

import argparse
import datetime
import json
import os
import subprocess
from pathlib import Path


def save(path, content):
    """Write evidence with owner-only permissions, including existing files."""
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    os.fchmod(fd, 0o600)
    with os.fdopen(fd, "w") as output:
        output.write(content)


def main():
    """Collect the latest successful caller and each deployment's hop log."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", default="workflow")
    parser.add_argument("--namespace", default="workflow-delegation")
    parser.add_argument("--context")
    parser.add_argument("--evidence", type=Path, default=Path(__file__).resolve().parent.parent / "evidence")
    args = parser.parse_args()
    command = ["oc"] + (["--context", args.context] if args.context else [])
    command += ["--namespace", args.namespace]
    prefix = args.release[:40].rstrip("-")
    os.umask(0o077)
    args.evidence.mkdir(parents=True, exist_ok=True)
    args.evidence.chmod(0o700)
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
    logs = args.evidence / ("logs-" + stamp)
    logs.mkdir(mode=0o700)
    pods = json.loads(subprocess.check_output(command + ["get", "pods", "-l", "job-name=" + prefix + "-acme-agent", "-o", "json"]))
    completed = [p for p in pods["items"] if p.get("status", {}).get("phase") == "Succeeded"]
    if not completed:
        raise SystemExit("No successful ACME acceptance Pod exists; run helm test first")
    caller = max(completed, key=lambda p: p["metadata"]["creationTimestamp"])
    traces = []
    artifacts = {}
    since = caller["status"].get("startTime", caller["metadata"]["creationTimestamp"])
    for role in ("praxis", "orchestrator", "agent-a", "agent-b", "acme-agent"):
        resource = "pod/" + caller["metadata"]["name"] if role == "acme-agent" else "deployment/" + prefix + "-" + role
        output = subprocess.check_output(command + ["logs", resource, "--since-time=" + since], text=True)
        save(logs / (role + ".log"), output)
        for line in output.splitlines():
            if line.startswith("POC_TRACE="):
                traces.append(json.loads(line.removeprefix("POC_TRACE=")))
            elif role == "acme-agent" and line.startswith("ACME_AGENT_RESULT="):
                artifacts["result"] = json.loads(line.removeprefix("ACME_AGENT_RESULT="))
            elif role == "acme-agent" and line.startswith("ACME_AGENT_TRACE="):
                artifacts["trace"] = json.loads(line.removeprefix("ACME_AGENT_TRACE="))
    if set(artifacts) != {"result", "trace"}:
        raise SystemExit("Selected acceptance Pod logs do not contain both result and trace; no latest artifacts updated")
    if artifacts["trace"].get("orchestrator_summary") != artifacts["result"]:
        raise SystemExit("Caller result and trace disagree; no latest artifacts updated")
    save(args.evidence / "latest-acme-agent-result.json", json.dumps(artifacts["result"]))
    save(args.evidence / "latest-acme-agent-trace.json", json.dumps(artifacts["trace"]))
    save(logs / "trace.json", json.dumps(sorted(traces, key=lambda event: event["ts"]), indent=2))
    print("Saved restricted evidence to " + str(args.evidence))


if __name__ == "__main__":
    main()
