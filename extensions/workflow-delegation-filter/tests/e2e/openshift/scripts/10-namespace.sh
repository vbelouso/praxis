#!/bin/bash
# Validate and create the dedicated PoC namespace.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
manifest="${ASSET_DIR}/namespace.yaml"

if "${OC[@]}" get namespace "${E2E_NAMESPACE}" >/dev/null 2>&1; then
  printf 'Namespace %s already exists; leaving it unchanged.\n' \
    "${E2E_NAMESPACE}"
  exit 0
fi

"${OC[@]}" apply --dry-run=server -f "${manifest}"
"${OC[@]}" apply -f "${manifest}"
"${OC[@]}" get namespace "${E2E_NAMESPACE}" -o name
