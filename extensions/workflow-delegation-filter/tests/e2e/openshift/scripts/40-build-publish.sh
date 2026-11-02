#!/bin/bash
# Build and publish only images missing from the current PoC deployment.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

command -v git >/dev/null || die "git is required"
check_namespace
: "${QUAY_REGISTRY:?Set QUAY_REGISTRY}"
: "${QUAY_NAMESPACE:?Set QUAY_NAMESPACE}"
[[ "${QUAY_NAMESPACE}" != replace-with-your-quay-namespace ]] || \
  die "replace the example Quay namespace before publishing"

readonly REPO_ROOT="$(cd -- "${ASSET_DIR}/../../../../.." && pwd)"
readonly E2E_DIR="$(cd -- "${ASSET_DIR}/.." && pwd)"
readonly IMAGE_TAG="${E2E_IMAGE_TAG:-$(
  git -C "${REPO_ROOT}" rev-parse --short HEAD
)}"
readonly A2A_IMAGE_TAG="${E2E_A2A_IMAGE_TAG:?Run discover-config.sh first}"
readonly IMAGE_ROOT="${QUAY_REGISTRY}/${QUAY_NAMESPACE}/workflow-delegation"
readonly PRAXIS_IMAGE="${IMAGE_ROOT}-praxis:${IMAGE_TAG}"
readonly A2A_IMAGE="${IMAGE_ROOT}-a2a:${A2A_IMAGE_TAG}"
if [[ "${E2E_SKIP_IMAGE_BUILD:-false}" == true ]]; then
  printf 'E2E_SKIP_IMAGE_BUILD=true; image build and push are disabled.\n'
  printf 'Praxis image: %s\nA2A image: %s\n' \
    "${PRAXIS_IMAGE}" "${A2A_IMAGE}"
  # Skipping the build means the cluster must be able to pull both tags. Fail
  # here with the missing reference rather than deploying it and leaving the
  # rollout stuck on an unresolvable manifest.
  if command -v skopeo >/dev/null; then
    missing=()
    for image in "${PRAXIS_IMAGE}" "${A2A_IMAGE}"; do
      skopeo inspect --no-tags "docker://${image}" >/dev/null 2>&1 || \
        missing+=("${image}")
    done
    if ((${#missing[@]} > 0)); then
      printf 'These configured image tags are not published:\n' >&2
      printf '  - %s\n' "${missing[@]}" >&2
      die "set E2E_SKIP_IMAGE_BUILD=false to build and push them"
    fi
    printf 'Both configured image tags are present in the registry.\n'
  else
    printf 'skopeo is unavailable; cannot confirm the tags are published.\n' >&2
  fi
  exit 0
fi
deployed_praxis_image="$("${OC[@]}" get deployment praxis \
  --namespace "${E2E_NAMESPACE}" \
  -o jsonpath='{.spec.template.spec.containers[0].image}' 2>/dev/null || true)"
build_praxis=true
if [[ "${deployed_praxis_image}" == "${PRAXIS_IMAGE}" ]]; then
  build_praxis=false
fi
# The A2A tag is derived from caller source, so an already-published tag is
# the same image. Rebuilding it would only repeat work.
build_a2a=true
if command -v skopeo >/dev/null && \
  skopeo inspect --no-tags "docker://${A2A_IMAGE}" >/dev/null 2>&1; then
  build_a2a=false
fi
if [[ "${build_praxis}" == false && "${build_a2a}" == false ]]; then
  printf 'Reusing current Praxis and A2A images; no build or push.\n'
  exit 0
fi
auth_dir="$(mktemp -d)"
trap 'rm -rf "${auth_dir}"' EXIT
chmod 700 "${auth_dir}"
auth_file="$(podman_auth_file "${QUAY_REGISTRY}" 2>/dev/null || true)"
if [[ -z "${auth_file}" ]]; then
  pull_secret_name="${QUAY_PULL_SECRET_NAME:-workflow-delegation-quay}"
  secret_json="$("${OC[@]}" get secret "${pull_secret_name}" \
    --namespace "${E2E_NAMESPACE}" -o json 2>/dev/null)" || \
    die "neither local Quay login nor the PoC pull Secret is available"
  jq -e '.metadata.labels["app.kubernetes.io/managed-by"] ==
    "workflow-delegation-poc"' <<< "${secret_json}" >/dev/null || \
    die "existing Quay pull Secret is not owned by this PoC"
  jq -er '.data[".dockerconfigjson"] | @base64d' \
    <<< "${secret_json}" > "${auth_dir}/cluster-auth.json" || \
    die "PoC Quay pull Secret has no usable registry configuration"
  unset secret_json
  auth_file="${auth_dir}/cluster-auth.json"
  chmod 600 "${auth_file}"
fi
jq -e --arg registry "${QUAY_REGISTRY}" \
  '.auths[$registry].auth | strings | length > 0' \
  "${auth_file}" >/dev/null || \
  die "no exportable ${QUAY_REGISTRY} credential is available"
jq -n --arg registry "${QUAY_REGISTRY}" --slurpfile source "${auth_file}" \
  '{auths: {($registry): $source[0].auths[$registry]}}' \
  > "${auth_dir}/auth.json"
chmod 600 "${auth_dir}/auth.json"

if [[ "${build_praxis}" == true ]]; then
  podman build --pull=always \
    --file "${ASSET_DIR}/Containerfile.workflow-delegation" \
    --tag "${PRAXIS_IMAGE}" "${REPO_ROOT}"
  podman push --authfile "${auth_file}" "${PRAXIS_IMAGE}"
else
  printf 'Reusing deployed Praxis image %s.\n' "${PRAXIS_IMAGE}"
fi
if [[ "${build_a2a}" == true ]]; then
  podman build --file \
    "${E2E_DIR}/app/Containerfile" --tag "${A2A_IMAGE}" \
    "${E2E_DIR}/app"
  podman push --authfile "${auth_file}" "${A2A_IMAGE}"
fi
pull_secret_name="${QUAY_PULL_SECRET_NAME:-workflow-delegation-quay}"
if "${OC[@]}" get secret "${pull_secret_name}" \
  --namespace "${E2E_NAMESPACE}" >/dev/null 2>&1; then
  pull_secret_owner="$("${OC[@]}" get secret "${pull_secret_name}" \
    --namespace "${E2E_NAMESPACE}" \
    -o jsonpath='{.metadata.labels.app\.kubernetes\.io/managed-by}')"
  [[ "${pull_secret_owner}" == workflow-delegation-poc ]] || \
    die "existing secret ${pull_secret_name} is not owned by this PoC"
fi
"${OC[@]}" create secret generic "${pull_secret_name}" \
  --from-file=.dockerconfigjson="${auth_dir}/auth.json" \
  --type=kubernetes.io/dockerconfigjson --namespace "${E2E_NAMESPACE}" \
  --dry-run=client -o yaml > "${auth_dir}/pull-secret.yaml"
"${OC[@]}" label --local -f "${auth_dir}/pull-secret.yaml" \
  --overwrite app.kubernetes.io/managed-by=workflow-delegation-poc \
  -o yaml > "${auth_dir}/pull-secret-owned.yaml"
"${OC[@]}" apply -f "${auth_dir}/pull-secret-owned.yaml" >/dev/null
printf 'PoC images ready:\n%s\n%s\n' "${PRAXIS_IMAGE}" "${A2A_IMAGE}"
