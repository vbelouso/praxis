#!/bin/bash
# Check public routes and deployed workload readiness without using tokens.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

check_namespace
for deployment in praxis workflow-orchestrator agent-a agent-b; do
  "${OC[@]}" rollout status "deployment/${deployment}" \
    --namespace "${E2E_NAMESPACE}" --timeout=5m
done
orchestrator_url="https://workflow-${E2E_NAMESPACE}.${E2E_APPS_DOMAIN}"
praxis_url="https://praxis-${E2E_NAMESPACE}.${E2E_APPS_DOMAIN}"
curl --silent --show-error --fail --connect-timeout 5 --max-time 20 \
  "${orchestrator_url}/healthz" >/dev/null || \
  die "Orchestrator health endpoint is unavailable"
curl --silent --show-error --fail --connect-timeout 5 --max-time 20 \
  "${orchestrator_url}/.well-known/agent-card.json" | \
  jq -e '
    .supportedInterfaces[0].protocolBinding == "HTTP+JSON" and
    .supportedInterfaces[0].protocolVersion == "1.0"
  ' \
    >/dev/null || die "Orchestrator A2A Agent Card is invalid"
curl --silent --show-error --fail --connect-timeout 5 --max-time 20 \
  "${RHBK_ISSUER}/.well-known/openid-configuration" | \
  jq -e --arg issuer "${RHBK_ISSUER}" '.issuer == $issuer' >/dev/null || \
  die "RHBK realm discovery is unavailable"
printf 'Smoke checks passed; this does not exercise the delegation lifecycle.\n'
