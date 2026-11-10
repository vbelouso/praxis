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

The live SPIFFE Workload API test requires a configured socket and JWT-SVID. The [Helm installation guide](../../charts/workflow-delegation/README.md) covers the OpenShift environment, optional prerequisites, and the `helm test` acceptance Job. The acceptance Job verifies MAS workflow completion; it does not yet verify the MAS-to-Praxis delegation lifecycle. Current implementation status and evidence are tracked in [IMPLEMENTATION.md](../../docs/IMPLEMENTATION.md) and the [OpenShift demo guide](../../demo/openshift/README.md).

## Local Validation Results

The following checks passed on November 10, 2026:

- `cargo +1.95.0 test --locked -p praxis-workflow-delegation-filter` passed 27 tests. One live Workload API test was ignored because it requires SPIFFE fixtures. Coverage includes reference recovery through manager and PPE HTTP paths, matching bindings, denied principals, unchanged subject/session state, and no authorization-server calls during recovery.
- `cargo +1.95.0 clippy -p praxis-workflow-delegation-filter --all-targets -- -D warnings` passed.
- `rustfmt +1.95.0 --edition 2024 --check` passed for the changed Rust files; stable rustfmt warned that nightly-only repository formatting options were ignored.
- `cargo +1.95.0 test --locked --manifest-path demo/app/Cargo.toml` passed six tests.
- `cargo +1.95.0 clippy --locked --manifest-path demo/app/Cargo.toml --all-targets -- -D warnings` passed.
- `PRAXIS_TEST_BINARY=target/debug/praxis python3 -m unittest discover -s tests -p 'test_*.py'` passed eleven tests, including standard CLI configuration validation, an HTTP 401 response from the registered filter, and three Helm-render regressions for keeping ACME on internal RHBK with a separate access-token audience when the MAS API uses an external issuer.
- `make binary` rebuilt the standard Praxis executable with the updated extension.
- `python3 -m py_compile` passed for the changed test and evidence scripts.
- Praxis `--validate` accepted the local PPE integration example with temporary policy and API-key identity files.
- `git diff --check` passed.

The HTTP lifecycle tests use a fake authorization server and test adapters. They verify PPE identity resolution through the real filter chain, credential injection, internal-header removal, reference recovery, retry and revocation behavior, and that an authenticated caller SVID alone cannot invoke lifecycle operations. They do not prove live RHBK refresh after token expiry.

No full container build or live OpenShift, RHBK, and SPIFFE workflow was run for these changes.

## Helm Chart Validation

Use `helm template --dry-run=server` to validate automatic discovery against the connected cluster. Offline strict Helm lint passed for the default and PPE values, and for an external Console issuer profile with ACME bootstrap enabled. Full chart rendering passed for default, PPE, SVID compatibility, and the external issuer profile. The external-issuer render confirms ACME client provisioning, token endpoint, and client-assertion audience remain on internal RHBK while the MAS API retains the Console issuer; the ACME token audience is independently configurable. The generated Praxis configuration parsed in each profile, and Helm rejected a configuration that enabled PPE lifecycle and SVID compatibility together. No live installation, admission dry-run, or acceptance flow has been run for this chart; current cluster queries require credentials that are unavailable.
