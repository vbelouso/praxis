# Validation

The automated tests cover session lifecycle behavior, authorization policy, renewable-credential rotation, storage and authorization-server failures, and HTTP pipeline operation without additional pipeline extensions.

Run the checks from the repository root:

```sh
python3 scripts/prepare-praxis.py
python3 scripts/build-praxis.py
cargo test --locked --workspace --features workflow-delegation
cargo check --locked -p praxis-workflow-host --no-default-features
cargo clippy --locked --workspace --all-targets \
  --features workflow-delegation -- -D warnings
cargo +nightly-2026-03-28 fmt --all -- --check
PRAXIS_TEST_BINARY=target/debug/praxis \
  python3 -m unittest discover -s tests -p 'test_*.py'
```

The live SPIFFE Workload API test requires a configured socket and JWT-SVID. The OpenShift integration test requires the cluster, RHBK, SPIFFE, and image-registry resources described in the [integration test guide](tests/e2e/openshift/README.md). A recorded run is documented in [OpenShift integration results](tests/e2e/openshift/integration-results.md).

## Local Validation Results

The following checks passed on November 2, 2026:

- `python3 scripts/build-praxis.py` built the standard Praxis 0.7.4 executable with default features and filter auto-discovery.
- `cargo test --workspace --features workflow-delegation` passed 18 tests. One live Workload API test was ignored because it requires SPIFFE fixtures.
- `cargo check --locked -p praxis-workflow-host --no-default-features` passed.
- `cargo clippy --locked --workspace --all-targets --features workflow-delegation -- -D warnings` passed.
- `cargo +nightly-2026-03-28 fmt --all -- --check` passed.
- `PRAXIS_TEST_BINARY=target/debug/praxis python3 -m unittest discover -s tests -p 'test_*.py'` passed eight tests, including standard CLI configuration validation and an HTTP 401 response from the registered filter.
- `git diff --check` passed.

The HTTP lifecycle test uses test authorization-server and workload-authentication adapters. It verifies credential injection, internal-header removal, and denial after revocation through the real pipeline without a transport hook. It does not prove live RHBK refresh after token expiry.

The container instructions passed the following BuildKit static check:

```sh
docker buildx build --check \
-f extensions/workflow-delegation-filter/tests/e2e/openshift/Containerfile.workflow-delegation .
```

A full container build and live OpenShift, RHBK, and SPIFFE workflow were not repeated for these changes.
