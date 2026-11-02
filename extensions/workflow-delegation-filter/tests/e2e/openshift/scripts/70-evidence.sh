#!/bin/bash
# Capture redacted workload, route, and realm status for one PoC run.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
jq --version >/dev/null 2>&1 || die "jq is required"
readonly evidence_dir="${E2E_EVIDENCE_DIR:-${ASSET_DIR}/evidence}"
mkdir -p "${evidence_dir}"
chmod 700 "${evidence_dir}"
readonly timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
readonly evidence_file="${evidence_dir}/run-${timestamp}.json"
temp_file="$(mktemp)"
trap 'rm -f "${temp_file}"' EXIT
"${OC[@]}" get deployments,pods,routes,services \
  --namespace "${E2E_NAMESPACE}" -o json > "${temp_file}"
jq --arg context "${E2E_CONTEXT}" --arg namespace "${E2E_NAMESPACE}" \
  --arg timestamp "${timestamp}" \
  '{context:$context,namespace:$namespace,captured_at:$timestamp,
    resources:[.items[] | {
      kind:.kind,name:.metadata.name,
      ready:(.status.readyReplicas // .status.numberReady // null),
      phase:(.status.phase // null),
      host:(.spec.host // null)
    }]}' "${temp_file}" > "${evidence_file}"
chmod 600 "${evidence_file}"
if [[ -s "${evidence_dir}/latest-ericsson-agent-result.json" ]]; then
  jq -s '.[0] + {ericsson_agent_result:.[1]}' "${evidence_file}" \
    "${evidence_dir}/latest-ericsson-agent-result.json" \
    > "${evidence_file}.tmp"
  mv "${evidence_file}.tmp" "${evidence_file}"
  chmod 600 "${evidence_file}"
fi

# Per-component logs for the run, so every hop can be audited independently
# of the caller's self-reported acceptance record.
log_dir="${evidence_dir}/logs-${timestamp}"
mkdir -p "${log_dir}"
chmod 700 "${log_dir}"
for workload in praxis workflow-orchestrator agent-a agent-b; do
  "${OC[@]}" logs "deployment/${workload}" --namespace "${E2E_NAMESPACE}" \
    --tail=5000 > "${log_dir}/${workload}.log" 2>&1 || true
  chmod 600 "${log_dir}/${workload}.log"
done
caller_job="$("${OC[@]}" get jobs --namespace "${E2E_NAMESPACE}" \
  --selector app.kubernetes.io/name=ericsson-agent \
  --sort-by=.metadata.creationTimestamp \
  -o jsonpath='{.items[-1:].metadata.name}' 2>/dev/null || true)"
if [[ -n "${caller_job}" ]]; then
  "${OC[@]}" logs "job/${caller_job}" --namespace "${E2E_NAMESPACE}" \
    --all-containers=true > "${log_dir}/ericsson-agent.log" 2>&1 || true
  chmod 600 "${log_dir}/ericsson-agent.log"
fi
if [[ -n "${KEYCLOAK_NAMESPACE:-}" ]]; then
  "${OC[@]}" logs "deployment/keycloak" --namespace "${KEYCLOAK_NAMESPACE}" \
    --tail=3000 > "${log_dir}/keycloak.log" 2>&1 || true
  chmod 600 "${log_dir}/keycloak.log"
fi
# Collect the structured per-hop trace lines into one ordered file.
grep -h '^POC_TRACE=' "${log_dir}"/*.log 2>/dev/null \
  | sed 's/^POC_TRACE=//' | jq -s 'sort_by(.ts)' \
  > "${log_dir}/trace.json" 2>/dev/null || printf '[]' > "${log_dir}/trace.json"
chmod 600 "${log_dir}/trace.json"
printf 'Wrote per-component logs and ordered hop trace to %s\n' "${log_dir}"
printf 'Wrote redacted evidence to %s\n' "${evidence_file}"
