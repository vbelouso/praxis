#!/bin/bash
# Check access and required permissions before changing the cluster.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
if [[ "${E2E_SKIP_IMAGE_BUILD:-false}" != true ]]; then
  registry="${QUAY_REGISTRY:-quay.io}"
  if ! podman_auth_file "${registry}" >/dev/null; then
    pull_secret_name="${QUAY_PULL_SECRET_NAME:-workflow-delegation-quay}"
    pull_secret_owner="$("${OC[@]}" get secret "${pull_secret_name}" \
      --namespace "${E2E_NAMESPACE}" \
      -o jsonpath='{.metadata.labels.app\.kubernetes\.io/managed-by}' \
      2>/dev/null || true)"
    [[ "${pull_secret_owner}" == workflow-delegation-poc ]] || \
      die "log in to ${registry} or provide the existing PoC pull Secret"
    printf 'Using the existing PoC Quay pull Secret for image publishing.\n'
  fi
fi
printf 'Checking OpenShift context: %s\n' "${E2E_CONTEXT}"
"${OC[@]}" get --raw=/readyz >/dev/null || \
  die "OpenShift API is not ready or this context is unreachable"

if ! "${OC[@]}" get namespace "${E2E_NAMESPACE}" >/dev/null 2>&1; then
  can_create_namespace="$("${OC[@]}" auth can-i create namespaces)"
  [[ "${can_create_namespace}" == yes ]] || \
    die "the current identity cannot create the missing namespace"
fi

for tool in curl jq envsubst; do
  command -v "${tool}" >/dev/null || die "${tool} is required"
done
[[ -n "${KEYCLOAK_NAMESPACE:-}" && -n "${KEYCLOAK_ROUTE:-}" ]] || \
  die "configure KEYCLOAK_NAMESPACE and KEYCLOAK_ROUTE"
"${OC[@]}" get route --namespace "${KEYCLOAK_NAMESPACE}" -o json | \
  jq -e --arg host "${KEYCLOAK_ROUTE}" \
    'any(.items[]; .spec.host == $host)' >/dev/null || \
  die "the configured Keycloak Route is not visible in its namespace"
"${OC[@]}" get csidriver csi.spiffe.io >/dev/null || \
  die "the installed SPIFFE CSI driver is not visible"
"${OC[@]}" get namespace "${E2E_NAMESPACE}" >/dev/null 2>&1 || \
  printf 'Namespace %s will be created by the unified runner.\n' \
    "${E2E_NAMESPACE}"

printf 'Preflight passed for namespace %s.\n' "${E2E_NAMESPACE}"
