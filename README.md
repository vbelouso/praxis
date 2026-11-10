# Praxis Workflow Delegation

Praxis Workflow Delegation is a production extension for long-running workflow authorization. Praxis manages Workflow Delegation Sessions, uses Red Hat build of Keycloak (RHBK) for OAuth authorization, and injects short-lived credentials for downstream Agents.

The extension provides INITIATE, RECOVER, ACQUIRE, and REVOKE operations. An initiating access token establishes renewable authorization. Later requests can continue after that token expires, subject to the authorization server's renewable credential policy.

## Repository Components

Choose the component for your deployment or development task:

| Component | Purpose | Instructions |
| --- | --- | --- |
| `extensions/workflow-delegation-filter` | Rust filter crate and lifecycle tests | [Extension reference](extensions/workflow-delegation-filter/README.md) |
| `integration`, `scripts`, and `Containerfile` | Standard Praxis build and local execution with the extension | [Local Praxis integration](integration/README.md) |
| `charts/workflow-delegation` | OpenShift demo installation with optional prerequisites | [Chart installation](charts/workflow-delegation/README.md) |
| `demo` | ACME workload image and live acceptance tools | [Demo guide](demo/README.md) |

## Integrating the Extension

The extension is a Rust crate discovered by the standard Praxis server at build time. Its configured filter name is `workflow_delegation`.

Add the extension as a direct runtime dependency in the Praxis server package, `crates/server/Cargo.toml`:

```toml
[dependencies]
praxis-workflow-delegation-filter = { git = "https://github.com/vbelouso/praxis.git", rev = "<release-commit>" }
```

Praxis reads the crate's `praxis-filters` metadata and generates the call to its exported registration function. Rebuild Praxis, then configure `workflow_delegation` in YAML after the router and before load balancing. INITIATE, RECOVER, and REVOKE must pass through that chain.

The extension owns its pooled authorization-server HTTP client. Registration requires no custom server-composition hook. A prebuilt executable must include the crate at build time before its YAML configuration can use the filter.

Refer to [Integration Details](integration/README.md) for the supported version, source-package alignment, and build procedure. This repository provides a script that prepares an isolated Praxis build with those Cargo settings.

## Production Storage Requirements

Production deployments must provide durable implementations of `DelegationStore` and `CredentialStore` through `DelegationManager`. Protect renewable credentials with the deployment's secret-storage controls. Configure the deployment so refresh-token rotation remains serialized for each session.

The included YAML factory uses in-memory stores for functional validation. Those stores lose session metadata and renewable credentials after restart or pipeline reload. The `test_only_in_memory_storage: true` setting explicitly selects this validation mode. Do not use that mode for production sessions.

The manager serializes operations within one manager instance. Deployments that run more than one instance must route each session to one active manager or provide equivalent coordination before enabling concurrent refresh-token rotation. The interfaces do not supply distributed locking or high availability by themselves.

## Building

The repository pins a compatible Praxis source revision for reproducible builds. Install Rust 1.96.0, Python 3.11 or later, CMake 3.31 or later, a C/C++ toolchain, pkg-config, and OpenSSL development libraries.

Build the standard Praxis executable with the extension:

```sh
make binary
```

The `make binary` target runs `python3 scripts/build-praxis.py`. The resulting executable is `target/debug/praxis`. It accepts a Praxis YAML file with `-c` or `--config`. Set `SPIFFE_ENDPOINT_SOCKET` for Workload API access before starting Praxis.

## Testing

Prepare the test dependencies, then run the lifecycle and pipeline tests, formatting, and Clippy checks:

```sh
python3 scripts/prepare-praxis.py
python3 scripts/build-praxis.py
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets \
  -- -D warnings
cargo +nightly-2026-03-28 fmt --all -- --check
PRAXIS_TEST_BINARY=target/debug/praxis \
  python3 -m unittest discover -s tests -p 'test_*.py'
```

The lifecycle tests verify session creation, renewable-state continuation, refresh rotation, policy enforcement, storage errors, and revocation. The pipeline tests verify credential injection and revocation without additional pipeline extensions, and reject unauthenticated requests. The live Workload API test requires SPIFFE credentials and is ignored by default.

For a live multi-service integration run, use the [Helm installation guide](charts/workflow-delegation/README.md). The chart discovers existing RHBK and SPIFFE services and prepares missing prerequisites through its setup hook in one installation. Run `helm test` to start the ACME Agent acceptance flow.

## Configuring and Using the Lifecycle

The [example configuration](integration/workflow-delegation.yaml) requires deployment-specific RHBK URLs, target audiences, routes, TLS files, and a PPE API-key policy file. Configure one RHBK client authentication method: a named secret environment variable or a SPIFFE assertion audience for Keycloak Federated Client Authentication.

MAS is the workflow orchestrator. Configure distinct MAS API and Worker keys in PPE so they resolve to stable principals `mas-api` and `mas-worker`. Use the API key for INITIATE and the Worker key for ACQUIRE; either configured principal can REVOKE. Praxis must access the SPIFFE Workload API socket to authenticate to downstream Agents. Use HTTPS for Praxis listeners and RHBK endpoints. Keep shell tracing disabled while handling credentials.

Set `PRAXIS_URL`, `INITIATOR_API_KEY`, `WORKER_API_KEY`, `TOKEN_A`, and `PRAXIS_CA` from your deployment. `TOKEN_A` is the initiating RHBK access token; it is distinct from the MAS service keys. Keep shell tracing disabled while handling credentials.

Create a delegation session:

```sh
SESSION_ID=$(curl --fail --silent --show-error --cacert "$PRAXIS_CA" \
  -X POST "$PRAXIS_URL/_praxis/delegations/initiate" \
  -H "Authorization: Bearer $INITIATOR_API_KEY" \
  -H "x-workflow-subject-token: $TOKEN_A" \
  -H 'x-workflow-id: W123' \
  -H 'x-workflow-targets: ols-agent' \
  -H 'x-workflow-scope: agent.invoke' | jq -r .delegation_session_id)
unset TOKEN_A
```

After the initiating token expires, MAS uses its Worker key and the session context to invoke the downstream Agent:

```sh
curl --fail --silent --show-error --cacert "$PRAXIS_CA" \
  "$PRAXIS_URL/agents/ols/run" \
  -H "Authorization: Bearer $WORKER_API_KEY" \
  -H 'x-workflow-id: W123' \
  -H "x-workflow-delegation-session: $SESSION_ID" \
  -H 'x-workflow-scope: agent.invoke'
```

Praxis refreshes the renewable authorization and exchanges it for the routed target audience. Praxis injects the short-lived Bearer credential into the downstream request. MAS receives the Agent response without receiving the Agent credential.

Revoke the session:

```sh
curl --fail --silent --show-error --cacert "$PRAXIS_CA" \
  -X POST "$PRAXIS_URL/_praxis/delegations/revoke" \
  -H "Authorization: Bearer $WORKER_API_KEY" \
  -H 'x-workflow-id: W123' \
  -H "x-workflow-delegation-session: $SESSION_ID"
```

Revocation denies later ACQUIRE requests. It does not revoke target access tokens that RHBK already issued; those tokens remain valid until expiry.

## Architecture and Security

[Architecture Explained](ARCHITECTURE.md) describes the lifecycle, identities, trust boundaries, storage contracts, and RHBK interactions. The [extension reference](extensions/workflow-delegation-filter/README.md) documents configuration and request behavior.

PPE API-key resolution authenticates MAS lifecycle callers. The optional MAS Worker SVID proxy profile validates a caller JWT-SVID but grants no lifecycle permission and cannot be enabled together with PPE delegation. Praxis still uses SPIFFE JWT-SVIDs for downstream Agent authentication and RHBK client federation. The filter does not use mTLS certificate metadata or `peer_identity_trust` as the workflow authorization identity. Workflow IDs correlate requests and bind session state; they do not authenticate callers. Logical scopes enforce Praxis policy and are not sent to RHBK as OAuth `scope` parameters.

[PPE Delegation](docs/architecture/ppe-delegation.md) compares the Policy Engine token-exchange capability with renewable workflow sessions.
