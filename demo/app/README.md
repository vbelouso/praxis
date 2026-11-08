# ACME Demo Workloads

This standalone Rust application provides the ACME initiating caller, Orchestrator, Agent A, and Agent B roles. The Helm chart selects each role with `APP_ROLE`. These workloads validate the extension and are not part of the extension crate or Praxis runtime.

## Build the Workload Image

From the repository root, build and publish the demo image:

```sh
make publish-a2a QUAY_NAMESPACE=<registry-namespace>
```

Use `make image-a2a` to build without pushing and `make push-a2a` to push an existing local image. The Make targets select Podman when available and Docker otherwise. Authenticate with the selected engine before pushing. The default image tag is the full repository commit SHA. Build from a clean checkout and retain the build tag when pushing later.

Set `QUAY_REGISTRY`, `QUAY_NAMESPACE`, and `A2A_IMAGE_REPOSITORY` to select the image path. Set `A2A_TAG` to reuse a specific build tag. Run `make --no-print-directory image-refs` with the same overrides to print image references for Helm. The command does not check registry availability.

The [container build guide](../../integration/README.md#building-a-container-image) lists targets for both images. Set `images.app` to the published ACME reference and `images.praxis` to the published Praxis reference. The tags can differ.

The application has its own Cargo manifest and lockfile. Local compilation uses `cargo build --manifest-path demo/app/Cargo.toml --locked`. The ACME caller and Orchestrator present SPIFFE JWT-SVIDs to their destinations. Praxis presents a target-audience JWT-SVID to each Agent in `x-spiffe-jwt-svid`; Agents validate that identity through the ZTWIM Workload API and validate the separate short-lived OAuth token through RHBK. The [OpenShift chart](../../charts/workflow-delegation/README.md) mounts the ZTWIM CSI socket into every application workload.
