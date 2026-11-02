# Validation

The automated tests cover session lifecycle behavior, authorization policy, renewable-credential rotation, storage and authorization-server failures, and filter transport integration.

Run the checks from the repository root:

```sh
cargo test --locked --workspace --features workflow-delegation
cargo check --locked -p praxis-workflow-host --no-default-features
cargo clippy --locked --workspace --all-targets \
  --features workflow-delegation -- -D warnings
cargo +nightly-2026-03-28 fmt --all -- --check
python3 -m unittest discover -s tests -p 'test_*.py'
```

The live SPIFFE Workload API test requires a configured socket and JWT-SVID. The OpenShift integration test requires the cluster, RHBK, SPIFFE, and image-registry resources described in the [integration test guide](tests/e2e/openshift/README.md). A recorded run is documented in [OpenShift integration results](tests/e2e/openshift/integration-results.md).
