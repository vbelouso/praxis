#!/bin/bash
# Discover cluster-owned PoC settings and refresh the local config file.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ASSET_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd -- "${ASSET_DIR}/../../../../.." && pwd)"
CONFIG_FILE="${E2E_CONFIG:-${ASSET_DIR}/config.env}"
EXAMPLE_FILE="${ASSET_DIR}/config.env.example"

if [[ -f "${CONFIG_FILE}" ]]; then
  # The generated file also preserves the few operator-supplied inputs.
  # shellcheck source=/dev/null
  source "${CONFIG_FILE}"
else
  # Start from secret-free defaults on the first run.
  # shellcheck source=/dev/null
  source "${EXAMPLE_FILE}"
fi

for tool in oc jq git; do
  command -v "${tool}" >/dev/null || {
    printf 'error: %s is required for configuration discovery\n' \
      "${tool}" >&2
    exit 1
  }
done

# Prefer the connected cluster context so a stale file cannot select another.
E2E_CONTEXT="$(oc config current-context)"
[[ -n "${E2E_CONTEXT}" ]] || {
  printf 'error: no current OpenShift context is configured\n' >&2
  exit 1
}
OC=(oc --context "${E2E_CONTEXT}")
"${OC[@]}" get --raw=/readyz >/dev/null || {
  printf 'error: the current OpenShift context is not reachable\n' >&2
  exit 1
}

E2E_NAMESPACE="daboogie-praxis"
E2E_APPS_DOMAIN="$("${OC[@]}" get ingress.config/cluster \
  -o jsonpath='{.spec.domain}')"
[[ -n "${E2E_APPS_DOMAIN}" ]] || {
  printf 'error: could not discover the OpenShift apps domain\n' >&2
  exit 1
}

KEYCLOAK_NAMESPACE="$("${OC[@]}" get routes -A -o json | jq -er '
  [.items[] | select(.metadata.name == "keycloak")]
  | if length == 1 then .[0].metadata.namespace
    else error("expected one Route named keycloak") end')"
KEYCLOAK_ROUTE="$("${OC[@]}" get route keycloak \
  --namespace "${KEYCLOAK_NAMESPACE}" -o jsonpath='{.spec.host}')"
[[ -n "${KEYCLOAK_ROUTE}" ]] || {
  printf 'error: could not discover the Keycloak Route\n' >&2
  exit 1
}

# Follow the running Keycloak Deployment's exact bootstrap-admin Secret refs;
# never guess from generic Secret key names in the namespace.
keycloak_deployment="$("${OC[@]}" get deployment keycloak \
  --namespace "${KEYCLOAK_NAMESPACE}" -o json)" || {
  printf 'error: could not read the Keycloak Deployment\n' >&2
  exit 1
}
username_ref="$(jq -cer '
  [.spec.template.spec.containers[]?.env[]?
    | select(.name == "KC_BOOTSTRAP_ADMIN_USERNAME")
    | .valueFrom.secretKeyRef // empty]
  | if length == 1 then .[0]
    else error("expected one bootstrap-admin username Secret reference") end
' <<< "${keycloak_deployment}")" || exit 1
password_ref="$(jq -cer '
  [.spec.template.spec.containers[]?.env[]?
    | select(.name == "KC_BOOTSTRAP_ADMIN_PASSWORD")
    | .valueFrom.secretKeyRef // empty]
  | if length == 1 then .[0]
    else error("expected one bootstrap-admin password Secret reference") end
' <<< "${keycloak_deployment}")" || exit 1
KEYCLOAK_ADMIN_SECRET="$(jq -er '.name' <<< "${username_ref}")"
KEYCLOAK_ADMIN_USERNAME_KEY="$(jq -er '.key' <<< "${username_ref}")"
password_secret="$(jq -er '.name' <<< "${password_ref}")"
KEYCLOAK_ADMIN_PASSWORD_KEY="$(jq -er '.key' <<< "${password_ref}")"
[[ "${KEYCLOAK_ADMIN_SECRET}" == "${password_secret}" ]] || {
  printf 'error: bootstrap-admin credentials must use one Secret\n' >&2
  exit 1
}
keycloak_admin_secret="$("${OC[@]}" get secret \
  "${KEYCLOAK_ADMIN_SECRET}" --namespace "${KEYCLOAK_NAMESPACE}" -o json)" || {
  printf 'error: the Keycloak bootstrap-admin Secret is unavailable\n' >&2
  exit 1
}
jq -e --arg username_key "${KEYCLOAK_ADMIN_USERNAME_KEY}" \
  --arg password_key "${KEYCLOAK_ADMIN_PASSWORD_KEY}" '
  (.data | has($username_key) and has($password_key))
' <<< "${keycloak_admin_secret}" >/dev/null || {
  printf 'error: Keycloak admin Secret keys do not match\n' >&2
  exit 1
}
KEYCLOAK_ADMIN_USERNAME="$(jq -er --arg key \
  "${KEYCLOAK_ADMIN_USERNAME_KEY}" \
  '.data[$key] | @base64d | select(length > 0)' \
  <<< "${keycloak_admin_secret}")" || {
  printf 'error: the Keycloak admin username is empty or invalid\n' >&2
  exit 1
}
KEYCLOAK_ADMIN_PASSWORD="$(jq -er --arg key \
  "${KEYCLOAK_ADMIN_PASSWORD_KEY}" \
  '.data[$key] | @base64d | select(length > 0)' \
  <<< "${keycloak_admin_secret}")" || {
  printf 'error: the Keycloak admin password is empty or invalid\n' >&2
  exit 1
}
unset keycloak_admin_secret keycloak_deployment username_ref password_ref
unset password_secret

spire_namespace="$("${OC[@]}" get statefulsets -A -o json | jq -er '
  [.items[] | select(.metadata.name == "spire-server")]
  | if length == 1 then .[0].metadata.namespace
    else error("expected one SPIRE Server StatefulSet") end')"
spire_config="$("${OC[@]}" get configmap spire-server \
  --namespace "${spire_namespace}" -o json | jq -er \
  '.data["server.conf"] | fromjson')"
spiffe_trust_domain="$(jq -er '.server.trust_domain' <<<"${spire_config}")"
spiffe_issuer="$(jq -er '.server.jwt_issuer' <<<"${spire_config}")"
[[ "${spiffe_issuer}" == https://* ]] || {
  printf 'error: SPIRE JWT issuer must use HTTPS\n' >&2
  exit 1
}

# Confirm that the installed default policy derives IDs from namespace/SA.
expected_spiffe_template="spiffe://{{ .TrustDomain }}/ns/"
expected_spiffe_template+="{{ .PodMeta.Namespace }}/sa/"
expected_spiffe_template+="{{ .PodSpec.ServiceAccountName }}"
"${OC[@]}" get clusterspiffeid -o json | jq -e \
  --arg template "${expected_spiffe_template}" '
  any(.items[];
    .spec.spiffeIDTemplate == $template)' \
  >/dev/null || {
  printf 'error: unexpected SPIFFE ID template: %s\n' \
    "${expected_spiffe_template}" >&2
  exit 1
}

RHBK_REALM="${RHBK_REALM:-praxis}"
RHBK_ISSUER="https://${KEYCLOAK_ROUTE}/realms/${RHBK_REALM}"
RHBK_SPIFFE_TRUST_DOMAIN="spiffe://${spiffe_trust_domain}"
RHBK_SPIFFE_BUNDLE_ENDPOINT="${spiffe_issuer%/}/keys"
default_audience="praxis-workflow-"
default_audience+="delegation"
PRAXIS_JWT_SVID_AUDIENCE="${PRAXIS_JWT_SVID_AUDIENCE:-${default_audience}}"
PRAXIS_CLIENT_ID="${PRAXIS_CLIENT_ID:-rh-orchestrator}"
pod_identity_prefix="${RHBK_SPIFFE_TRUST_DOMAIN}/ns/${E2E_NAMESPACE}/sa"
PRAXIS_REQUESTER_SPIFFE_ID="${pod_identity_prefix}/praxis-workflow-delegation"
ORCHESTRATOR_SPIFFE_ID="${pod_identity_prefix}/workflow-orchestrator"
ERICSSON_AGENT_SPIFFE_ID="${pod_identity_prefix}/ericsson-agent"
QUAY_REGISTRY="${QUAY_REGISTRY:-quay.io}"
QUAY_PULL_SECRET_NAME="${QUAY_PULL_SECRET_NAME:-workflow-delegation-quay}"
if [[ "${QUAY_NAMESPACE:-}" == replace-with-your-quay-namespace ]]; then
  QUAY_NAMESPACE=""
fi
QUAY_NAMESPACE="${QUAY_NAMESPACE:-}"
E2E_SKIP_IMAGE_BUILD="${E2E_SKIP_IMAGE_BUILD:-false}"
SPIFFE_REGISTRATION_WAIT_SECONDS="${SPIFFE_REGISTRATION_WAIT_SECONDS:-120}"
# Derive the Praxis tag from the commit plus any uncommitted change, so a
# modified working tree never reuses the tag of the clean commit it is based
# on. A stored value is not reused: it would pin the tag to an earlier build.
E2E_IMAGE_TAG="$(git -C "${REPO_ROOT}" rev-parse --short HEAD)"
# Only the sources compiled into the Praxis image affect its tag. Documentation,
# scripts and templates must not change it: a docs edit would otherwise derive a
# tag that was never built and published.
# ':(glob)' is required: in a bare pathspec '*' also matches '/', which would
# sweep in the A2A test application and the documentation while missing the
# extension's own sources.
praxis_image_paths=(
  crates
  Cargo.toml Cargo.lock rust-toolchain.toml
  ':(glob)extensions/*/src/**'
  ':(glob)extensions/*/Cargo.toml'
  ':(glob)extensions/*/tests/e2e/openshift/Containerfile.workflow-delegation'
)
praxis_diff="$(git -C "${REPO_ROOT}" diff HEAD -- "${praxis_image_paths[@]}")"
if [[ -n "${praxis_diff}" ]]; then
  E2E_IMAGE_TAG+="-dirty$(printf '%s' "${praxis_diff}" | sha256sum | cut -c1-8)"
fi
E2E_SUBJECT_OAUTH_ISSUER="${RHBK_ISSUER}"
E2E_SUBJECT_OAUTH_AUDIENCE="${PRAXIS_CLIENT_ID}"
E2E_SUBJECT_CLIENT_ID="workflow-e2e-caller"
E2E_SUBJECT_USERNAME="${E2E_SUBJECT_USERNAME:-ericsson-agent}"
if [[ -z "${E2E_SUBJECT_PASSWORD:-}" ]]; then
  E2E_SUBJECT_PASSWORD="$(python3 -c \
    'import secrets; print(secrets.token_urlsafe(32))')"
fi
E2E_CAPTURE_TOKENS="${E2E_CAPTURE_TOKENS:-false}"
A2A_APP_DIR="${ASSET_DIR}/../app"
E2E_A2A_IMAGE_TAG="a2a-$(sha256sum \
  "${A2A_APP_DIR}/src/main.rs" "${A2A_APP_DIR}/Cargo.toml" \
  "${A2A_APP_DIR}/Cargo.lock" "${A2A_APP_DIR}/Containerfile" \
  | sha256sum | cut -c1-12)"

git -C "${REPO_ROOT}" check-ignore --quiet "${CONFIG_FILE}" || {
  printf 'error: refusing to write credentials to a non-ignored config file\n' \
    >&2
  exit 1
}

umask 077
temp_file="$(mktemp "${CONFIG_FILE}.XXXXXX")"
trap 'rm -f "${temp_file}"' EXIT
{
  printf '# Generated from the current OpenShift context.\n'
  printf '# Contains Keycloak admin credentials\n'
  printf '# extracted from the live Secret.\n'
  printf '# Keep this ignored file private; do not commit or print it.\n'
  printf '# Edit only the external inputs at the bottom of this file.\n'
  for setting in E2E_CONTEXT E2E_NAMESPACE E2E_APPS_DOMAIN \
    E2E_IMAGE_TAG E2E_A2A_IMAGE_TAG E2E_SKIP_IMAGE_BUILD \
    E2E_CAPTURE_TOKENS \
    SPIFFE_REGISTRATION_WAIT_SECONDS \
    QUAY_PULL_SECRET_NAME \
    KEYCLOAK_NAMESPACE KEYCLOAK_ROUTE KEYCLOAK_ADMIN_USERNAME \
    KEYCLOAK_ADMIN_PASSWORD RHBK_REALM \
    RHBK_ISSUER RHBK_SPIFFE_TRUST_DOMAIN RHBK_SPIFFE_BUNDLE_ENDPOINT \
    PRAXIS_JWT_SVID_AUDIENCE PRAXIS_CLIENT_ID \
    PRAXIS_REQUESTER_SPIFFE_ID ORCHESTRATOR_SPIFFE_ID \
    ERICSSON_AGENT_SPIFFE_ID \
    E2E_SUBJECT_OAUTH_ISSUER E2E_SUBJECT_OAUTH_AUDIENCE \
    E2E_SUBJECT_CLIENT_ID E2E_SUBJECT_USERNAME E2E_SUBJECT_PASSWORD \
    QUAY_REGISTRY QUAY_NAMESPACE; do
    printf '%s=%q\n' "${setting}" "${!setting:-}"
  done
} >"${temp_file}"
chmod 600 "${temp_file}"
mv "${temp_file}" "${CONFIG_FILE}"
trap - EXIT
unset KEYCLOAK_ADMIN_USERNAME KEYCLOAK_ADMIN_PASSWORD
unset KEYCLOAK_ADMIN_SECRET KEYCLOAK_ADMIN_USERNAME_KEY
unset KEYCLOAK_ADMIN_PASSWORD_KEY

printf 'Generated %s from current context %s.\n' \
  "${CONFIG_FILE}" "${E2E_CONTEXT}"
