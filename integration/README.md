# Integrating with Praxis

Praxis Workflow Delegation runs inside a Praxis host process. The supplied host demonstrates public extension APIs and provides a buildable reference integration. The extension remains a separate crate so teams can use it in their own Praxis distribution.

## Building the Reference Host

Run these commands from the repository root:

```sh
python3 scripts/prepare-praxis.py
cargo build --locked -p praxis-workflow-host --features workflow-delegation
```

The preparation script fetches the Praxis revision listed in `upstream-revision.txt` and verifies that checkout. The Cargo workspace resolves all Praxis crates from that revision so Rust trait and type identities remain consistent.

`crates/workflow-host/src/lib.rs` creates the built-in filter registry, registers `workflow_delegation`, and adds a `PipelineExtension` factory. The factory provides the server-owned `SubRequestClient` through typed request context. The filter uses that shared client for bounded RHBK requests.

The server reconstructs pipeline extensions when it reloads configuration. The host also provides the runtime startup, TLS, routing, and connection handling from Praxis.

## Integrating into a Customer Host

Pin the extension to a reviewed release commit in the host's Cargo manifest:

```toml
[dependencies]
praxis-workflow-delegation-filter = { git = "https://github.com/vbelouso/praxis.git", rev = "<release-commit>" }
```

Use compatible Praxis crate versions from one release. Add the extension registration and transport hook to the server composition:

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

Pass the composition to `praxis::try_run_server_with_composition`. If the host uses Praxis's external-filter discovery, retain the crate's `praxis-filters` metadata marker and avoid registering the filter a second time.

## Configuring Production Storage

The built-in YAML factory uses `InMemoryDelegationStore` and `InMemoryCredentialStore` for integration validation. It requires `test_only_in_memory_storage: true`; those stores lose state after restart or pipeline reload.

For production use, implement `DelegationStore` and `CredentialStore` with durable, access-controlled backends. Construct `DelegationManager` with those stores and an `AuthorizationServer` implementation, then create `WorkflowDelegationFilter` with `with_manager`. Register a custom filter factory in the host. Protect credential writes and rotation, and coordinate refresh operations for each session across the serving topology.

The manager's mutex coordinates calls within one manager instance. A deployment with multiple managers must route a session to one manager or supply an external coordination mechanism. The store traits do not provide transactions, locking, high availability, or secret encryption automatically.

The extension uses the standard OAuth token introspection, refresh-token, and token-exchange operations. Praxis owns the workflow lifecycle and policy. RHBK remains the authorization server and token issuer.

## Configuring the Filter Pipeline

Place the `workflow_delegation` filter after the router and before load balancing. The router selects the target cluster before the delegation filter checks target policy. Configure the control paths in the same chain. Refer to [workflow-delegation.yaml](workflow-delegation.yaml) for the complete configuration shape.

The host must make `DelegationTransport` available through the pipeline extension hook. Without this hook, INITIATE and ACQUIRE fail closed because the filter has no outbound authorization-server client.
