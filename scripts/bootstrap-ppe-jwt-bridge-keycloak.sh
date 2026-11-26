#!/bin/bash

# Create the Keycloak realm used by the Praxis PPE JWT bridge.
#
# The script is idempotent: it skips import when the realm already exists.
#
# Optional environment:
#   KEYCLOAK_NAMESPACE   Namespace of the existing Keycloak deployment.
#   KEYCLOAK_DEPLOYMENT  Keycloak Deployment name.
#   REALM_FILE           Path to the realm import JSON.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT

KEYCLOAK_NAMESPACE="${KEYCLOAK_NAMESPACE:-daboogie-keycloak}"
KEYCLOAK_DEPLOYMENT="${KEYCLOAK_DEPLOYMENT:-keycloak}"
REALM_FILE="${REALM_FILE:-${ROOT}/charts/praxis-ppe-jwt-bridge/files/keycloak-realm.json}"
readonly KEYCLOAK_NAMESPACE
readonly KEYCLOAK_DEPLOYMENT
readonly REALM_FILE

if [[ ! -f "${REALM_FILE}" ]]; then
  echo "error: realm file not found: ${REALM_FILE}" >&2
  exit 1
fi

if oc exec -n "${KEYCLOAK_NAMESPACE}" deployment/"${KEYCLOAK_DEPLOYMENT}" -- \
  sh -c '/opt/keycloak/bin/kcadm.sh get realms/ppe-jwt-bridge \
    --no-config \
    --server http://localhost:8080 \
    --realm master \
    --user "$KC_BOOTSTRAP_ADMIN_USERNAME" \
    --password "$KC_BOOTSTRAP_ADMIN_PASSWORD"' >/dev/null 2>&1; then
  echo "Keycloak realm ppe-jwt-bridge already exists"
  exit 0
fi

oc exec -i -n "${KEYCLOAK_NAMESPACE}" deployment/"${KEYCLOAK_DEPLOYMENT}" -- \
  sh -c '/opt/keycloak/bin/kcadm.sh create realms \
    --no-config \
    --server http://localhost:8080 \
    --realm master \
    --user "$KC_BOOTSTRAP_ADMIN_USERNAME" \
    --password "$KC_BOOTSTRAP_ADMIN_PASSWORD" \
    -f -' < "${REALM_FILE}"

echo "Created Keycloak realm ppe-jwt-bridge"
