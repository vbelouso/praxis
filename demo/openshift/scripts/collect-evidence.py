#!/usr/bin/env python3
"""Collect MAS acceptance and workload logs without copying Kubernetes Secrets."""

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
    """Collect the latest successful MAS acceptance Pod and workload logs."""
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
    since = caller["status"].get("startTime", caller["metadata"]["creationTimestamp"])
    roles = ("praxis", "agent-a", "agent-b", "mas-acme-agent")
    for role in roles:
        resource = (
            "pod/" + caller["metadata"]["name"]
            if role == "mas-acme-agent"
            else "deployment/" + prefix + "-" + role
        )
        output = subprocess.check_output(command + ["logs", resource, "--since-time=" + since], text=True)
        save(logs / (role + ".log"), output)
        for line in output.splitlines():
            if line.startswith("POC_TRACE="):
                traces.append(json.loads(line.removeprefix("POC_TRACE=")))
    caller_log = (logs / "mas-acme-agent.log").read_text()
    if not any(line.startswith("ACME_MAS_WORKFLOW_COMPLETED workflow_id=") for line in caller_log.splitlines()):
        raise SystemExit("Selected acceptance Pod logs do not contain the MAS workflow completion marker")
    save(logs / "trace.json", json.dumps(sorted(traces, key=lambda event: event["ts"]), indent=2))
    print("Saved restricted evidence to " + str(args.evidence))


if __name__ == "__main__":
    main()
