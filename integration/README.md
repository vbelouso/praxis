# Local Praxis Integration

This guide covers building and running the standard Praxis binary with the extension. Supply existing RHBK and SPIFFE endpoints, a PPE API-key identity policy, and stable API/Worker subjects in the local configuration. For a complete cluster demo, refer to the [OpenShift demo guide](../demo/openshift/README.md).

Praxis Workflow Delegation uses the standard [external-filter auto-discovery mechanism](https://github.com/praxis-proxy/praxis/blob/1de023cba3fee967f828c9ff35f27596f8f6792c/docs/filters/extensions.md). The supported source build is Praxis 0.7.4 at the revision recorded in [upstream-revision.txt](upstream-revision.txt). Compatibility with other releases requires validation.

## Registering the Filter

Add the crate as a direct runtime dependency of the Praxis server package, `crates/server/Cargo.toml`:

```toml
[dependencies]
praxis-workflow-delegation-filter = { git = "https://github.com/vbelouso/praxis.git", rev = "<release-commit>" }
```

Replace `<release-commit>` with a reviewed commit. The extension declares `[package.metadata.praxis-filters]` in its manifest and exports `register_filters` through the Praxis `export_filters!` macro. The server's build script discovers marked direct runtime dependencies and generates their registration calls. A dependency added only to the workspace or to another crate is insufficient.

Rebuild the standard `praxis-proxy` package and configure `workflow_delegation` in YAML. Discovery happens at compile time. An existing prebuilt executable cannot load this Rust crate from YAML alone.

## Building from This Repository

Install the prerequisites in the [build guide](../README.md#building), then run:

```sh
make binary
```

The `binary` target runs `python3 scripts/build-praxis.py`. The script prepares the pinned Praxis source in `.build/runtime`, adds the extension dependency to the server manifest, aligns shared Praxis crates with Cargo patch entries, and builds the standard `praxis` executable. It preserves the default server features. It refuses to replace unrelated changes in its generated checkout. Pass Cargo build options after `--`:

```sh
python3 scripts/build-praxis.py -- --release --locked
```

The initial build resolves the extended dependency graph and writes its lockfile. Use `--locked` for subsequent builds with that lockfile. `--prepare-only` prepares the manifests without building. `--source` selects a Git source containing the pinned commit.

The output is `target/debug/praxis`, or `target/release/praxis` with `--release`. Start it with a deployment-specific configuration:

```sh
export SPIFFE_ENDPOINT_SOCKET=unix:///run/spire/sockets/spire-agent.sock
target/debug/praxis -c integration/workflow-delegation.yaml
```

The example requires deployment-specific endpoint, TLS, identity, and target settings before use.

## Building a Container Image

From the repository root, select a target for the required operation:

| Operation | Praxis | ACME Workloads | Both Images |
| --- | --- | --- | --- |
| Build locally | `make image` | `make image-a2a` | `make images` |
| Push an existing local image | `make push` | `make push-a2a` | `make push-images` |
| Build and push | `make publish` | `make publish-a2a` | `make publish-images` |

The Praxis build prepares the pinned source and resolves its extended dependency graph into the runtime lockfile. Make selects Podman when installed and Docker otherwise. Set `CONTAINER_ENGINE=docker` or `CONTAINER_ENGINE=podman` to choose explicitly. Authenticate to the registry with the selected engine before pushing.

The default namespace is `vbelouso`. Set `QUAY_REGISTRY`, `QUAY_NAMESPACE`, `IMAGE_REPOSITORY`, and `A2A_IMAGE_REPOSITORY` to select other image paths. You can also override `IMAGE` and `A2A_IMAGE` with full repository names. An empty `QUAY_NAMESPACE` selects local image names.

Both tags default to the full Git commit SHA of the current checkout. Build from a clean checkout so the tags identify the source. `TAG` overrides both defaults; `PRAXIS_TAG` and `A2A_TAG` select separate tags. Push-only targets require those tags to exist locally and do not rebuild or retag images.

Build and publish both images, then print their references for Helm:

```sh
make publish-images QUAY_NAMESPACE=<registry-namespace>
make --no-print-directory image-refs QUAY_NAMESPACE=<registry-namespace>
```

To build the images now and push them later, retain the source SHA across both commands:

```sh
BUILD_TAG=$(git rev-parse HEAD)
make images TAG="$BUILD_TAG"
make push-images TAG="$BUILD_TAG"
make --no-print-directory image-refs TAG="$BUILD_TAG"
```

The `image-refs` target prints the configured references without contacting the registry. Use its output for the chart's `images.praxis` and `images.app` values after successful publication. If the two images were published from different commits, supply their respective `PRAXIS_TAG` and `A2A_TAG`. The current checkout SHA does not establish that a matching image is published.

Run `make` to list grouped targets and resolved image names. The `container-image` and `a2a-image` targets remain aliases for the corresponding build operations.

## Aligning Praxis Packages

Rust types must resolve from the same Praxis package sources throughout the build. A server built from source and an extension resolving the same crates from crates.io would otherwise use distinct trait types.

For a Praxis source checkout, add these entries to its workspace root manifest as well as the server dependency:

```toml
[patch.crates-io]
praxis-proxy-core = { path = "crates/core" }
praxis-proxy-filter = { path = "crates/filter" }
praxis-proxy-tls = { path = "crates/tls" }
```

The build script supplied here applies these settings in its isolated build checkout. Use compatible versions from the supported release when integrating through another build system.

## Authorization Server Transport

The filter initializes its own reusable `SubRequestClient` on the first authorized INITIATE or ACQUIRE. It uses the public Praxis connector with a connection pool bounded to 16 keepalive connections and 32 active connections across the connector. Authorization-server responses are limited to 16 KiB. The RHBK adapter enforces HTTPS and a configurable deadline for each request.

This client has its own limits. Server-wide `runtime.subrequest_*` settings apply to the server's shared client and do not configure this extension-owned pool.

## Configuring Storage

The built-in YAML factory uses `InMemoryDelegationStore` and `InMemoryCredentialStore` for integration validation. It requires `test_only_in_memory_storage: true`; these stores lose state after restart or pipeline reload.

For production sessions, implement `DelegationStore` and `CredentialStore` with durable, access-controlled backends. Construct `DelegationManager` with those stores and an `AuthorizationServer`, then construct `WorkflowDelegationFilter` with `with_manager`. A deployment-specific filter factory must supply these stores; durable storage is not selectable through the included YAML factory. That factory can itself use the same external-filter registration contract.

Protect credential writes and coordinate refresh-token rotation for each session. The manager's mutex coordinates one manager instance. Multiple managers need session affinity or equivalent external coordination. The store traits do not provide transactions, distributed locking, high availability, or secret encryption automatically.

## Configuring the Pipeline

Place the PPE `policy` filter before routing and `workflow_delegation` after the router but before load balancing. Routing selects the target cluster before delegation policy runs. Route the control paths through the same chain. The example expects `/etc/praxis/ppe-api-key-policy.yaml` and the identity file referenced by that policy to be mounted into the Praxis container. The policy must resolve the distinct MAS API and Worker keys to the configured subjects in `authenticated_identity_namespace`.

The example selects PPE authentication for lifecycle operations. The optional MAS Worker SPIFFE proxy profile sets `workload_auth.jwt_svid_audience`; caller SVID validation authenticates the proxy request but does not grant INITIATE, ACQUIRE, or REVOKE permission. The chart rejects enabling that profile together with `mas.delegation.enabled`.

The extension crate includes HTTP pipeline tests for credential injection, header removal, revocation, and unauthenticated requests. The Python smoke test verifies filter auto-discovery in the standard Praxis executable.

## OpenShift Demo Deployment

The [Helm installation guide](../charts/workflow-delegation/README.md) covers existing-instance reuse, optional Operator and service installation, realm setup, and the ACME acceptance Job. Configure the image references and identity endpoints in Helm values. Supply administrator and caller credentials through existing Kubernetes Secrets.
