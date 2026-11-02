#!/bin/bash
# Provision the isolated PoC caller and its test-only OAuth subject user.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"
# shellcheck source=rhbk-lib.sh
source "${SCRIPT_DIR}/rhbk-lib.sh"

rhbk_require_tools
check_namespace
for setting in E2E_SUBJECT_CLIENT_ID E2E_SUBJECT_USERNAME \
  E2E_SUBJECT_PASSWORD E2E_SUBJECT_OAUTH_AUDIENCE; do
  [[ -n "${!setting:-}" ]] || die "${setting} was not discovered"
done

temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
rhbk_login "${temp_dir}"

# Require the local scope created by the PoC realm import before adding the
# caller client. This keeps the workflow scope separate from the target role.
status="$(rhbk_request "${temp_dir}" GET \
  "/admin/realms/${RHBK_REALM}/client-scopes" "" \
  "${temp_dir}/client-scopes.json")" || die "client-scope lookup failed"
[[ "${status}" == 200 ]] || die "RHBK client-scope lookup failed"
jq -e 'any(.[]; .name == "agent.invoke")' \
  "${temp_dir}/client-scopes.json" >/dev/null || \
  die "the realm must define the agent.invoke client scope"

jq -n --arg client_id "${E2E_SUBJECT_CLIENT_ID}" '{
  clientId: $client_id,
  name: "Praxis workflow delegation E2E caller",
  enabled: true,
  protocol: "openid-connect",
  publicClient: true,
  standardFlowEnabled: false,
  directAccessGrantsEnabled: true,
  serviceAccountsEnabled: false,
  fullScopeAllowed: true,
  defaultClientScopes: ["basic", "agent.invoke", "profile"]
}' > "${temp_dir}/caller-client.json"
status="$(rhbk_request "${temp_dir}" GET \
  "/admin/realms/${RHBK_REALM}/clients?clientId=${E2E_SUBJECT_CLIENT_ID}" \
  "" "${temp_dir}/caller-client-list.json")" || \
  die "caller client lookup failed"
[[ "${status}" == 200 ]] || die "RHBK caller client lookup failed"
client_uuid="$(jq -r --arg client "${E2E_SUBJECT_CLIENT_ID}" \
  '[.[] | select(.clientId == $client)][0].id // empty' \
  "${temp_dir}/caller-client-list.json")"
if [[ -z "${client_uuid}" ]]; then
  status="$(rhbk_request "${temp_dir}" POST \
    "/admin/realms/${RHBK_REALM}/clients" \
    "${temp_dir}/caller-client.json" "${temp_dir}/create-client.json")" \
    || die "caller client creation failed"
  [[ "${status}" == 201 ]] || die "RHBK did not create the caller client"
  status="$(rhbk_request "${temp_dir}" GET \
    "/admin/realms/${RHBK_REALM}/clients?clientId=${E2E_SUBJECT_CLIENT_ID}" \
    "" "${temp_dir}/caller-client-list.json")" || \
    die "created caller client lookup failed"
  [[ "${status}" == 200 ]] || die "created caller client is unavailable"
  client_uuid="$(jq -er --arg client "${E2E_SUBJECT_CLIENT_ID}" \
    '.[] | select(.clientId == $client) | .id' \
    "${temp_dir}/caller-client-list.json")"
else
  status="$(rhbk_request "${temp_dir}" PUT \
    "/admin/realms/${RHBK_REALM}/clients/${client_uuid}" \
    "${temp_dir}/caller-client.json" "${temp_dir}/update-client.json")" \
    || die "caller client update failed"
  [[ "${status}" == 204 ]] || die "RHBK did not update the caller client"
fi

# Token_A must identify the Praxis requester as an audience for Standard
# Token Exchange. This mapper does not grant target roles or permissions.
jq -n --arg requester "${PRAXIS_CLIENT_ID}" '{
  name: "praxis-requester-audience",
  protocol: "openid-connect",
  protocolMapper: "oidc-audience-mapper",
  consentRequired: false,
  config: {
    "included.client.audience": $requester,
    "id.token.claim": "false",
    "access.token.claim": "true"
  }
}' > "${temp_dir}/audience-mapper.json"
status="$(rhbk_request "${temp_dir}" GET \
  "/admin/realms/${RHBK_REALM}/clients/${client_uuid}/protocol-mappers/models" \
  "" "${temp_dir}/mappers.json")" || die "caller mapper lookup failed"
[[ "${status}" == 200 ]] || die "RHBK caller mapper lookup failed"
mapper_uuid="$(jq -r \
  '[.[] | select(.name == "praxis-requester-audience")][0].id // empty' \
  "${temp_dir}/mappers.json")"
if [[ -n "${mapper_uuid}" ]]; then
  mapper_matches=false
  if jq -e --arg mapper_id "${mapper_uuid}" \
    --arg requester "${PRAXIS_CLIENT_ID}" '
    any(.[]; .id == $mapper_id and
      .config["included.client.audience"] == $requester and
      .config["id.token.claim"] == "false" and
      .config["access.token.claim"] == "true")
  ' "${temp_dir}/mappers.json" >/dev/null; then
    mapper_matches=true
  fi
  if [[ "${mapper_matches}" != true ]]; then
    mapper_path="/admin/realms/${RHBK_REALM}/clients/${client_uuid}"
    mapper_path+="/protocol-mappers/models/${mapper_uuid}"
    status="$(rhbk_request "${temp_dir}" PUT \
      "${mapper_path}" \
      "${temp_dir}/audience-mapper.json" "${temp_dir}/mapper-update.json")" \
      || die "caller audience mapper update failed"
    [[ "${status}" == 204 ]] || \
      die "RHBK did not update the audience mapper"
  fi
else
  mapper_path="/admin/realms/${RHBK_REALM}/clients/${client_uuid}"
  mapper_path+="/protocol-mappers/models"
  status="$(rhbk_request "${temp_dir}" POST \
    "${mapper_path}" \
    "${temp_dir}/audience-mapper.json" "${temp_dir}/mapper-create.json")" \
    || die "caller audience mapper creation failed"
  [[ "${status}" == 201 ]] || die "RHBK did not create the audience mapper"
fi

jq -n --arg username "${E2E_SUBJECT_USERNAME}" '{
  username: $username,
  email: "ericsson-agent@workflow-delegation.example",
  firstName: "Ericsson",
  lastName: "Agent",
  enabled: true,
  emailVerified: true,
  requiredActions: []
}' > "${temp_dir}/caller-user.json"
user_path="/admin/realms/${RHBK_REALM}/users?username="
user_path+="${E2E_SUBJECT_USERNAME}&exact=true"
status="$(rhbk_request "${temp_dir}" GET \
  "${user_path}" \
  "" "${temp_dir}/caller-user-list.json")" || die "caller user lookup failed"
[[ "${status}" == 200 ]] || die "RHBK caller user lookup failed"
user_uuid="$(jq -r --arg username "${E2E_SUBJECT_USERNAME}" \
  '[.[] | select(.username == $username)][0].id // empty' \
  "${temp_dir}/caller-user-list.json")"
if [[ -z "${user_uuid}" ]]; then
  status="$(rhbk_request "${temp_dir}" POST \
    "/admin/realms/${RHBK_REALM}/users" \
    "${temp_dir}/caller-user.json" "${temp_dir}/create-user.json")" || \
    die "caller user creation failed"
  [[ "${status}" == 201 ]] || die "RHBK did not create the caller user"
  status="$(rhbk_request "${temp_dir}" GET \
    "${user_path}" \
    "" "${temp_dir}/caller-user-list.json")" || \
    die "created caller user lookup failed"
  [[ "${status}" == 200 ]] || die "created caller user is unavailable"
  user_uuid="$(jq -er --arg username "${E2E_SUBJECT_USERNAME}" \
    '.[] | select(.username == $username) | .id' \
    "${temp_dir}/caller-user-list.json")"
else
  status="$(rhbk_request "${temp_dir}" PUT \
    "/admin/realms/${RHBK_REALM}/users/${user_uuid}" \
    "${temp_dir}/caller-user.json" "${temp_dir}/update-user.json")" || \
    die "caller user update failed"
  [[ "${status}" == 204 ]] || die "RHBK did not update the caller user"
fi
jq -n --arg password "${E2E_SUBJECT_PASSWORD}" '{
  type: "password",
  value: $password,
  temporary: false
}' > "${temp_dir}/caller-password.json"
status="$(rhbk_request "${temp_dir}" PUT \
  "/admin/realms/${RHBK_REALM}/users/${user_uuid}/reset-password" \
  "${temp_dir}/caller-password.json" "${temp_dir}/password-response.json")" \
  || die "caller password provisioning failed"
[[ "${status}" == 204 ]] || die "RHBK did not set the caller password"

secret_name=workflow-e2e-caller-credentials
if "${OC[@]}" get secret "${secret_name}" \
  --namespace "${E2E_NAMESPACE}" >/dev/null 2>&1; then
  secret_owner="$("${OC[@]}" get secret "${secret_name}" \
    --namespace "${E2E_NAMESPACE}" \
    -o jsonpath='{.metadata.labels.app\.kubernetes\.io/managed-by}')"
  [[ "${secret_owner}" == workflow-delegation-poc ]] || \
    die "existing caller Secret is not owned by this PoC"
fi
export E2E_SUBJECT_USERNAME E2E_SUBJECT_PASSWORD
python3 - "${temp_dir}/caller.env" <<'PY'
import os
import sys

with open(sys.argv[1], "w", encoding="utf-8") as output:
    for name in ("E2E_SUBJECT_USERNAME", "E2E_SUBJECT_PASSWORD"):
        value = os.environ[name]
        if "\n" in value or "\r" in value:
            raise SystemExit("caller credential contains a line break")
        output.write(f"{name}={value}\n")
PY
chmod 600 "${temp_dir}/caller.env"
"${OC[@]}" create secret generic "${secret_name}" \
  --from-env-file="${temp_dir}/caller.env" \
  --namespace "${E2E_NAMESPACE}" --dry-run=client -o yaml \
  > "${temp_dir}/caller-secret.yaml"
"${OC[@]}" label --local -f "${temp_dir}/caller-secret.yaml" \
  --overwrite app.kubernetes.io/managed-by=workflow-delegation-poc \
  -o yaml > "${temp_dir}/caller-secret-owned.yaml"
"${OC[@]}" apply -f "${temp_dir}/caller-secret-owned.yaml" >/dev/null
printf 'RHBK caller client, test user, and namespace Secret are ready.\n'
