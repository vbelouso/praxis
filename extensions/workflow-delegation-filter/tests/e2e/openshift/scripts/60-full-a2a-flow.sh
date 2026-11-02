#!/bin/bash
# Launch the scripted ericsson-agent caller and capture the live A2A result.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
command -v envsubst >/dev/null || die "envsubst is required"
command -v jq >/dev/null || die "jq is required"
for setting in E2E_A2A_IMAGE_TAG E2E_SUBJECT_CLIENT_ID \
  E2E_SUBJECT_OAUTH_ISSUER E2E_SUBJECT_OAUTH_AUDIENCE; do
  [[ -n "${!setting:-}" ]] || die "${setting} is required"
done
"${OC[@]}" get secret workflow-e2e-caller-credentials \
  --namespace "${E2E_NAMESPACE}" >/dev/null || \
  die "the ericsson-agent OAuth credentials are missing"

readonly run_id="$(date -u +%Y%m%d%H%M%S)-${RANDOM}"
readonly job_name="ericsson-agent-${run_id}"
readonly evidence_dir="${E2E_EVIDENCE_DIR:-${ASSET_DIR}/evidence}"
mkdir -p "${evidence_dir}"
chmod 700 "${evidence_dir}"
temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT

readonly image_root="${QUAY_REGISTRY}/${QUAY_NAMESPACE}/workflow-delegation-a2a"
A2A_IMAGE="${image_root}:${E2E_A2A_IMAGE_TAG}"
export JOB_NAME="${job_name}" A2A_IMAGE
template_variables='${JOB_NAME} ${E2E_NAMESPACE} ${QUAY_PULL_SECRET_NAME}'
template_variables+=' ${SPIFFE_REGISTRATION_WAIT_SECONDS} ${A2A_IMAGE}'
template_variables+=' ${E2E_SUBJECT_OAUTH_ISSUER}'
template_variables+=' ${E2E_SUBJECT_OAUTH_AUDIENCE}'
template_variables+=' ${E2E_SUBJECT_CLIENT_ID} ${E2E_APPS_DOMAIN}'
template_variables+=' ${E2E_CAPTURE_TOKENS}'
envsubst "${template_variables}" \
  < "${ASSET_DIR}/ericsson-agent-job.yaml.tmpl" \
  > "${temp_dir}/ericsson-agent-job.yaml"
"${OC[@]}" apply --dry-run=server -f "${temp_dir}/ericsson-agent-job.yaml"
"${OC[@]}" apply -f "${temp_dir}/ericsson-agent-job.yaml" >/dev/null

printf 'Started ericsson-agent Job %s. It will obtain Token_A, call the A2A\n' \
  "${job_name}"
printf 'Orchestrator route, then poll with fresh JWT-SVIDs while Praxis runs\n'
printf 'INITIATE, Agent A, Token_A expiry, Agent B, and REVOKE.\n'
logs_file="${temp_dir}/caller.log"
pod_name=""
container_started=false
printf 'Waiting for ericsson-agent Pod startup.\n'
for ((attempt = 0; attempt < 90; attempt++)); do
  pod_name="$("${OC[@]}" get pods \
    --namespace "${E2E_NAMESPACE}" \
    --selector "job-name=${job_name}" \
    -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)"
  if [[ -n "${pod_name}" ]]; then
    pod_json="$("${OC[@]}" get pod "${pod_name}" \
      --namespace "${E2E_NAMESPACE}" -o json)"
    if jq -e 'any(.status.containerStatuses[]?;
      .name == "ericsson-agent" and
      (.state.running != null or .state.terminated != null))' \
      <<< "${pod_json}" >/dev/null; then
      container_started=true
      break
    fi
  fi
  sleep 2
done
if [[ "${container_started}" == true ]]; then
  if ! "${OC[@]}" logs --follow "pod/${pod_name}" \
    --container=ericsson-agent \
    --namespace "${E2E_NAMESPACE}" --pod-running-timeout=180s \
    2>&1 | tee "${logs_file}"; then
    printf '%s\n' \
      'ericsson-agent Job logs ended with an error; diagnostics follow.' >&2
  fi
else
  printf 'Timed out waiting for ericsson-agent container startup.\n' >&2
fi

# The log stream ends when the container exits, which is before the Job
# controller records its terminal condition. Wait for that condition so a
# successful run is not reported as a failure.
job_json=""
for ((attempt = 0; attempt < 60; attempt++)); do
  job_json="$("${OC[@]}" get job "${job_name}" \
    --namespace "${E2E_NAMESPACE}" -o json)" || \
    die "could not inspect ericsson-agent Job ${job_name}"
  if jq -e 'any(.status.conditions[]?;
    (.type == "Complete" or .type == "Failed") and .status == "True")' \
    <<< "${job_json}" >/dev/null; then
    break
  fi
  sleep 2
done
[[ -n "${job_json}" ]] || \
  die "could not inspect ericsson-agent Job ${job_name}"
if ! jq -e 'any(.status.conditions[]?;
  .type == "Complete" and .status == "True")' \
  <<< "${job_json}" >/dev/null; then
  "${OC[@]}" describe job "${job_name}" \
    --namespace "${E2E_NAMESPACE}" >&2 || true
  "${OC[@]}" logs "job/${job_name}" \
    --namespace "${E2E_NAMESPACE}" --all-containers=true >&2 || true
  error_message="ericsson-agent did not complete the workflow; Job "
  error_message+="${job_name} is preserved"
  die "${error_message}"
fi

result_json="$(sed -n 's/^ERICSSON_AGENT_RESULT=//p' "${logs_file}" \
  | tail -n 1)"
[[ -n "${result_json}" ]] || \
  die "ericsson-agent completed without emitting lifecycle evidence"
if ! jq -e '
  .a2a_task_state == "TASK_STATE_COMPLETED" and
  (.caller_spiffe_id | startswith("spiffe://")) and
  .agent_a.audience == "agent-a" and
  .agent_b.audience == "agent-b" and
  .agent_a.root_subject_unchanged == true and
  .agent_b.root_subject_unchanged == true and
  .agent_a.internal_headers_absent == true and
  .agent_b.internal_headers_absent == true and
  .revocation_denied_future_acquire == true
' <<< "${result_json}" >/dev/null; then
  die "ericsson-agent workflow evidence failed acceptance checks"
fi
trace_json="$(sed -n 's/^ERICSSON_AGENT_TRACE=//p' "${logs_file}" | tail -n 1)"
if [[ -n "${trace_json}" ]]; then
  trace_file="${evidence_dir}/latest-ericsson-agent-trace.json"
  jq . <<< "${trace_json}" > "${trace_file}"
  chmod 600 "${trace_file}"
  if jq -e '.tokens_captured == true' <<< "${trace_json}" >/dev/null; then
    printf 'Token trace (contains live bearer values): %s\n' "${trace_file}"
  else
    printf 'Token trace (claims only, no bearer values): %s\n' "${trace_file}"
  fi
fi
result_file="${evidence_dir}/latest-ericsson-agent-result.json"
jq '{caller_spiffe_id, a2a_task_state,
  agent_a: {audience: .agent_a.audience,
    root_subject_unchanged: .agent_a.root_subject_unchanged,
    internal_headers_absent: .agent_a.internal_headers_absent},
  agent_b: {audience: .agent_b.audience,
    root_subject_unchanged: .agent_b.root_subject_unchanged,
    internal_headers_absent: .agent_b.internal_headers_absent},
  subject_token_expiry_wait_seconds,
  revocation_denied_future_acquire}' \
  <<< "${result_json}" > "${result_file}"
chmod 600 "${result_file}"
printf 'Full flow passed: ericsson-agent -> Orchestrator -> Praxis,\n'
printf 'then Agent A/B and REVOKE.\n'
printf 'Redacted lifecycle evidence: %s\n' "${result_file}"
