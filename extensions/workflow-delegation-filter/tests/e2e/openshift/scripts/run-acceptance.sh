#!/bin/bash
# Run smoke checks, the configured real-caller flow, and evidence capture.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
"${SCRIPT_DIR}/50-smoke.sh"
"${SCRIPT_DIR}/60-full-a2a-flow.sh"
"${SCRIPT_DIR}/70-evidence.sh"
