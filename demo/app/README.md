# ACME Demo Workloads

This standalone Rust application provides the ACME initiating caller, Orchestrator, Agent A, and Agent B roles. The Helm chart selects each role with `APP_ROLE`. These workloads validate the extension and are not part of the extension crate or Praxis runtime.

## Build the Workload Image

From the repository root, build and publish the demo image:

```sh
podman build -f demo/app/Containerfile \
-t quay.io/<registry-namespace>/workflow-delegation-a2a:<version> demo/app
podman push quay.io/<registry-namespace>/workflow-delegation-a2a:<version>
```

Use Docker instead of Podman when required. Set `images.app` in the chart values to the published image reference. Build the [Praxis image](../../integration/README.md#building-a-container-image) separately and set `images.praxis` to its reference.

The application has its own Cargo manifest and lockfile. Local compilation uses `cargo build --manifest-path demo/app/Cargo.toml --locked`. Workload execution requires the RHBK, SPIFFE, and service settings supplied by the [OpenShift chart](../../charts/workflow-delegation/README.md).
