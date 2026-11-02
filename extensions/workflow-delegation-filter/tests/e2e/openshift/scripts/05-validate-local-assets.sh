#!/bin/bash
# Render and parse the secret-free PoC templates without contacting OpenShift.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${E2E_CONFIG:-}" ]]; then
  E2E_CONFIG="${SCRIPT_DIR}/../config.env"
  [[ -f "${E2E_CONFIG}" ]] || \
    E2E_CONFIG="${SCRIPT_DIR}/../config.env.example"
fi
export E2E_CONFIG
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

for tool in envsubst python3; do
  command -v "${tool}" >/dev/null || die "${tool} is required"
done
python3 -c 'import yaml' >/dev/null 2>&1 || \
  die "Python PyYAML is required to validate rendered YAML"
E2E_DIR="$(cd -- "${ASSET_DIR}/.." && pwd)"
[[ -f "${ASSET_DIR}/Containerfile.workflow-delegation" ]] || \
  die "PoC Containerfile is missing"
[[ -f "${E2E_DIR}/app/Containerfile" ]] || \
  die "A2A image Containerfile is missing: ${E2E_DIR}/app/Containerfile"

export PRAXIS_IMAGE="${PRAXIS_IMAGE:-quay.io/example/praxis:render-check}"
export A2A_IMAGE="${A2A_IMAGE:-quay.io/example/a2a:render-check}"
export JOB_NAME="${JOB_NAME:-spiffe-check-render}"
export SERVICE_ACCOUNT="${SERVICE_ACCOUNT:-workflow-orchestrator}"
export JOB_NAME="${JOB_NAME:-ericsson-agent-render-check}"
if [[ -z "${WORKLOAD_CHECK_AUDIENCE:-}" ]]; then
  WORKLOAD_CHECK_AUDIENCE="praxis-workflow-"
  WORKLOAD_CHECK_AUDIENCE+="delegation"
fi
export WORKLOAD_CHECK_AUDIENCE
export E2E_NAMESPACE
QUAY_PULL_SECRET_NAME="${QUAY_PULL_SECRET_NAME:-workflow-delegation-quay}"
export QUAY_PULL_SECRET_NAME
export E2E_A2A_IMAGE_TAG="${E2E_A2A_IMAGE_TAG:-a2a-render-check}"
subject_issuer_default="https://keycloak.example/realms/praxis"
E2E_SUBJECT_OAUTH_ISSUER="${E2E_SUBJECT_OAUTH_ISSUER:-${subject_issuer_default}}"
export E2E_SUBJECT_OAUTH_ISSUER
E2E_SUBJECT_OAUTH_AUDIENCE="${E2E_SUBJECT_OAUTH_AUDIENCE:-rh-orchestrator}"
export E2E_SUBJECT_OAUTH_AUDIENCE
export E2E_SUBJECT_CLIENT_ID="${E2E_SUBJECT_CLIENT_ID:-workflow-e2e-caller}"
export E2E_APPS_DOMAIN="${E2E_APPS_DOMAIN:-apps.example}"
SPIFFE_REGISTRATION_WAIT_SECONDS="${SPIFFE_REGISTRATION_WAIT_SECONDS:-120}"
export SPIFFE_REGISTRATION_WAIT_SECONDS

temp_dir="$(mktemp -d)"
trap 'rm -rf "${temp_dir}"' EXIT
envsubst < "${ASSET_DIR}/workloads.yaml.tmpl" \
  > "${temp_dir}/workloads.yaml"
caller_job_variables='${JOB_NAME} ${E2E_NAMESPACE} ${QUAY_PULL_SECRET_NAME}'
caller_job_variables+=' ${SPIFFE_REGISTRATION_WAIT_SECONDS} ${A2A_IMAGE}'
caller_job_variables+=' ${E2E_SUBJECT_OAUTH_ISSUER}'
caller_job_variables+=' ${E2E_SUBJECT_OAUTH_AUDIENCE}'
caller_job_variables+=' ${E2E_SUBJECT_CLIENT_ID} ${E2E_APPS_DOMAIN}'
caller_job_variables+=' ${E2E_CAPTURE_TOKENS}'
envsubst "${caller_job_variables}" \
  < "${ASSET_DIR}/ericsson-agent-job.yaml.tmpl" \
  > "${temp_dir}/ericsson-agent-job.yaml"
envsubst < "${ASSET_DIR}/config/praxis.yaml.tmpl" \
  > "${temp_dir}/praxis.yaml"
envsubst < "${ASSET_DIR}/config/praxis-realm.json.tmpl" \
  > "${temp_dir}/realm.json"
job_template_variables='${JOB_NAME} ${E2E_NAMESPACE} ${QUAY_PULL_SECRET_NAME}'
job_template_variables+=' ${SERVICE_ACCOUNT} ${A2A_IMAGE}'
job_template_variables+=' ${WORKLOAD_CHECK_AUDIENCE}'
job_template_variables+=' ${SPIFFE_REGISTRATION_WAIT_SECONDS}'
envsubst "${job_template_variables}" \
  < "${ASSET_DIR}/spiffe-check-job.yaml.tmpl" \
  > "${temp_dir}/spiffe-check-job.yaml"
envsubst < "${ASSET_DIR}/config/orchestrator.env.tmpl" \
  > "${temp_dir}/orchestrator.env"

python3 - "${temp_dir}" <<'PY'
import json
import pathlib
import sys

import yaml

directory = pathlib.Path(sys.argv[1])
for name in ("workloads.yaml", "praxis.yaml", "spiffe-check-job.yaml",
             "ericsson-agent-job.yaml"):
    with (directory / name).open(encoding="utf-8") as rendered:
        list(yaml.safe_load_all(rendered))
with (directory / "realm.json").open(encoding="utf-8") as rendered:
    json.load(rendered)
with (directory / "orchestrator.env").open(encoding="utf-8") as rendered:
    lines = rendered.read().splitlines()
if not lines or any("=" not in line for line in lines):
    raise SystemExit("rendered Orchestrator environment is malformed")
PY

printf 'Rendered PoC YAML, realm JSON, and Orchestrator environment '
printf 'are valid.\n'
