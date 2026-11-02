#!/bin/bash
# Verify existing SPIRE identities and JWT-SVID audiences without changing
# registrations.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
command -v envsubst >/dev/null || die "envsubst is required"
command -v jq >/dev/null || die "jq is required"
: "${E2E_APPS_DOMAIN:?Set E2E_APPS_DOMAIN}"
: "${RHBK_ISSUER:?Set RHBK_ISSUER}"
: "${QUAY_REGISTRY:?Set QUAY_REGISTRY}"
: "${QUAY_NAMESPACE:?Set QUAY_NAMESPACE}"
: "${QUAY_PULL_SECRET_NAME:?Set QUAY_PULL_SECRET_NAME}"
: "${PRAXIS_REQUESTER_SPIFFE_ID:?Set PRAXIS_REQUESTER_SPIFFE_ID}"
: "${ORCHESTRATOR_SPIFFE_ID:?Set ORCHESTRATOR_SPIFFE_ID}"
: "${ERICSSON_AGENT_SPIFFE_ID:?Set ERICSSON_AGENT_SPIFFE_ID}"
SPIFFE_REGISTRATION_WAIT_SECONDS="${SPIFFE_REGISTRATION_WAIT_SECONDS:-120}"
[[ "${SPIFFE_REGISTRATION_WAIT_SECONDS}" =~ ^[0-9]+$ ]] || \
  die "SPIFFE_REGISTRATION_WAIT_SECONDS must be an integer"
((SPIFFE_REGISTRATION_WAIT_SECONDS >= 5 \
  && SPIFFE_REGISTRATION_WAIT_SECONDS <= 240)) || \
  die "SPIFFE_REGISTRATION_WAIT_SECONDS must be between 5 and 240"
export SPIFFE_REGISTRATION_WAIT_SECONDS
[[ "${RHBK_ISSUER}" == https://* ]] || die "RHBK_ISSUER must use HTTPS"

A2A_IMAGE="${QUAY_REGISTRY}/${QUAY_NAMESPACE}/workflow-delegation-a2a:"
A2A_IMAGE+="${E2E_A2A_IMAGE_TAG:-workflow-delegation-poc}"
readonly A2A_IMAGE
readonly PRAXIS_REALM_AUDIENCE="${RHBK_ISSUER}"
export A2A_IMAGE
if [[ "${E2E_SKIP_IMAGE_BUILD:-false}" == true ]]; then
  "${OC[@]}" get secret "${QUAY_PULL_SECRET_NAME}" \
    --namespace "${E2E_NAMESPACE}" >/dev/null || \
    die "the existing Quay pull Secret is missing; publish images once first"
fi
temp_dir="$(mktemp -d)"
run_id="$(date -u +%s)-${RANDOM}"
job_names=("spiffe-check-praxis-${run_id}" \
  "spiffe-check-orchestrator-${run_id}" \
  "spiffe-check-ericsson-agent-${run_id}")
failed_job_name=''

# Unique Job names let concurrent runner invocations proceed independently.
# Keep a failed Job and its pod so diagnostics remain available after failure.
cleanup() {
  local job_name
  for job_name in "${job_names[@]}"; do
    [[ "${job_name}" == "${failed_job_name}" ]] && continue
    "${OC[@]}" delete job "${job_name}" \
      --namespace "${E2E_NAMESPACE}" --ignore-not-found >/dev/null 2>&1 || true
  done
  rm -rf "${temp_dir}"
}
trap cleanup EXIT

"${OC[@]}" create serviceaccount praxis-workflow-delegation \
  --namespace "${E2E_NAMESPACE}" --dry-run=client -o yaml \
  > "${temp_dir}/praxis-sa.yaml"
"${OC[@]}" create serviceaccount workflow-orchestrator \
  --namespace "${E2E_NAMESPACE}" --dry-run=client -o yaml \
  > "${temp_dir}/orchestrator-sa.yaml"
"${OC[@]}" create serviceaccount ericsson-agent \
  --namespace "${E2E_NAMESPACE}" --dry-run=client -o yaml \
  > "${temp_dir}/ericsson-agent-sa.yaml"
"${OC[@]}" apply --dry-run=server -f "${temp_dir}/praxis-sa.yaml"
"${OC[@]}" apply --dry-run=server -f "${temp_dir}/orchestrator-sa.yaml"
"${OC[@]}" apply --dry-run=server -f "${temp_dir}/ericsson-agent-sa.yaml"
"${OC[@]}" apply -f "${temp_dir}/praxis-sa.yaml" >/dev/null
"${OC[@]}" apply -f "${temp_dir}/orchestrator-sa.yaml" >/dev/null
"${OC[@]}" apply -f "${temp_dir}/ericsson-agent-sa.yaml" >/dev/null

run_check() {
  local job_name="$1"
  local service_account="$2"
  local audience="$3"
  local expected_spiffe_id="$4"
  local rendered output job_json job_state deadline
  rendered="${temp_dir}/${job_name}.yaml"
  export JOB_NAME="${job_name}" SERVICE_ACCOUNT="${service_account}"
  export WORKLOAD_CHECK_AUDIENCE="${audience}"
  job_template_variables='${JOB_NAME} ${E2E_NAMESPACE} ${QUAY_PULL_SECRET_NAME}'
  job_template_variables+=' ${SERVICE_ACCOUNT} ${A2A_IMAGE}'
  job_template_variables+=' ${WORKLOAD_CHECK_AUDIENCE}'
  job_template_variables+=' ${SPIFFE_REGISTRATION_WAIT_SECONDS}'
  envsubst "${job_template_variables}" \
    < "${ASSET_DIR}/spiffe-check-job.yaml.tmpl" > "${rendered}"
  "${OC[@]}" apply --dry-run=server -f "${rendered}"
  "${OC[@]}" apply -f "${rendered}" >/dev/null
  deadline=$((SECONDS + 310))
  while ((SECONDS < deadline)); do
    if ! job_json="$("${OC[@]}" get job "${job_name}" \
      --namespace "${E2E_NAMESPACE}" -o json 2>/dev/null)"; then
      sleep 2
      continue
    fi
    job_state="$(jq -r '
      if any(.status.conditions[]?;
        .type == "Complete" and .status == "True") then "complete"
      elif any(.status.conditions[]?;
        .type == "Failed" and .status == "True") then "failed"
      else "running" end' <<< "${job_json}")"
    [[ "${job_state}" == complete ]] && break
    [[ "${job_state}" == failed ]] && break
    sleep 2
  done
  if [[ "${job_state:-missing}" != complete ]]; then
    failed_job_name="${job_name}"
    printf 'SPIFFE check failed for %s; preserving Job diagnostics.\n' \
      "${service_account}" >&2
    "${OC[@]}" logs "job/${job_name}" --namespace "${E2E_NAMESPACE}" \
      --all-containers=true 2>&1 || true
    "${OC[@]}" describe job "${job_name}" \
      --namespace "${E2E_NAMESPACE}" 2>&1 || true
    die "SPIFFE Workload API validation failed; inspect Job ${job_name}"
  fi
  output="$("${OC[@]}" logs "job/${job_name}" \
    --namespace "${E2E_NAMESPACE}")" || \
    die "could not read redacted SPIFFE identity check output"
  [[ "${output}" == "spiffe_id=${expected_spiffe_id}" ]] || \
    die "the workload policy returned an unexpected SPIFFE ID"
  "${OC[@]}" delete job "${job_name}" --namespace "${E2E_NAMESPACE}" \
    --ignore-not-found >/dev/null
  printf 'SPIFFE ID and JWT-SVID audience passed for %s.\n' "${service_account}"
}

run_check "${job_names[0]}" praxis-workflow-delegation \
  "${PRAXIS_REALM_AUDIENCE}" "${PRAXIS_REQUESTER_SPIFFE_ID}"
run_check "${job_names[1]}" workflow-orchestrator \
  "${PRAXIS_JWT_SVID_AUDIENCE}" "${ORCHESTRATOR_SPIFFE_ID}"
run_check "${job_names[2]}" ericsson-agent \
  workflow-orchestrator "${ERICSSON_AGENT_SPIFFE_ID}"
