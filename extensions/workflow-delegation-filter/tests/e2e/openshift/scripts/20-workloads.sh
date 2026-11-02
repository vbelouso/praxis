#!/bin/bash
# Render, validate, and deploy the Praxis and A2A workload resources.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
for tool in envsubst; do
  command -v "${tool}" >/dev/null || die "${tool} is required"
done

for setting in E2E_APPS_DOMAIN QUAY_REGISTRY QUAY_NAMESPACE \
  QUAY_PULL_SECRET_NAME RHBK_ISSUER PRAXIS_JWT_SVID_AUDIENCE \
  PRAXIS_CLIENT_ID PRAXIS_REQUESTER_SPIFFE_ID ORCHESTRATOR_SPIFFE_ID \
  E2E_SUBJECT_OAUTH_ISSUER E2E_SUBJECT_OAUTH_AUDIENCE \
  E2E_A2A_IMAGE_TAG E2E_SUBJECT_CLIENT_ID; do
  [[ -n "${!setting:-}" ]] || die "Set ${setting} in config.env"
done
[[ "${QUAY_NAMESPACE}" != replace-with-your-quay-namespace ]] || \
  die "Set QUAY_NAMESPACE before deploying workloads"
for endpoint in RHBK_ISSUER E2E_SUBJECT_OAUTH_ISSUER; do
  [[ "${!endpoint}" == https://* ]] || \
    die "${endpoint} must use HTTPS"
done
[[ "${E2E_SUBJECT_OAUTH_ISSUER}" == "${RHBK_ISSUER}" ]] || \
  die "E2E_SUBJECT_OAUTH_ISSUER must match RHBK_ISSUER"
"${OC[@]}" get secret "${QUAY_PULL_SECRET_NAME}" \
  --namespace "${E2E_NAMESPACE}" >/dev/null || \
  die "Quay pull secret is missing; run 40-build-publish.sh"

readonly IMAGE_ROOT="${QUAY_REGISTRY}/${QUAY_NAMESPACE}/workflow-delegation"
PRAXIS_IMAGE="${IMAGE_ROOT}-praxis:"
PRAXIS_IMAGE+="${E2E_IMAGE_TAG:-workflow-delegation-poc}"
readonly PRAXIS_IMAGE
readonly A2A_IMAGE="${IMAGE_ROOT}-a2a:${E2E_A2A_IMAGE_TAG}"
export PRAXIS_IMAGE A2A_IMAGE

temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
envsubst < "${ASSET_DIR}/config/praxis.yaml.tmpl" > "${temp_dir}/praxis.yaml"
envsubst < "${ASSET_DIR}/config/orchestrator.env.tmpl" \
  > "${temp_dir}/orchestrator.env"
envsubst < "${ASSET_DIR}/workloads.yaml.tmpl" > "${temp_dir}/workloads.yaml"

"${OC[@]}" create configmap praxis-config \
  --from-file=config.yaml="${temp_dir}/praxis.yaml" \
  --namespace "${E2E_NAMESPACE}" --dry-run=client -o yaml \
  > "${temp_dir}/praxis-configmap.yaml"
"${OC[@]}" create configmap orchestrator-config \
  --from-env-file="${temp_dir}/orchestrator.env" \
  --namespace "${E2E_NAMESPACE}" --dry-run=client -o yaml \
  > "${temp_dir}/orchestrator-configmap.yaml"

for manifest in "${temp_dir}/praxis-configmap.yaml" \
  "${temp_dir}/orchestrator-configmap.yaml" "${temp_dir}/workloads.yaml"; do
  "${OC[@]}" apply --dry-run=server -f "${manifest}"
done

if [[ "${1:-}" == --dry-run ]]; then
  printf 'Server-side validation passed; no resources were changed.\n'
  exit 0
fi
[[ "$#" -eq 0 ]] || die "Usage: $0 [--dry-run]"

"${OC[@]}" apply -f "${temp_dir}/praxis-configmap.yaml"
"${OC[@]}" apply -f "${temp_dir}/orchestrator-configmap.yaml"
"${OC[@]}" apply -f "${temp_dir}/workloads.yaml"
for deployment in praxis workflow-orchestrator agent-a agent-b; do
  "${OC[@]}" rollout status "deployment/${deployment}" \
    --namespace "${E2E_NAMESPACE}" --timeout=5m
done
"${OC[@]}" get route praxis workflow-orchestrator \
  --namespace "${E2E_NAMESPACE}" -o wide
