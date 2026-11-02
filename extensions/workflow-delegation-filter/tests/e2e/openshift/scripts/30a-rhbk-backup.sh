#!/bin/bash
# Record the target realm state before any realm import.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"
# shellcheck source=rhbk-lib.sh
source "${SCRIPT_DIR}/rhbk-lib.sh"

rhbk_require_tools
evidence_dir="${E2E_EVIDENCE_DIR:-${ASSET_DIR}/evidence}"
mkdir -p "${evidence_dir}"
chmod 700 "${evidence_dir}"
temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
rhbk_login "${temp_dir}"

realm_path="/admin/realms/${RHBK_REALM}"
status="$(rhbk_request "${temp_dir}" GET "${realm_path}" \
  "" "${temp_dir}/realm.json")" || die "realm preflight request failed"
case "${status}" in
  404)
    jq -n --arg realm "${RHBK_REALM}" --arg timestamp "$(date -u +%FT%TZ)" \
      '{realm:$realm,target_realm_existed:false,checked_at:$timestamp}' \
      > "${evidence_dir}/realm-preflight.json"
    printf 'Target realm is absent; create-only import can proceed.\n'
    ;;
  200)
    chmod 600 "${temp_dir}/realm.json"
    cp "${temp_dir}/realm.json" "${evidence_dir}/realm-existing-export.json"
    chmod 600 "${evidence_dir}/realm-existing-export.json"
    die "target realm exists; review its backup and rollback before import"
    ;;
  *)
    die "Keycloak Admin REST returned an unexpected preflight status"
    ;;
esac
