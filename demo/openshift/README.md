# OpenShift Workflow Delegation Demo

The full demo runs Praxis, an Orchestrator, Agent A, Agent B, and an ACME initiating caller. It uses SPIFFE workload identities and RHBK for exchange and renewable authorization. The caller verifies that a downstream operation succeeds after the initiating token expires and that revocation denies later use.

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

The chart gives Token_A a 120-second lifetime and execution credentials a 45-second lifetime by default. The acceptance Job obtains Token_A, starts the asynchronous workflow through the Orchestrator, and fails if lifecycle checks fail.

## Collect and Verify Evidence

After a successful run, collect per-workload logs and structured evidence:

```sh
python3 demo/openshift/scripts/collect-evidence.py \
--release workflow --namespace workflow-delegation
python3 demo/openshift/scripts/verify-run.py
```

When using a custom `rhbk.requesterClientId`, pass the same value to the verifier with `--requester-client-id`.

The collector creates owner-only files under `demo/openshift/evidence` and does not export Kubernetes Secrets. Raw token capture defaults to `false`. The verifier reports unavailable signature checks when raw tokens are absent.

For an isolated signature-verification run, set `test.captureTokens=true`, upgrade the release, repeat acceptance, and collect evidence. These logs contain Bearer credentials; restrict and delete them after analysis. Signature verification requires the Python `cryptography` package.

The [recorded integration results](integration-results.md) describe an earlier live run. They do not establish that the current Helm installation has passed a live cluster run. Refer to the chart guide for troubleshooting and cleanup.
