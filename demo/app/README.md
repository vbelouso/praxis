# ACME Demo Workloads

This standalone Rust application provides the ACME initiating caller, Orchestrator, Agent A, and Agent B roles. The Helm chart selects each role with `APP_ROLE`. These workloads validate the extension and are not part of the extension crate or Praxis runtime.

## Build the Workload Image

From the repository root, build and publish the demo image:

```sh
make a2a-image QUAY_NAMESPACE=<registry-namespace>
podman push "quay.io/<registry-namespace>/workflow-delegation-a2a:$(git rev-parse HEAD)"
```

The Make target selects Podman when available and Docker otherwise. Use `docker push` instead when Docker built the image. Both image targets use the full repository commit SHA as their default tag. Build from a clean checkout. Set `QUAY_REGISTRY`, `QUAY_NAMESPACE`, and `A2A_IMAGE_REPOSITORY` to select the A2A image path. Set `images.app` in the chart values to the published image reference. Build the [Praxis image](../../integration/README.md#building-a-container-image) separately and set `images.praxis` to its reference.

The application has its own Cargo manifest and lockfile. Local compilation uses `cargo build --manifest-path demo/app/Cargo.toml --locked`. Workload execution requires the RHBK, SPIFFE, and service settings supplied by the [OpenShift chart](../../charts/workflow-delegation/README.md).
