# OpenShift Workflow Delegation Demo

The full demo runs Praxis, MAS as the workflow orchestrator, Agent A, Agent B, and an ACME-to-MAS acceptance caller. The chart does not deploy a separate Rust Orchestrator. The ACME caller uses SPIFFE workload identity to obtain an internal RHBK access token, submits it as the MAS caller credential, and includes it separately in the proposed subject-token header. The current MAS baseline ignores that header and does not initiate Praxis delegation.

## Install the Demo

Build and publish the [Praxis runtime image](../../integration/README.md#building-a-container-image) and [ACME workload image](../app/README.md). Then follow the [chart installation guide](../../charts/workflow-delegation/README.md).

The chart owns its [values example](../../charts/workflow-delegation/values.example.yaml), automatic discovery and prerequisite installation. Copy that file outside the repository and configure your environment. The demo scripts do not supply deployment defaults or install missing services independently of Helm.

Praxis uses restart-destructive in-memory session stores in this demo. The optional database and RHBK installation uses one instance of each service. These settings validate the lifecycle and do not provide production high availability.

## Run the Acceptance Flow

After the single Helm installation completes, run the acceptance Job:

```sh
helm test workflow --namespace workflow-delegation --logs --timeout 15m
```

Alternatively, apply your configured chart values and run acceptance with the same release, namespace, and cluster context:

```sh
demo/openshift/scripts/run-e2e.sh /path/to/workflow-values.yaml
```

Set `HELM_RELEASE`, `E2E_NAMESPACE`, and `E2E_CONTEXT` to select another destination. The wrapper upgrades all components enabled in the values file before running `helm test`. The chart setup hook discovers existing services and waits for missing dependencies to become ready in the same Helm invocation.

The acceptance Job obtains an internal RHBK access token through federation and submits the configured workflow through MAS. It includes the token in `X-Delegation-Subject-Token` and fails if MAS does not report workflow completion. The unchanged MAS baseline ignores this header; it is unused scaffolding, not a working delegation contract. The source chart pins the reviewed MAS baseline image digest. The acceptance flow does not verify Praxis INITIATE, ACQUIRE, target claims, token renewal, or REVOKE. Refer to the [implementation plan](../../docs/IMPLEMENTATION.md) for the source-free integration spike, remaining live-token verification, and external Console caller dependency. MAS source changes and image rebuilds are outside scope.

For PPE lifecycle authentication, enable `mas.delegation` and provision its external API-key directory and service-key Secrets. `mas.enableSpiffe` instead enables the optional Worker proxy compatibility path, where caller SVID validation does not authorize INITIATE, ACQUIRE, or REVOKE. The chart rejects enabling both profiles together.

## Collect Evidence

After a successful run, collect the MAS acceptance Job, Praxis, and Agent logs:

```sh
python3 demo/openshift/scripts/collect-evidence.py \
--release workflow --namespace workflow-delegation
```

The collector creates owner-only files under `demo/openshift/evidence` and does not export Kubernetes Secrets. It records the MAS workflow completion marker and structured workload traces. Raw token capture defaults to `false`. The legacy `verify-run.py` analyzes archived evidence from the retired Rust Orchestrator flow and is not a verifier for the current MAS acceptance Job.

For diagnostic token capture, set `test.captureTokens=true`, upgrade the release, repeat acceptance, and collect evidence. The logs can contain Bearer credentials; restrict and delete them after analysis. The archived verifier applies only to the retired Rust Orchestrator evidence format.

The [Stage A validation report](../../stage-a-validation.md) documents an earlier live run of the retired Rust Orchestrator flow. It does not establish that the current MAS-only deployment has passed a live cluster run. Refer to the chart guide for troubleshooting and cleanup.
