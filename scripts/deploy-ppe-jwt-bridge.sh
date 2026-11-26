#!/bin/bash

# Build, publish, deploy, and test the Praxis PPE JWT bridge on OpenShift.
#
# Optional environment:
#   TAG                   Image tag; defaults to the current Git commit.
#   IMAGE_REPOSITORY      Quay repository name; defaults to praxis-jwt-bridge.
#   QUAY_NAMESPACE        Quay namespace; defaults to vbelouso.
#   IMAGE                 Full image reference; overrides repository and tag.
#   NAMESPACE             OpenShift namespace; defaults to ppe-jwt-bridge.
#   KEYCLOAK_NAMESPACE    Namespace of the existing Keycloak; defaults to daboogie-keycloak.
#   KEYCLOAK_ROUTE        Keycloak Route name; defaults to keycloak.
#   APPS_DOMAIN           OpenShift apps domain; autodetected when unset.
#   ROUTE_HOST            Route hostname; defaults to <namespace>.<apps domain>.
#   KEYCLOAK_ISSUER       Issuer URL; derived from the Keycloak Route when unset.
#   REALM                 Keycloak realm; defaults to ppe-jwt-bridge.
#   DOWNSTREAM_AUDIENCE   Downstream audience; defaults to ppe-downstream.
#   VALUES_FILE           Helm values file; defaults to the chart example.
#   SKIP_BUILD            Set to 1 to skip building the image.
#   SKIP_PUSH             Set to 1 to skip pushing the image.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT
readonly IMAGE_REPOSITORY="${IMAGE_REPOSITORY:-praxis-jwt-bridge}"
readonly QUAY_NAMESPACE="${QUAY_NAMESPACE:-vbelouso}"
readonly NAMESPACE="${NAMESPACE:-ppe-jwt-bridge}"
readonly KEYCLOAK_NAMESPACE="${KEYCLOAK_NAMESPACE:-daboogie-keycloak}"
readonly KEYCLOAK_ROUTE="${KEYCLOAK_ROUTE:-keycloak}"
readonly REALM="${REALM:-ppe-jwt-bridge}"
readonly DOWNSTREAM_AUDIENCE="${DOWNSTREAM_AUDIENCE:-ppe-downstream}"
readonly VALUES_FILE="${VALUES_FILE:-charts/praxis-ppe-jwt-bridge/values.example.yaml}"
readonly CHART_DIR="charts/praxis-ppe-jwt-bridge"
readonly TAG="${TAG:-$(git -C "${ROOT}" rev-parse HEAD)}"
readonly IMAGE="${IMAGE:-quay.io/${QUAY_NAMESPACE}/${IMAGE_REPOSITORY}:${TAG}}"

if [[ -z "${APPS_DOMAIN:-}" ]]; then
  APPS_DOMAIN="$(oc get ingress.config.openshift.io cluster \
    -o jsonpath='{.spec.domain}')"
fi

readonly ROUTE_HOST="${ROUTE_HOST:-${NAMESPACE}.${APPS_DOMAIN}}"
readonly KEYCLOAK_URL="${KEYCLOAK_URL:-https://$(oc get route "${KEYCLOAK_ROUTE}" -n "${KEYCLOAK_NAMESPACE}" -o jsonpath='{.spec.host}')}"
readonly KEYCLOAK_ISSUER="${KEYCLOAK_ISSUER:-${KEYCLOAK_URL}/realms/${REALM}}"

cd "${ROOT}"

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
  make image IMAGE_REPOSITORY="${IMAGE_REPOSITORY}" TAG="${TAG}"
fi

if [[ "${SKIP_PUSH:-0}" != "1" ]]; then
  make push IMAGE_REPOSITORY="${IMAGE_REPOSITORY}" TAG="${TAG}"
fi

if ! oc get project "${NAMESPACE}" >/dev/null 2>&1; then
  oc new-project "${NAMESPACE}"
fi

python3 scripts/prepare-ppe-jwt-bridge-secrets.py \
  --keycloak-url "${KEYCLOAK_URL}" \
  --keycloak-namespace "${KEYCLOAK_NAMESPACE}" \
  --realm "${REALM}" \
  --target-namespace "${NAMESPACE}"

helm upgrade --install ppe-jwt-bridge "${CHART_DIR}" \
  --namespace "${NAMESPACE}" \
  --values "${VALUES_FILE}" \
  --set image="${IMAGE}" \
  --set appsDomain="${APPS_DOMAIN}" \
  --set route.host="${ROUTE_HOST}" \
  --set ppe.issuer="${KEYCLOAK_ISSUER}" \
  --set ppe.downstreamAudience="${DOWNSTREAM_AUDIENCE}" \
  --wait

helm test ppe-jwt-bridge --namespace "${NAMESPACE}" --logs

python3 scripts/verify-ppe-jwt-bridge-events.py \
  --keycloak-url "${KEYCLOAK_URL}" \
  --realm "${REALM}"
