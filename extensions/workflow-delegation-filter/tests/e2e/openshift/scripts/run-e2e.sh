#!/bin/bash
# Run the complete scripted PoC from preflight through acceptance evidence.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${E2E_CONFIG:-}" ]]; then
  E2E_CONFIG="${SCRIPT_DIR}/../config.env"
fi
config_dir="$(cd -- "$(dirname -- "${E2E_CONFIG}")" && pwd)"
E2E_CONFIG="${config_dir}/$(basename -- "${E2E_CONFIG}")"
export E2E_CONFIG
"${SCRIPT_DIR}/discover-config.sh"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

# Reject missing live inputs before changing the cluster or RHBK realm.
validate_live_inputs() {
  local setting
  local -a missing_settings=()
  local required_settings=(QUAY_NAMESPACE)
  for setting in "${required_settings[@]}"; do
    [[ -n "${!setting:-}" ]] || missing_settings+=("${setting}")
  done
  if ((${#missing_settings[@]} > 0)); then
    printf 'Missing external PoC inputs:\n' >&2
    printf '  - %s\n' "${missing_settings[@]}" >&2
    die "Set the Quay destination in config.env"
  fi
  [[ "${RHBK_ISSUER}" == https://* \
    && "${RHBK_SPIFFE_BUNDLE_ENDPOINT}" == https://* \
    && "${E2E_SUBJECT_OAUTH_ISSUER}" == https://* ]] || \
    die "RHBK identity endpoints must use HTTPS"
  [[ "${E2E_SUBJECT_OAUTH_ISSUER}" == "${RHBK_ISSUER}" ]] || \
    die "E2E_SUBJECT_OAUTH_ISSUER must match RHBK_ISSUER"
  [[ "${RHBK_SPIFFE_TRUST_DOMAIN}" == spiffe://* \
    && "${PRAXIS_REQUESTER_SPIFFE_ID}" == \
      "${RHBK_SPIFFE_TRUST_DOMAIN}/"* ]] || \
    die "requester SPIFFE ID must belong to the configured trust domain"
  [[ "${E2E_SKIP_IMAGE_BUILD}" == true \
    || "${E2E_SKIP_IMAGE_BUILD}" == false ]] || \
    die "E2E_SKIP_IMAGE_BUILD must be true or false"
  [[ "${SPIFFE_REGISTRATION_WAIT_SECONDS}" =~ ^[0-9]+$ ]] || \
    die "SPIFFE_REGISTRATION_WAIT_SECONDS must be an integer"
  ((SPIFFE_REGISTRATION_WAIT_SECONDS >= 5 \
    && SPIFFE_REGISTRATION_WAIT_SECONDS <= 240)) || \
    die "SPIFFE_REGISTRATION_WAIT_SECONDS must be between 5 and 240"
}

# Print the stage name before running one existing modular script.
run_stage() {
  local description="$1"
  shift
  printf '\n== %s ==\n' "${description}"
  "$@"
}

validate_live_inputs
run_stage "OpenShift preflight" "${SCRIPT_DIR}/00-preflight.sh"
run_stage "Render and validate local templates" \
  "${SCRIPT_DIR}/05-validate-local-assets.sh"
run_stage "Ensure the PoC namespace exists" "${SCRIPT_DIR}/10-namespace.sh"

realm_owner="$("${OC[@]}" get configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.owner}' 2>/dev/null || true)"
realm_status="$("${OC[@]}" get configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.status}' 2>/dev/null || true)"
realm_is_poc_owned=false
if [[ "${realm_owner}" == workflow-delegation-e2e \
  && "${realm_status}" == created ]]; then
  # The marker records what this PoC created, not what RHBK still has. A realm
  # removed outside the PoC leaves the marker behind, so confirm the realm is
  # actually serving before trusting it; otherwise drop the stale marker and
  # import again.
  realm_http_status="$(curl --silent --show-error --output /dev/null \
    --connect-timeout 5 --max-time 20 --write-out '%{http_code}' \
    "${RHBK_ISSUER}/.well-known/openid-configuration" || echo 000)"
  if [[ "${realm_http_status}" == 200 ]]; then
    realm_is_poc_owned=true
  else
    printf 'Ownership marker claims realm %s exists, but discovery returned ' \
      "${RHBK_REALM}" >&2
    printf '%s.\nTreating the marker as stale and importing the realm again.\n' \
      "${realm_http_status}" >&2
    "${OC[@]}" delete configmap workflow-delegation-realm-state \
      --namespace "${E2E_NAMESPACE}" --ignore-not-found >/dev/null
  fi
fi
if [[ "${realm_is_poc_owned}" == true ]]; then
  run_stage "Verify the existing PoC-owned RHBK realm" \
    "${SCRIPT_DIR}/30c-rhbk-verify.sh"
else
  run_stage "Record RHBK realm state before import" \
    "${SCRIPT_DIR}/30a-rhbk-backup.sh"
fi

run_stage "Prepare and publish required PoC images" \
  "${SCRIPT_DIR}/40-build-publish.sh"
run_stage "Verify SPIFFE workloads and JWT-SVID audiences" \
  "${SCRIPT_DIR}/15-spiffe-check.sh"
run_stage "Validate rendered workloads on the cluster" \
  "${SCRIPT_DIR}/20-workloads.sh" --dry-run

if [[ "${realm_is_poc_owned}" != true ]]; then
  run_stage "Import the absent PoC RHBK realm" \
    "${SCRIPT_DIR}/30b-rhbk-import.sh"
  run_stage "Verify the imported RHBK realm" \
    "${SCRIPT_DIR}/30c-rhbk-verify.sh"
fi
run_stage "Provision the ericsson-agent caller in RHBK" \
  "${SCRIPT_DIR}/30e-rhbk-ericsson-agent.sh"

run_stage "Deploy Praxis, Orchestrator, and both Agents" \
  "${SCRIPT_DIR}/20-workloads.sh"
run_stage "Check deployed routes and workloads" "${SCRIPT_DIR}/50-smoke.sh"
run_stage "Run the ericsson-agent full delegation flow" \
  "${SCRIPT_DIR}/60-full-a2a-flow.sh"
run_stage "Save redacted acceptance evidence" \
  "${SCRIPT_DIR}/70-evidence.sh"

printf '\nComplete live workflow delegation PoC passed.\n'
