#!/bin/bash
# Install the Helm release and run its live workflow acceptance test.

set -euo pipefail

readonly SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../../../../../.." && pwd)"
readonly RELEASE="${HELM_RELEASE:-workflow}"
readonly NAMESPACE="${E2E_NAMESPACE:-workflow-delegation}"
readonly CONTEXT="${E2E_CONTEXT:-$(oc config current-context)}"

if (($# != 1)); then
  printf 'Usage: %s VALUES_FILE\n' "$0" >&2
  exit 2
fi
readonly VALUES_FILE="$1"

helm upgrade --install "${RELEASE}" \
  "${REPO_ROOT}/charts/workflow-delegation" \
  --namespace "${NAMESPACE}" --kube-context "${CONTEXT}" --create-namespace \
  --values "${VALUES_FILE}" --wait --timeout 15m
helm test "${RELEASE}" --namespace "${NAMESPACE}" \
  --kube-context "${CONTEXT}" --logs --timeout 15m
