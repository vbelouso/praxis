#!/bin/bash
# Shared helpers for the workflow delegation OpenShift PoC scripts.

set -euo pipefail

readonly SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly ASSET_DIR="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
readonly CONFIG_FILE="${E2E_CONFIG:-${ASSET_DIR}/config.env}"

if [[ -f "${CONFIG_FILE}" ]]; then
  set -a
  # This ignored file includes extracted Keycloak admin credentials.
  # shellcheck source=/dev/null
  source "${CONFIG_FILE}"
  set +a
fi

E2E_CONTEXT="${E2E_CONTEXT:-$(oc config current-context)}"
[[ -n "${E2E_CONTEXT}" ]] || {
  printf 'error: no current OpenShift context is configured\n' >&2
  exit 1
}

readonly E2E_NAMESPACE="${E2E_NAMESPACE:-daboogie-praxis}"
readonly -a OC=(oc --context "${E2E_CONTEXT}")

# Print an error message and exit with a failure status.
die() {
  printf 'error: %s\n' "$1" >&2
  exit 1
}

# Check that the requested namespace matches the fixed PoC manifests.
check_namespace() {
  [[ "${E2E_NAMESPACE}" == "daboogie-praxis" ]] || \
    die "E2E_NAMESPACE must be daboogie-praxis for the current manifests"
}

# Return the Podman auth file containing an exportable registry login.
podman_auth_file() {
  local registry="$1"
  local candidate
  local -a auth_candidates=()

  if [[ -n "${REGISTRY_AUTH_FILE:-}" ]]; then
    auth_candidates+=("${REGISTRY_AUTH_FILE}")
  else
    if [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
      auth_candidates+=("${XDG_RUNTIME_DIR}/containers/auth.json")
    fi
    if [[ -n "${HOME:-}" ]]; then
      auth_candidates+=("${HOME}/.config/containers/auth.json")
      auth_candidates+=("${HOME}/.docker/config.json")
    fi
  fi

  for candidate in "${auth_candidates[@]}"; do
    if [[ -f "${candidate}" ]] && jq -e --arg registry "${registry}" \
      '.auths[$registry].auth | strings | length > 0' \
      "${candidate}" >/dev/null 2>&1; then
      if podman login --authfile "${candidate}" --get-login \
        "${registry}" >/dev/null 2>&1; then
        printf '%s\n' "${candidate}"
        return 0
      fi
    fi
  done
  return 1
}

# Verify Podman can publish to the configured registry and create a pull secret.
require_podman_registry_login() {
  local registry="$1"
  command -v podman >/dev/null || die "podman is required"
  command -v jq >/dev/null || die "jq is required"
  podman_auth_file "${registry}" >/dev/null || \
    die "log in to ${registry} with podman login before running this PoC"
}
