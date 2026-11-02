# Praxis Workflow Delegation

Praxis Workflow Delegation is a production extension for long-running workflow authorization. Praxis manages Workflow Delegation Sessions, uses Red Hat build of Keycloak (RHBK) for OAuth authorization, and injects short-lived credentials for downstream Agents.

The extension provides INITIATE, ACQUIRE, and REVOKE operations. An initiating access token establishes renewable authorization. Later requests can continue after that token expires, subject to the authorization server's renewable credential policy.

## Integrating the Extension

The extension is a Rust crate registered at build time. The filter name is `workflow_delegation`. The crate exports registration metadata and can also be registered through Praxis's public `ServerComposition` APIs.

The supplied `praxis-workflow-host` binary demonstrates this integration. It registers the filter, attaches the Praxis-managed outbound HTTP client through a `PipelineExtension`, and starts the Praxis server runtime. Use the host as a reference when integrating the crate into your Praxis distribution.

Add the crate to a Rust host that uses a compatible Praxis release:

```toml
[dependencies]
praxis-workflow-delegation-filter = { git = "https://github.com/vbelouso/praxis.git", rev = "<release-commit>" }
```

Register the filter and transport hook in your server composition:

```rust
use praxis::ServerComposition;
use praxis_workflow_delegation_filter::DelegationTransport;

let mut registry = praxis::build_full_registry();
praxis_workflow_delegation_filter::register_filters(&mut registry);
let composition = ServerComposition::with_registry(registry)
    .add_pipeline_extension_factory(|context| {
        Ok(Box::new(DelegationTransport::new(
            context.subrequest_client().clone(),
        )))
    });
```

Pass the composition to `praxis::try_run_server_with_composition`. Place the filter after the router and before load balancing. Route INITIATE and REVOKE control paths through the same filter chain.

For supported Praxis versions and package alignment, refer to [Integration Details](integration/README.md). A prebuilt binary must include the extension at build time before its YAML configuration can use `workflow_delegation`.

## Production Storage Requirements

Production deployments must provide durable implementations of `DelegationStore` and `CredentialStore` through `DelegationManager`. Protect renewable credentials with the deployment's secret-storage controls. Configure the deployment so refresh-token rotation remains serialized for each session.

The included YAML factory and example host use in-memory stores for functional validation. Those stores lose session metadata and renewable credentials after restart or pipeline reload. The `test_only_in_memory_storage: true` setting explicitly selects this validation mode. Do not use that mode for production sessions.

The manager serializes operations within one manager instance. Deployments that run more than one instance must route each session to one active manager or provide equivalent coordination before enabling concurrent refresh-token rotation. The interfaces do not supply distributed locking or high availability by themselves.

## Building

The repository pins a compatible Praxis source revision for reproducible builds. Install Rust 1.96.0, Python 3.11 or later, CMake 3.31 or later, a C/C++ toolchain, pkg-config, and OpenSSL development libraries.

Prepare the pinned Praxis dependency and build the host with the extension enabled:

```sh
python3 scripts/prepare-praxis.py
cargo build --locked -p praxis-workflow-host --features workflow-delegation
```

The resulting executable is `target/debug/praxis`. It accepts a Praxis YAML file with `-c` or `--config`. Set `SPIFFE_ENDPOINT_SOCKET` for Workload API access before starting the host.

## Testing

Run the lifecycle and host tests, formatting, and Clippy checks from the repository root:

```sh
cargo test --locked --workspace --features workflow-delegation
cargo check --locked -p praxis-workflow-host --no-default-features
cargo clippy --locked --workspace --all-targets \
  --features workflow-delegation -- -D warnings
cargo +nightly-2026-03-28 fmt --all -- --check
python3 -m unittest discover -s tests -p 'test_*.py'
```

The lifecycle tests verify session creation, renewable-state continuation, refresh rotation, policy enforcement, storage errors, and revocation. The host test verifies that unauthenticated requests fail closed. The live Workload API test requires SPIFFE credentials and is ignored by default.

For a live multi-service integration run, refer to the [OpenShift integration test guide](extensions/workflow-delegation-filter/tests/e2e/openshift/README.md). The test runner creates cluster resources and publishes container images; configure its registry and cluster context before running it.

## Configuring and Using the Lifecycle

The [example configuration](integration/workflow-delegation.yaml) requires deployment-specific RHBK URLs, target audiences, routes, TLS files, and a SPIFFE audience. Configure one RHBK client authentication method: a named secret environment variable or a SPIFFE assertion audience for Keycloak Federated Client Authentication.

Register Praxis and the Orchestrator as SPIFFE workloads. Praxis must access the SPIFFE Workload API socket. The Orchestrator presents a fresh JWT-SVID with the configured audience on each operation. Use HTTPS for Praxis listeners and RHBK endpoints.

Set `PRAXIS_URL`, `JWT_SVID`, `TOKEN_A`, and `PRAXIS_CA` to values from your deployment. Keep shell tracing disabled while handling credentials.

Create a delegation session:

```sh
SESSION_ID=$(curl --fail --silent --show-error --cacert "$PRAXIS_CA" \
  -X POST "$PRAXIS_URL/_praxis/delegations/initiate" \
  -H "Authorization: Bearer $JWT_SVID" \
  -H "x-workflow-subject-token: $TOKEN_A" \
  -H 'x-workflow-id: W123' \
  -H 'x-workflow-targets: ols-agent' \
  -H 'x-workflow-scope: agent.invoke' | jq -r .delegation_session_id)
unset TOKEN_A
```

After the initiating token expires, use a fresh JWT-SVID for the same SPIFFE ID to invoke the downstream Agent:

```sh
curl --fail --silent --show-error --cacert "$PRAXIS_CA" \
  "$PRAXIS_URL/agents/ols/run" \
  -H "Authorization: Bearer $JWT_SVID" \
  -H 'x-workflow-id: W123' \
  -H "x-workflow-delegation-session: $SESSION_ID" \
  -H 'x-workflow-scope: agent.invoke'
```

Praxis refreshes the renewable authorization and exchanges it for the routed target audience. Praxis injects the short-lived Bearer credential into the downstream request. The Orchestrator receives the Agent response without receiving the Agent credential.

Revoke the session:

```sh
curl --fail --silent --show-error --cacert "$PRAXIS_CA" \
  -X POST "$PRAXIS_URL/_praxis/delegations/revoke" \
  -H "Authorization: Bearer $JWT_SVID" \
  -H 'x-workflow-id: W123' \
  -H "x-workflow-delegation-session: $SESSION_ID"
```

Revocation denies later ACQUIRE requests. It does not revoke target access tokens that RHBK already issued; those tokens remain valid until expiry.

## Architecture and Security

[Architecture Explained](ARCHITECTURE.md) describes the lifecycle, identities, trust boundaries, storage contracts, and RHBK interactions. The [extension reference](extensions/workflow-delegation-filter/README.md) documents configuration and request behavior.

The extension validates workload identity through SPIFFE JWT-SVIDs. It does not use mTLS certificate metadata or `peer_identity_trust` as the workflow authorization identity. Workflow IDs correlate requests and bind session state; they do not authenticate callers. Logical scopes enforce Praxis policy and are not sent to RHBK as OAuth `scope` parameters.
