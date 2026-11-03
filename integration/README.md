# Local Praxis Integration

This guide covers building and running the standard Praxis binary with the extension. Supply existing RHBK and SPIFFE endpoints in the local configuration. For a complete cluster demo, refer to the [OpenShift demo guide](../demo/openshift/README.md).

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
export SPIFFE_ENDPOINT_SOCKET=unix:///run/spire/sockets/agent.sock
target/debug/praxis -c integration/workflow-delegation.yaml
```

The example requires deployment-specific endpoint, TLS, identity, and target settings before use.

## Building a Container Image

Build the Praxis runtime image locally from the repository root:

```sh
make container-image IMAGE_REPOSITORY=praxis-workflow-delegation
```

The target prepares the pinned source and resolves its extended dependency graph into the runtime lockfile, then runs Podman when it is installed. It selects Docker when Podman is unavailable. Set `CONTAINER_ENGINE=docker` or `CONTAINER_ENGINE=podman` to choose explicitly. The default namespace is `vbelouso`. Set `QUAY_REGISTRY`, `QUAY_NAMESPACE`, and `IMAGE_REPOSITORY` to select another image path. Without `QUAY_NAMESPACE`, the target uses the local image name `praxis-workflow-delegation`.

The image tag defaults to the full Git commit SHA from this repository, which identifies the extension and its pinned Praxis source revision. Build from a clean checkout so the tag identifies the source. The image remains local until you push it to a registry:

```sh
podman push "quay.io/vbelouso/praxis-workflow-delegation:$(git rev-parse HEAD)"
```

Use `docker push` instead when Docker built the image. Replace the registry path when overriding the Make variables. Use the resulting commit SHA tag for `images.praxis` in Helm values.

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

Place `workflow_delegation` after the router and before load balancing. Routing selects the target cluster before delegation policy runs. Route the control paths through the same chain. Refer to [workflow-delegation.yaml](workflow-delegation.yaml) for the configuration shape.

The extension crate includes HTTP pipeline tests for credential injection, header removal, revocation, and unauthenticated requests. The Python smoke test verifies filter auto-discovery in the standard Praxis executable.

## OpenShift Demo Deployment

The [Helm installation guide](../charts/workflow-delegation/README.md) covers existing-instance reuse, optional Operator and service installation, realm setup, and the ACME acceptance Job. Configure the image references and identity endpoints in Helm values. Supply administrator and caller credentials through existing Kubernetes Secrets.
