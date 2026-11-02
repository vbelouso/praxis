# OpenShift Integration Test

This integration test exercises workflow delegation with the configured SPIFFE, RHBK, Praxis, and Agent deployments. It starts a test caller workload, creates a short-lived initiating access token, and drives INITIATE, ACQUIRE, and REVOKE through the Orchestrator and Praxis.

The test waits for the initiating token to expire before the Orchestrator invokes Agent B. It checks that Praxis continues from the stored renewable authorization, injects a target-specific credential, preserves the root subject, removes internal workflow headers, and denies ACQUIRE after revocation.

## Requirements

- An authenticated OpenShift context with permission to create resources in `daboogie-praxis` and create that namespace when it does not exist.
- The configured RHBK deployment and route, with the required administrative Secret.
- The SPIFFE CSI driver and workload registrations for Praxis, the Orchestrator, the two Agents, and the test caller.
- Python 3 with PyYAML, `oc`, `podman`, `curl`, `jq`, and `envsubst`.
- A Quay namespace and registry login when the test builds and publishes images.

The test uses the current OpenShift context and the fixed `daboogie-praxis` namespace. It creates the `praxis` RHBK realm only when the realm is absent. If a realm already exists and the test does not own it, the runner stops for review.

## Configure and Run

From the repository root, prepare the standard Praxis build manifests and lockfile and create the ignored test configuration file:

```sh
make prepare-container
cp extensions/workflow-delegation-filter/tests/e2e/openshift/config.env.example \
  extensions/workflow-delegation-filter/tests/e2e/openshift/config.env
```

Set `QUAY_NAMESPACE` in `config.env`. Keep `E2E_SKIP_IMAGE_BUILD=false` to build and publish images, or set it to `true` when all configured image tags already exist in the registry. The SPIFFE registration wait defaults to 120 seconds and accepts values from 5 through 240 seconds.

To build the Praxis integration image locally, run this command from the repository root:

```sh
make container-image IMAGE_REPOSITORY=praxis-workflow-delegation TAG=<version>
```

Run the integration test:

```sh
cd extensions/workflow-delegation-filter/tests/e2e/openshift
./scripts/run-e2e.sh
```

The runner discovers cluster and RHBK settings from the current context. It reads RHBK administrative credentials from the deployment's referenced Secret and writes the discovered values to the ignored `config.env` with mode `600`. Keep this file private and do not commit or print it. The test caller receives separate test credentials; those credentials do not represent a production user.

The runner checks prerequisites, renders local templates, validates SPIFFE workloads, publishes required images unless image building is disabled, creates and verifies the test realm when needed, provisions the test caller, deploys Praxis and the Agent workloads, and runs the full flow. It stops at the first failed stage.

Praxis and the Orchestrator use JWT-SVIDs from the SPIFFE Workload API. The initiating OAuth token travels separately in `x-workflow-subject-token` and is used only during INITIATE. Each later operation uses a fresh JWT-SVID for the same SPIFFE ID.

## Test Evidence

The runner saves redacted resource information, per-workload logs, and a structured trace under `tests/e2e/openshift/evidence/`. The ignored `E2E_CAPTURE_TOKENS` option defaults to `false`. Keep it disabled for normal runs; when enabled, evidence can contain raw Bearer credentials and requires restricted handling.

A recorded run is summarized in [OpenShift integration results](integration-results.md). Each customer environment still needs its own RHBK, SPIFFE, target-policy, and workload configuration.

## Cleanup

Remove the named application resources with explicit confirmation:

```sh
./scripts/90-cleanup.sh --confirm-remove-poc-workloads
```

This command leaves the namespace, RHBK realm, and evidence in place. Remove the realm only when its ownership marker confirms that this test created it:

```sh
./scripts/30d-rhbk-rollback.sh --confirm-delete-created-realm
```

The realm cleanup script refuses to delete a realm without that marker.
