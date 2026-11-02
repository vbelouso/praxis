#!/bin/bash
# Verify realm discovery and required clients through Keycloak Admin REST.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"
# shellcheck source=rhbk-lib.sh
source "${SCRIPT_DIR}/rhbk-lib.sh"

rhbk_require_tools
temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
rhbk_login "${temp_dir}"
rhbk_require_federated_jwt "${temp_dir}"
status="$(rhbk_request "${temp_dir}" GET "/admin/realms/${RHBK_REALM}" \
  "" "${temp_dir}/realm.json")" || die "realm verification request failed"
[[ "${status}" == 200 ]] || die "the configured RHBK realm is unavailable"
jq -e --arg realm "${RHBK_REALM}" '.realm == $realm and .enabled == true' \
  "${temp_dir}/realm.json" >/dev/null || \
  die "realm metadata does not match the PoC"

for client in "${PRAXIS_CLIENT_ID}" agent-a agent-b; do
  status="$(rhbk_request "${temp_dir}" GET \
    "/admin/realms/${RHBK_REALM}/clients?clientId=${client}" \
    "" "${temp_dir}/client.json")" || die "client lookup failed"
  [[ "${status}" == 200 ]] || die "Keycloak client lookup failed"
  jq -e --arg client "${client}" \
    'any(.[]; .clientId == $client and .enabled == true)' \
    "${temp_dir}/client.json" >/dev/null || \
    die "required realm client is missing or disabled: ${client}"
done

status="$(rhbk_request "${temp_dir}" GET \
  "/admin/realms/${RHBK_REALM}/clients?clientId=${PRAXIS_CLIENT_ID}" \
  "" "${temp_dir}/requester-list.json")" || die "requester lookup failed"
requester_uuid="$(jq -er --arg client "${PRAXIS_CLIENT_ID}" \
  '.[] | select(.clientId == $client) | .id' \
  "${temp_dir}/requester-list.json")" || \
  die "the configured requester client is missing"
status="$(rhbk_request "${temp_dir}" GET \
  "/admin/realms/${RHBK_REALM}/clients/${requester_uuid}" \
  "" "${temp_dir}/requester.json")" || \
  die "requester configuration lookup failed"
[[ "${status}" == 200 ]] || die "requester client configuration is unavailable"
jq -e --arg client "${PRAXIS_CLIENT_ID}" \
  --arg spiffe_id "${PRAXIS_REQUESTER_SPIFFE_ID}" \
  '.clientId == $client and
   .clientAuthenticatorType == "federated-jwt" and
   .attributes["jwt.credential.issuer"] == "spiffe" and
   .attributes["jwt.credential.sub"] == $spiffe_id and
   .attributes["standard.token.exchange.enabled"] == "true" and
   .attributes["standard.token.exchange.enableRefreshRequestedTokenType"] ==
     "SAME_SESSION"' \
  "${temp_dir}/requester.json" >/dev/null || \
  die "requester FCA or token-exchange settings do not match the PoC template"

discovery="https://${KEYCLOAK_ROUTE}/realms/${RHBK_REALM}"
discovery+="/.well-known/openid-configuration"
curl --silent --show-error --fail --connect-timeout 5 --max-time 20 \
  "${discovery}" | jq -e --arg issuer "${RHBK_ISSUER}" \
  '.issuer == $issuer and
   (.token_endpoint | startswith($issuer))' >/dev/null || \
  die "RHBK discovery metadata does not match the configured issuer"
printf 'Realm metadata, required clients, and HTTPS discovery passed.\n'
