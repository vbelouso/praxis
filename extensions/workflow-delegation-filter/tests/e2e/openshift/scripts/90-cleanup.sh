#!/bin/bash
# Remove only the named application resources created by this PoC.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
[[ "${1:-}" == --confirm-remove-poc-workloads ]] || \
  die "Pass --confirm-remove-poc-workloads to remove the named PoC resources"
"${OC[@]}" delete deployment praxis workflow-orchestrator agent-a agent-b \
  --namespace "${E2E_NAMESPACE}" --ignore-not-found
"${OC[@]}" delete service praxis workflow-orchestrator agent-a agent-b \
  --namespace "${E2E_NAMESPACE}" --ignore-not-found
"${OC[@]}" delete route praxis workflow-orchestrator \
  --namespace "${E2E_NAMESPACE}" --ignore-not-found
"${OC[@]}" delete jobs -l app.kubernetes.io/name=ericsson-agent \
  --namespace "${E2E_NAMESPACE}" --ignore-not-found
"${OC[@]}" delete configmap praxis-config orchestrator-config \
  --namespace "${E2E_NAMESPACE}" --ignore-not-found
caller_secret_owner="$("${OC[@]}" get secret \
  workflow-e2e-caller-credentials --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.metadata.labels.app\.kubernetes\.io/managed-by}' \
  2>/dev/null || true)"
if [[ "${caller_secret_owner}" == workflow-delegation-poc ]]; then
  "${OC[@]}" delete secret workflow-e2e-caller-credentials \
    --namespace "${E2E_NAMESPACE}" --ignore-not-found
fi
pull_secret_name="${QUAY_PULL_SECRET_NAME:-workflow-delegation-quay}"
pull_secret_owner="$("${OC[@]}" get secret "${pull_secret_name}" \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.metadata.labels.app\.kubernetes\.io/managed-by}' \
  2>/dev/null || true)"
if [[ "${pull_secret_owner}" == workflow-delegation-poc ]]; then
  "${OC[@]}" delete secret "${pull_secret_name}" \
    --namespace "${E2E_NAMESPACE}" --ignore-not-found
fi
"${OC[@]}" delete serviceaccount praxis-workflow-delegation \
  workflow-orchestrator ericsson-agent agent-a agent-b \
  --namespace "${E2E_NAMESPACE}" \
  --ignore-not-found
printf 'Removed named PoC workloads. Namespace, realm, and evidence remain.\n'
