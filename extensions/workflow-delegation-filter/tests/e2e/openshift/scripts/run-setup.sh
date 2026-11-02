#!/bin/bash
# Run the repeatable namespace, image, and create-only realm setup modules.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
"${SCRIPT_DIR}/discover-config.sh"

"${SCRIPT_DIR}/00-preflight.sh"
"${SCRIPT_DIR}/10-namespace.sh"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

realm_owner="$("${OC[@]}" get configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.owner}' 2>/dev/null || true)"
realm_status="$("${OC[@]}" get configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.status}' 2>/dev/null || true)"
realm_is_poc_owned=false
if [[ "${realm_owner}" == workflow-delegation-e2e \
  && "${realm_status}" == created ]]; then
  realm_is_poc_owned=true
else
  "${SCRIPT_DIR}/30a-rhbk-backup.sh"
fi

"${SCRIPT_DIR}/40-build-publish.sh"
"${SCRIPT_DIR}/15-spiffe-check.sh"
if [[ "${realm_is_poc_owned}" == true ]]; then
  "${SCRIPT_DIR}/30c-rhbk-verify.sh"
else
  "${SCRIPT_DIR}/30b-rhbk-import.sh"
  "${SCRIPT_DIR}/30c-rhbk-verify.sh"
fi
"${SCRIPT_DIR}/30e-rhbk-ericsson-agent.sh"
