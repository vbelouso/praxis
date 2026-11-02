#!/bin/bash
# Render, validate, and deploy Praxis, the Orchestrator, and both Agents.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
"${SCRIPT_DIR}/00-preflight.sh"
"${SCRIPT_DIR}/20-workloads.sh" "$@"
