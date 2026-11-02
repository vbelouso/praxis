#!/bin/bash
# Delete only the realm created by this PoC, after explicit confirmation.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"
# shellcheck source=rhbk-lib.sh
source "${SCRIPT_DIR}/rhbk-lib.sh"

rhbk_require_tools
[[ "${1:-}" == --confirm-delete-created-realm ]] || \
  die "Pass --confirm-delete-created-realm to remove only the PoC-owned realm"
owner="$("${OC[@]}" get configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.owner}' 2>/dev/null || true)"
status_marker="$("${OC[@]}" get configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.data.status}' 2>/dev/null || true)"
[[ "${owner}" == workflow-delegation-e2e \
  && "${status_marker}" == created ]] || \
  die "the PoC ownership marker does not authorize realm deletion"

temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
rhbk_login "${temp_dir}"
status="$(rhbk_request "${temp_dir}" DELETE "/admin/realms/${RHBK_REALM}" \
  "" "${temp_dir}/delete-response.json")" || die "realm deletion request failed"
[[ "${status}" == 204 || "${status}" == 404 ]] || \
  die "Keycloak did not delete the PoC realm"
"${OC[@]}" delete configmap workflow-delegation-realm-state \
  --namespace "${E2E_NAMESPACE}" --ignore-not-found >/dev/null
printf 'Removed PoC-owned realm %s and its ownership marker.\n' "${RHBK_REALM}"
