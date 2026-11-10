# Stage A Workflow Delegation Validation

> Historical report: this validation covers the retired Rust Orchestrator flow from 8 November 2026. It does not verify the current MAS-only architecture or MAS-to-Praxis delegation integration. Refer to the [current implementation plan](docs/IMPLEMENTATION.md) for status and remaining verification.

Date: 8 November 2026.

**Result: Stage A passed against the connected OpenShift cluster.** The stock Helm test completed successfully on release `workflow`, revision 8, at `2026-11-08T13:28:10Z`.

Stage A fixes Orchestrator authentication, chart audience configuration, and test compilation. The security and production work in WD-04 through WD-15 remains outside this change.

## Source Changes

The following files contain the implementation:

| File | Change |
| --- | --- |
| `demo/app/src/main.rs` | Parse the Bearer credential before SPIFFE validation, reuse the existing Workload API validator, require target audiences at startup, and use the validated settings during target calls. Add malformed and duplicate Bearer coverage. Remove two needless borrows reported by Clippy. |
| `charts/workflow-delegation/templates/config.yaml` | Derive Orchestrator audience environment variables from the existing rendered Praxis target configuration. |
| `extensions/workflow-delegation-filter/src/filter.rs` | Fix unit-test handling of the target validator's outer Result. Document the existing paired-map return type for Clippy. |
| `extensions/workflow-delegation-filter/tests/http_lifecycle.rs` | Normalize the expected JWT assertion consistently with the already normalized response. Runtime credential handling remains case-sensitive. |

This change includes only the Stage A implementation and this validation report. Existing unrelated working-tree changes are preserved.

## Local Verification

The following commands completed successfully:

```bash
cargo test --locked --workspace
cargo test --locked --manifest-path demo/app/Cargo.toml
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --manifest-path demo/app/Cargo.toml --all-targets -- -D warnings
cargo +nightly-2026-03-28 fmt --all -- --check
cargo +nightly-2026-03-28 fmt --manifest-path demo/app/Cargo.toml -- --check
helm lint charts/workflow-delegation \
  -f .local/live-validation/evidence/20261108T114955Z/current-source-values.json
git diff --check
```

Rust tests and Clippy use Rust 1.96.0. The extension suite passes 18 tests; one Workload API fixture test is explicitly ignored. The demo suite passes four tests. Helm lint reports no failed charts. Rendered Orchestrator audiences match the existing Agent A and Agent B target audiences.

The first test run exposed an existing case-normalization assertion error after the unit-test compilation fix. The first Clippy runs exposed the existing return-type complexity and needless borrows. These issues are corrected; final checks pass.

## Clean Session Baseline

All pre-existing online sessions in the dedicated `workflow-delegation` realm were signed out. The post-cleanup client-session statistics are empty, following zero reported offline sessions before cleanup, at `2026-11-08T12:26:38.869109+00:00`.

The rollout replaced Praxis and Orchestrator processes, clearing their volatile workflow and task state before acceptance. No other realm is signed out. RHBK client configuration, SPIFFE configuration, and security policies are not changed.

## Build and Live Acceptance

The following commands built and published both images, deployed the existing chart, and ran the unmodified acceptance workflow:

```bash
make publish-images TAG=e35cd5b3814585422e4a469d92095fefe678d251-stage-a-e324f2b28960
helm upgrade workflow charts/workflow-delegation \
  -n workflow-delegation \
  -f .local/live-validation/evidence/stage-a/values.json \
  --wait --timeout 10m
helm test workflow -n workflow-delegation --timeout 10m
python3 demo/openshift/scripts/collect-evidence.py \
  --evidence .local/live-validation/evidence/stage-a
python3 demo/openshift/scripts/verify-run.py \
  --evidence .local/live-validation/evidence/stage-a
```

The temporary values reuse the existing RHBK and SPIFFE installations, disable discovery and realm bootstrap, and set `test.captureTokens: false`. They preserve the existing SPIFFE socket path, `/run/spire/sockets/spire-agent.sock`.

The first deployment, revision 7, failed because local Podman `RepoDigests` differed from the manifests published to Quay. The cluster reported `manifest unknown`. The references were corrected using the remote manifests, and the same Helm upgrade succeeded as revision 8. No application or chart workaround was required.

The remote digests were checked with:

```bash
skopeo inspect --no-creds --authfile /dev/null --format '{{.Digest}}' \
  docker://quay.io/vbelouso/praxis-workflow-delegation:e35cd5b3814585422e4a469d92095fefe678d251-stage-a-e324f2b28960
skopeo inspect --no-creds --authfile /dev/null --format '{{.Digest}}' \
  docker://quay.io/vbelouso/workflow-delegation-a2a:e35cd5b3814585422e4a469d92095fefe678d251-stage-a-e324f2b28960
```

The deployed container image IDs match these remote digests:

| Image | Digest |
| --- | --- |
| `quay.io/vbelouso/praxis-workflow-delegation` | `sha256:98905a034c6736f2eccb900134c798d12ab42fbbd62c5bd907cc11d8dc618d49` |
| `quay.io/vbelouso/workflow-delegation-a2a` | `sha256:5efce06d2c1d8d64d29f66deac4f247ef419b11cb0de96651b4035c4ff1e6416` |

The image tag identifies this uncommitted Stage A build. It is not a new Git commit. The evidence directory records the implementation patch and final source-file hashes; the final patch SHA-256 is `7777770a42fba15e0fb217e1474663e4edb1a50ccd4aa28fffbca27db5a352cd`.

## Live Workflow Evidence

The realm session statistics were checked again immediately before acceptance: empty at `2026-11-08T13:25:26.944684Z`. All four service workloads had rolled to new processes. The acceptance Job started at `13:26:01Z` and succeeded at `13:28:10Z`.

All times below are UTC on 8 November 2026.

| Step | Observed result |
| --- | --- |
| Caller authentication and task submission | ACME obtained and validated a real JWT-SVID for audience `workflow-orchestrator`. The Orchestrator accepted the Bearer-authenticated A2A request and returned a task ID. |
| INITIATE | Praxis returned `201` at `13:26:07`; a new delegation session was created for the workflow. |
| Agent A | Praxis returned `200` at `13:26:07`. Agent A validated the Praxis JWT-SVID and its target OAuth credential. |
| Original token expires | Token_A was issued at `13:26:05` (`iat=1794144365`) and expired at `13:28:05` (`exp=1794144485`). |
| Later Agent B operation | Praxis returned `200` at `13:28:07`, two seconds after Token_A expiry. Agent B validated the Praxis JWT-SVID and a newly issued target credential. |
| Subject and audience | Both target tokens retained issuer `https://workflow-rhbk.apps.cn-ai-lab.2vn8.p1.openshiftapps.com/realms/workflow-delegation` and subject `420c4cea-11fd-4927-b33d-5d18714e7cb1`. Their audiences were exclusively `agent-a` and `agent-b`, respectively. |
| Short-lived execution credentials | Agent A: `iat=1794144367`, `exp=1794144412`. Agent B: `iat=1794144487`, `exp=1794144532`. Both lifetimes were 45 seconds; their token IDs differed. |
| Header containment | Both Agents reported no internal workflow/session headers. They received `Authorization` and the separate `x-spiffe-jwt-svid` header. |
| REVOKE | Praxis returned `204` at `13:28:07`. |
| ACQUIRE after revocation | Praxis returned `403` at `13:28:07`. |
| Final authenticated polling | The ACME caller retrieved `TASK_STATE_COMPLETED` through the existing Bearer-authenticated task polling loop. The returned artifact satisfied the stock acceptance assertions. |

The caller identity was `spiffe://apps.cn-ai-lab.2vn8.p1.openshiftapps.com/ns/workflow-delegation/sa/workflow-acme-agent`. Both downstream Agents validated the immediate workload identity `spiffe://apps.cn-ai-lab.2vn8.p1.openshiftapps.com/ns/workflow-delegation/sa/workflow-praxis`.

No original OAuth token is attached to continuation or polling requests. `run_acme_agent()` drops the initiating token after submission; `run_delegation_workflow()` zeroizes its copy after INITIATE. `DelegationManager::acquire()` loads the stored renewable credential, refreshes it, and exchanges the resulting base token for the target credential on every ACQUIRE. Agent B's successful request and newly issued credential therefore exercise this path after Token_A expiry. There is no callback to the original initiator to obtain another OAuth token.

`authenticate_agent_request()` validates the JWT-SVID through the Workload API, checks the expected Praxis SPIFFE ID, and calls `JwtVerifier::verify()` for RS256 signature, issuer, audience, and expiry validation. It also enforces the required scope. These checks executed before both successful Agent operations.

## Evidence and Verification Limits

The existing verifier reports **all 17 checks passed**. Before collection, all five workload logs were scanned in memory for raw JWTs; none were found. Raw-token capture remained disabled. No raw access token, refresh token, JWT-SVID, or client secret was intentionally persisted.

Restricted local evidence is under `.local/live-validation/evidence/stage-a/`:

- `baseline.json` and `pre-test-baseline.json`: session cleanup and immediate pre-test baseline.
- `build.json`, patch files, and `images.json`: build identification and remote image references.
- `pods.json`: running image IDs and Workload API mounts.
- `startup-checks.json`: both missing-audience configurations exit immediately with the missing variable named.
- `latest-acme-agent-result.json`, `latest-acme-agent-trace.json`, and `logs-20261108T132827242114Z/`: successful stock workflow claims and hop traces.
- `log-scan.json`: pre-collection raw-JWT scan results.
- `rhbk-events.json`: audit events were disabled and no stored events were available for this interval.

The evidence verifier checks reported claims, timestamps, headers, and statuses. Because raw tokens are absent, it explicitly skips independent signature revalidation. Runtime signature and SPIFFE validation occurred inside the deployed Agents and Orchestrator. The header evidence comes from the Agents' recorded received-header names.

RHBK audit logging was not enabled for this test, so there is no independent authorization-server audit trail of each refresh or exchange. The initial base token's expiry is not exposed in the stock evidence. The manager does not retain or reuse that initial base token: each ACQUIRE uses a refresh, including the successful later Agent B request. These distinctions limit the evidence and do not justify changing security settings to improve the result.

This stock scenario uses a user-session OAuth token obtained by the ACME workload, alongside SPIFFE workload authentication. It does not establish autonomous `client_credentials` renewable delegation. WD-04 through WD-15, production persistence, restart recovery, refresh rotation failure handling, actor lineage, and upstream session-expiry behavior remain outside Stage A.

There is no remaining blocker to the requested Stage A stock workflow. Passing this integration does not establish production readiness or resolve the broader protocol and security findings.
