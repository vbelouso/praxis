# Validation

The automated tests cover session lifecycle behavior, authorization policy, renewable-credential rotation, storage and authorization-server failures, and HTTP pipeline operation without additional pipeline extensions.

Run the checks from the repository root:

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

The live SPIFFE Workload API test requires a configured socket and JWT-SVID. The [Helm installation guide](tests/e2e/openshift/README.md) covers the OpenShift environment, optional prerequisites, and the `helm test` acceptance Job. A recorded run is documented in [OpenShift integration results](tests/e2e/openshift/integration-results.md).

## Local Validation Results

The following checks passed on November 3, 2026:

- `cargo test --offline --workspace` passed 18 tests. One live Workload API test was ignored because it requires SPIFFE fixtures.
- `cargo clippy --locked --offline --workspace --all-targets -- -D warnings` passed.
- `cargo +nightly-2026-03-28 fmt --all -- --check` passed.
- `PRAXIS_TEST_BINARY=target/debug/praxis python3 -m unittest discover -s tests -p 'test_*.py'` passed eight tests, including standard CLI configuration validation and an HTTP 401 response from the registered filter.
- `cargo metadata --manifest-path .build/runtime/Cargo.toml --locked --format-version 1` resolved the standard runtime dependency graph.
- `git diff --check` passed.

The HTTP lifecycle test uses test authorization-server and workload-authentication adapters. It verifies credential injection, internal-header removal, and denial after revocation through the real pipeline without a transport hook. It does not prove live RHBK refresh after token expiry.

The container instructions passed the following BuildKit static check:

```sh
docker buildx build --check \
-f extensions/workflow-delegation-filter/tests/e2e/openshift/Containerfile.workflow-delegation .
```

A full container build and live OpenShift, RHBK, and SPIFFE workflow were not repeated for these changes.

## Helm Chart Validation

Run `helm lint --strict` and `helm template` with deployment-specific values before installation. The application, prerequisite, and Operator charts passed local linting and rendering. No live cluster installation or acceptance flow has been run for these charts.
