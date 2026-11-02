#!/bin/bash
# Shared Keycloak Admin REST helpers for the scripted realm modules.

set -euo pipefail

# Check local tools and rendered settings required by Admin REST calls.
rhbk_require_tools() {
  for tool in curl jq python3; do
    command -v "${tool}" >/dev/null || die "${tool} is required"
  done
  : "${KEYCLOAK_ROUTE:?Set KEYCLOAK_ROUTE}"
  : "${KEYCLOAK_ADMIN_USERNAME:?Run discover-config.sh first}"
  : "${KEYCLOAK_ADMIN_PASSWORD:?Run discover-config.sh first}"
  : "${RHBK_REALM:?Set RHBK_REALM}"
}

# Create a short-lived local Admin REST session without printing credentials.
rhbk_login() {
  local temp_dir="$1"
  local token_response admin_token token_url
  export E2E_ADMIN_USERNAME E2E_ADMIN_PASSWORD
  E2E_ADMIN_USERNAME="${KEYCLOAK_ADMIN_USERNAME}"
  E2E_ADMIN_PASSWORD="${KEYCLOAK_ADMIN_PASSWORD}"
  python3 - "${temp_dir}/token.form" <<'PY'
import os
import sys
import urllib.parse

form = urllib.parse.urlencode({
    "grant_type": "password",
    "client_id": "admin-cli",
    "username": os.environ["E2E_ADMIN_USERNAME"],
    "password": os.environ["E2E_ADMIN_PASSWORD"],
})
with open(sys.argv[1], "w", encoding="utf-8") as output:
    output.write(form)
PY
  chmod 600 "${temp_dir}/token.form"
  token_url="https://${KEYCLOAK_ROUTE}/realms/master"
  token_url+="/protocol/openid-connect/token"
  token_response="$(curl --silent --show-error --connect-timeout 5 \
    --max-time 30 \
    --header 'Content-Type: application/x-www-form-urlencoded' \
    --data-binary "@${temp_dir}/token.form" \
    "${token_url}")" || \
    die "Keycloak Admin REST authentication request failed"
  admin_token="$(jq -er \
    '.access_token | select(type == "string" and length > 0)' \
    <<< "${token_response}")" || die "Keycloak Admin REST authentication failed"
  printf 'Authorization: Bearer %s\nAccept: application/json\n' \
    "${admin_token}" > "${temp_dir}/admin.headers"
  chmod 600 "${temp_dir}/admin.headers"
  unset E2E_ADMIN_USERNAME E2E_ADMIN_PASSWORD
  unset token_response admin_token
}

# Call one Admin REST endpoint and save its body without printing it.
rhbk_request() {
  local temp_dir="$1"
  local method="$2"
  local path="$3"
  local body_file="${4:-}"
  local response_file="$5"
  local request_args=(--silent --show-error --connect-timeout 5 --max-time 30
    --request "${method}" --header "@${temp_dir}/admin.headers"
    --output "${response_file}" --write-out '%{http_code}')
  if [[ -n "${body_file}" ]]; then
    request_args+=(--header 'Content-Type: application/json'
      --data-binary "@${body_file}")
  fi
  curl "${request_args[@]}" "https://${KEYCLOAK_ROUTE}${path}"
}

# Fail unless the configured RHBK runtime exposes the FCA provider. The Admin
# REST endpoint returns an array of provider metadata; serverinfo has a
# different providers map and is not a reliable source for this check.
rhbk_require_federated_jwt() {
  local temp_dir="$1"
  local status
  local response_file="${temp_dir}/client-authenticator-providers.json"
  local provider_path="/admin/realms/master/authentication/"
  provider_path+="client-authenticator-providers"
  status="$(rhbk_request "${temp_dir}" GET "${provider_path}" \
    "" "${response_file}")" || \
    die "RHBK client-authenticator provider lookup failed"
  [[ "${status}" == 200 ]] || \
    die "RHBK did not return client-authenticator providers"
  jq -e 'type == "array" and
    any(.[]?; .id == "federated-jwt")' "${response_file}" \
    >/dev/null 2>&1 || \
    die "the federated-jwt client authenticator is unavailable"
}
