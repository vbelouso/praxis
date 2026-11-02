#!/bin/bash
# Create the isolated Praxis realm from the reviewed local JSON template.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"
# shellcheck source=rhbk-lib.sh
source "${SCRIPT_DIR}/rhbk-lib.sh"

rhbk_require_tools
backup_file="${E2E_EVIDENCE_DIR:-${ASSET_DIR}/evidence}/realm-preflight.json"
[[ -s "${backup_file}" ]] || die "run 30a-rhbk-backup.sh before importing"
jq -e --arg realm "${RHBK_REALM}" \
  '.realm == $realm and .target_realm_existed == false' \
  "${backup_file}" >/dev/null || \
  die "the saved preflight does not authorize a create-only realm import"

for value in RHBK_SPIFFE_TRUST_DOMAIN RHBK_SPIFFE_BUNDLE_ENDPOINT \
  PRAXIS_REQUESTER_SPIFFE_ID PRAXIS_CLIENT_ID; do
  [[ -n "${!value:-}" ]] || die "Set ${value} before importing the realm"
done
[[ "${RHBK_ISSUER}" == https://* \
  && "${RHBK_SPIFFE_BUNDLE_ENDPOINT}" == https://* ]] || \
  die "RHBK issuer and SPIFFE bundle endpoint must use HTTPS"
[[ "${RHBK_SPIFFE_TRUST_DOMAIN}" == spiffe://* \
  && "${PRAXIS_REQUESTER_SPIFFE_ID}" == \
    "${RHBK_SPIFFE_TRUST_DOMAIN}/"* ]] || \
  die "requester SPIFFE ID must belong to the configured trust domain"

temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
envsubst < "${ASSET_DIR}/config/praxis-realm.json.tmpl" \
  > "${temp_dir}/realm.json"
jq -e . "${temp_dir}/realm.json" >/dev/null || \
  die "realm template is invalid JSON"
chmod 600 "${temp_dir}/realm.json"
rhbk_login "${temp_dir}"

rhbk_require_federated_jwt "${temp_dir}"

state_name=workflow-delegation-realm-state
state_owner="$("${OC[@]}" get configmap "${state_name}" \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.owner}' 2>/dev/null || true)"
state_status="$("${OC[@]}" get configmap "${state_name}" \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.status}' 2>/dev/null || true)"
status="$(rhbk_request "${temp_dir}" GET "/admin/realms/${RHBK_REALM}" \
  "" "${temp_dir}/existing.json")" || die "realm existence check failed"
if [[ "${status}" == 200 && "${state_owner}" == workflow-delegation-e2e \
  && "${state_status}" == created ]]; then
  printf 'Realm already exists and is owned by this PoC; import skipped.\n'
  exit 0
fi
[[ "${status}" == 404 && ( -z "${state_owner}" \
  || ( "${state_owner}" == workflow-delegation-e2e \
    && "${state_status}" == pending ) ) ]] || \
  die "realm or ownership marker changed after backup; no import was attempted"

"${OC[@]}" create configmap "${state_name}" \
  --from-literal=owner=workflow-delegation-e2e \
  --from-literal=status=pending --namespace "${E2E_NAMESPACE}" \
  --dry-run=client -o yaml | "${OC[@]}" apply -f - >/dev/null

status="$(rhbk_request "${temp_dir}" POST /admin/realms \
  "${temp_dir}/realm.json" "${temp_dir}/import-response.json")" || \
  die "realm import request failed"
if [[ "${status}" != 201 ]]; then
  "${OC[@]}" delete configmap "${state_name}" --namespace "${E2E_NAMESPACE}" \
    --ignore-not-found >/dev/null
  die "Keycloak did not create the Praxis realm; inspect the redacted status"
fi
"${OC[@]}" patch configmap "${state_name}" --namespace "${E2E_NAMESPACE}" \
  --type merge -p '{"data":{"status":"created"}}' >/dev/null
printf 'Created realm %s from the versioned PoC import.\n' "${RHBK_REALM}"
