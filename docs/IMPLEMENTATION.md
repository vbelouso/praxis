# Workflow Delegation Implementation Plan

**Plan basis:** [MAS workflow delegation design review](researches/mas-workflow-delegation-session-design-review.md), the current Praxis checkout, and the deployed MAS behavior recorded in that review.

**Scope:** This document tracks implementation of the MAS delegation integration. MAS is the workflow orchestrator. The separate Rust Orchestrator and its direct ACME caller are removed; the Rust demo retains Agent A, Agent B, and the ACME-to-MAS acceptance caller. The accepted design keeps the current Front Door and renewable authorization flow, and adds execution-specific initialization, request context, caller ownership, and terminal cleanup.

## Current Implementation Comparison

The following comparison separates code present in this checkout from behavior that the design review observed in the deployed MAS image.
It records the baseline when this plan was created; the task statuses and verification notes below track implementation progress after that comparison.

| Area | Present in this checkout | Missing or limited |
| --- | --- | --- |
| Delegation reference and session | Praxis creates an opaque 256-bit reference, stores it separately from the renewable credential, and records a workflow ID, subject, target allowlist, scope ceiling, and status. Refer to [session.rs](../extensions/workflow-delegation-filter/src/session.rs) and [manager.rs](../extensions/workflow-delegation-filter/src/manager.rs). | The session binds every operation to one SPIFFE ID. It does not distinguish the API initiator, Worker executor, and revocation authority. |
| OAuth renewal and target exchange | The RHBK adapter introspects the initiating access token, establishes renewable authorization, refreshes it, persists refresh-token rotation before target exchange, and obtains target-specific tokens. Refer to [rhbk.rs](../extensions/workflow-delegation-filter/src/rhbk.rs). | This flow is not connected to MAS submission. Praxis scope checks are local admission checks; the request does not ask RHBK to issue a particular OAuth scope. The issued scope still needs evidence. |
| Praxis lifecycle endpoints | INITIATE, ACQUIRE through routed A2A requests, and REVOKE exist. The filter validates a workflow ID and removes internal delegation headers from the downstream request. Refer to [filter.rs](../extensions/workflow-delegation-filter/src/filter.rs). | The filter authenticates all callers through SPIFFE JWT-SVID validation. It does not consume PPE's authenticated identity for MAS API-key callers. |
| Retry and cleanup behavior | ACQUIRE and REVOKE are serialized by a manager lock. Existing tests cover successful initiation, acquisition, rotation, and one-time revocation. Refer to [lifecycle.rs](../extensions/workflow-delegation-filter/tests/lifecycle.rs) and [http_lifecycle.rs](../extensions/workflow-delegation-filter/tests/http_lifecycle.rs). | INITIATE is not idempotent. Repeated REVOKE is denied, and a failed credential deletion has no retry path. The current manager has no execution index. |
| Storage and deployment | The workflow-delegation Helm chart deploys one Praxis replica and configures the Rust extension. Refer to [praxis.yaml](../charts/workflow-delegation/files/praxis.yaml) and [workloads.yaml](../charts/workflow-delegation/templates/workloads.yaml). | The extension accepts only explicitly test-only in-memory storage. A Praxis restart or filter reload loses all sessions and renewable credentials. This plan does not claim restart survival. |
| PPE identity | Praxis Core publishes an AuthenticatedIdentity extension, and the policy engine tests the identity/api-key resolver. Refer to [policy.md](../praxis-src/docs/filters/http/security/policy.md), [extensions.rs](../praxis-src/crates/filter/src/extensions.rs), and the policy engine identity tests. | The chart policy does not configure API-key identity resolution or project MAS API and Worker principals before the delegation filter. |
| MAS source and deployment | The chart deploys a MAS API and Worker fixture, an optional SPIFFE A2A sidecar, and a front-door test. The local A2A inventory uses direct Agent service URLs, and its blueprint states that delegation is not configured. The MAS application source is available in `/home/vbelouso/repo/projects/uei/mas` at commit `011ff75459fc8f29be086a3c0de6229957b41ad8`; it includes the reviewed Temporal workflow, A2A, auth, Docker, dependency lock, and tests. The review digest `sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b` has OCI source/revision labels matching that repository and commit, and both running MAS pods use that digest. | The chart still specifies mutable tag `quay.io/redhat-services-prod/mas-tenant/mas-api:latest`. On 2026-11-09, `latest` resolved to a different digest, `sha256:2bd28fd85ea94f8646f187e3223236d0ef63ffd75b01a8225fa4ab838e12428a`, with upstream revision `1405b47f35b3e9b810f1aa873e211ccb1676b5b7`, which is not present in either local checkout. The source used by the design review is identified, but the mutable chart tag can now deploy a different source revision. |
| MAS lifecycle integration | The Rust demo contains a separate MAS ACME harness and optional SPIFFE proxy. | MAS does not call INITIATE before Temporal start, does not propagate a delegation reference through RunContext, does not attach execution context to A2A calls, and does not revoke through terminal Temporal activities. The optional sidecar strips x-workflow-* headers. The ACME harness does not establish the composed MAS delegation lifecycle. |

## Accepted Design Decisions

The implementation follows these decisions from the final addendum in the design review:

- Create one delegation session for each MAS submission and use Option A: carry the opaque Praxis reference and parent Workflow ID.
- Treat identifiers as selectors and consistency checks, never as authorization. Authenticate each API or Worker call independently.
- Reuse the validated RH SSO ID Token to RHBK JWT Authorization Grant bridge and the existing RHBK refresh and Standard Token Exchange V2 sequence.
- Use PPE's identity/api-key resolver for two independent service keys. The MAS API uses its key for INITIATE and compensating REVOKE. The MAS Worker uses its key for ACQUIRE and lifecycle REVOKE.
- Add the reference to RunContext while retaining RunContext.credentials for existing MCP authentication and submitter tracing. Keep the ID token and renewable credential out of Temporal payloads.
- Keep the fixed Agent A and Agent B targets, the agent.invoke local scope ceiling, and the current Praxis ingress. Use pinned Agent Cards with Praxis endpoints for these resources.
- MAS is the only workflow orchestrator. Do not deploy or retain a separate Rust workflow Orchestrator or its direct ACME-to-Rust caller.
- Keep the MAS `OrchestratorNode` and Temporal session workflow as the orchestration implementation. “Remove the Rust Orchestrator” means removing the duplicate Praxis demo workflow only.
- Use PPE API-key identity resolution for MAS API and Worker delegation lifecycle requests. Preserve optional inbound JWT-SVID validation for the MAS Worker proxy compatibility profile, but do not grant lifecycle permissions to SVID identity. Keep this profile mutually exclusive with PPE lifecycle delegation. Praxis-to-Agent JWT-SVID issuance and the ACME-to-MAS RHBK client assertion remain separate uses of SPIFFE.
- Keep durable storage and cleanup after forced termination outside this initial integration unless the product owner confirms either requirement for the first rollout.

The Praxis chart contains a proposed contract for namespace `mas`, principals `mas-api` and `mas-worker`, and separate operator-provided service keys. The current MAS checkout remains at its reviewed baseline; it does not read the delegation settings, send `Token_A` to Praxis, or carry a delegation reference in `RunContext`. Do not place key material in Helm values or Temporal payloads.

## Architectural Decisions and Open Questions

Resolve the following items through the listed spikes or before the affected task starts. Resolved decisions are recorded with their scope; the plan does not assume an answer where the design review leaves one open.

| ID | Question or decision | Status and evidence |
| --- | --- | --- |
| DEC-01 | Which repository or build overlay owns the MAS Python source, and how does a changed image reach this chart? | Resolved for the reviewed baseline: `/home/vbelouso/repo/projects/uei/mas` at `011ff75459fc8f29be086a3c0de6229957b41ad8` contains the MAS tests and build files; OCI labels on the reviewed digest name the upstream MAS repository and the same revision. Both running MAS pods use that reviewed digest. The chart's mutable tag has since moved to an unavailable local revision; building and pinning the implementation image remains ENAB-02. |
| DEC-02 | What exact credential reaches MAS after the accepted bridge, and which issuer or issuers must MAS validate? | Resolved as the implementation contract after the user delegated the choice. The Console caller obtains internal RHBK `Token_A` from the accepted bridge and sends it on MAS submit as `X-Delegation-Subject-Token`; ACME obtains its own internal RHBK access token and uses the same header. MAS keeps the existing `Authorization` bearer for caller authentication, MCP, and tracing, and preserves it in `RunContext.credentials`. It passes the separate header value only to Praxis INITIATE as `x-workflow-subject-token`, authenticated with the MAS API service key. Neither the Console RH SSO ID token nor RHBK `Token_A` enters `RunContext`; Praxis remains responsible for introspecting `Token_A`. MAS's existing single-issuer validator remains for the caller bearer; no second issuer validation or new bridge implementation is added. The external Console caller source is not in these checkouts and must adopt this header contract before Console acceptance. |
| DEC-03 | Which fields define an identical INITIATE retry, including how Praxis confirms that the initiating subject has not changed without creating another renewable grant? | Resolved for PRX-02: require the same authenticated API principal, active introspected OAuth subject, target set, and scope set for the same Workflow ID. Introspection must not create a grant. An inactive or expired retry token is denied; raw token strings are never compared. |
| DEC-04 | What execution-index consistency boundary applies if Praxis has more than one process or pod? | Resolved for the first PoC: retain the chart's single Praxis replica and serialize within one manager/store. A multi-replica deployment needs a shared atomic execution index and is outside this milestone. |
| DEC-05 | Which stable API and Worker principal names and secret references are provisioned, and how does PPE namespace the projected subject? | Resolved as the Praxis chart contract: namespace `mas`; subjects `mas-api` and `mas-worker`; API-key directory and service-key Secrets are supplied by the operator through values. The chart renders distinct API and Worker settings. The directory Secret maps SHA-256 key hashes to those subjects; raw keys are not chart values. The current MAS baseline does not consume these settings because the user has prohibited MAS source changes. |
| DEC-06 | Does the first rollout require sessions to survive Praxis restart or filter reload? | Resolved per the accepted design scope: restart survival is out of scope for the initial PoC. Current in-memory storage loses session metadata and renewable credentials; a durability requirement expands the plan. |
| DEC-07 | What does Temporal expose for an ambiguous start timeout and for cancellation-safe cleanup activity execution? | The pinned MAS SDK behavior was exercised in a temporary implementation: `describe()` found an accepted start after a simulated lost response, and cancellation cleanup tests passed. Those MAS source and test changes were reverted after the user clarified that the MAS checkout must remain unchanged. Do not treat the removed tests as retained regression coverage. |
| DEC-12 | What should MAS do if both `start_workflow()` and the follow-up `describe()` fail, leaving Temporal start status unknown? | Recommendation, not selected or implemented: before Temporal start, persist a MAS-owned reconciliation record with the allocated Workflow ID, session ID, opaque delegation reference, state, timestamps, and last error. Do not store tokens, credentials, or `RunContext`. A reconciler retains the delegation while Temporal is unavailable and alerts on prolonged uncertainty. As a candidate retry contract, retry start with the same Workflow ID using conflict policy `USE_EXISTING` and reuse policy `REJECT_DUPLICATE`, then inspect the existing execution. Temporal documents at-most-one open execution per Workflow ID within a Namespace and these conflict/reuse policies; the closed-history retention boundary and behavior must be verified against the pinned `temporalio` 1.34.0 before implementation ([Temporal Workflow ID and Run ID](https://docs.temporal.io/workflow-execution/workflowid-runid); MAS `uv.lock` pins 1.34.0). An isolated `describe()` not-found after communication failures is not sufficient evidence that an in-flight start cannot still commit. Revoke only after a terminal execution or definitive proof that no execution can start; mark reconciliation complete after idempotent REVOKE succeeds. Early revocation could break a running workflow, while indefinite retention without reconciliation could leak the grant. Implementation remains blocked by the instruction not to change MAS. |
| DEC-13 | How can MAS recover if Praxis commits INITIATE but MAS crashes before it persists the returned reference? | Resolved by the user: add a Praxis recovery operation scoped to the authenticated API principal, Workflow ID, and unchanged target/scope bindings. It returns only the existing opaque reference and never creates, refreshes, or acquires a grant. It does not accept a replacement subject token or alter the stored OAuth subject; the grant remains bound to the subject authenticated during INITIATE. The API principal can initiate and revoke but cannot acquire. |
| DEC-08 | Does the configured RHBK issuance policy put agent.invoke on both target tokens, and is the ACME service-account grant renewable? | Local Praxis admission does not prove the issued scope. The prior ACME job did not establish successful Agent results or current issuer alignment. Capture claims and timings without raw tokens. |
| DEC-09 | Must a forced workflow termination, reset, or exhausted cleanup retries revoke automatically? | Resolved for the initial integration: the accepted design covers normal completion, failure, and cancellation only. Forced termination recovery remains out of scope unless separately required. |
| DEC-10 | Is a standalone Rust workflow Orchestrator retained as a fallback beside MAS? | Resolved by the user: no. MAS is the orchestrator. The Rust Orchestrator role, direct Rust caller path, route, config, and chart profile are removed. The Rust demo retains Agent A/B and the ACME-to-MAS acceptance caller. |
| DEC-11 | Can the optional MAS Worker SPIFFE proxy profile coexist with PPE lifecycle delegation, and does its SVID authorize operations? | Resolved from the checked-in MAS proxy contract: no. `mas.enableSpiffe` enables optional caller SVID validation for proxy compatibility; it authenticates the request but grants no INITIATE, ACQUIRE, or REVOKE permission. `mas.delegation.enabled` selects PPE lifecycle authentication. The chart rejects both profiles enabled together. |

## Ordered Milestones and Tasks

Task status describes the current implementation state. TODO tasks are planned and not started. BLOCKED tasks need the stated prerequisite before implementation can begin.

### Milestone 0: Remove Integration Blockers

#### ENAB-01: Locate the MAS Source and Build Path

- **Objective:** Identify the editable MAS source checkout, test suite, and image build entry point for implementation.
- **Design sections:** Evidence and its limits; Ordered implementation checklist.
- **Dependencies:** None.
- **Implementation scope:** Locate the source repository or build overlay, verify the relevant review paths exist, and identify its tests and image build entry point. Track mapping the source to the reviewed image and replacing the chart's mutable tag separately in ENAB-02.
- **Acceptance criteria:** An identified local MAS checkout contains the reviewed files, its tests, and an image build entry point.
- **Required tests and verification:** Inspect the Temporal, A2A, auth, and `RunContext` paths named in the review; record the source revision and repository cleanliness. No feature test is required for this source-discovery task.
- **Status:** DONE. The source checkout is `/home/vbelouso/repo/projects/uei/mas`, based on `011ff75459fc8f29be086a3c0de6229957b41ad8`. It contains the reviewed MAS paths, tests, `Dockerfile`, `pyproject.toml`, and `uv.lock`. Its working tree is clean; no MAS implementation changes are retained. This establishes a source/build path, not provenance for an implementation image.

#### ENAB-02: Verify and Pin the MAS Deployment Image

- **Objective:** Tie the MAS source used for implementation to an immutable image used by the chart.
- **Design sections:** Evidence and its limits; Ordered implementation checklist; Final acceptance evidence.
- **Dependencies:** ENAB-01.
- **Implementation scope:** Build the completed MAS implementation from the selected source checkout through its supported pipeline, then update the MAS chart image reference to the resulting immutable digest. Keep the current review baseline digest recorded for comparison.
- **Acceptance criteria:** The implementation source revision and resulting image digest are recorded together, and the chart renders that digest rather than `latest`.
- **Required tests and verification:** Verify build metadata or pipeline provenance; render the chart and assert the immutable image reference. Do not infer provenance from matching filenames alone.
- **Status:** BLOCKED by the explicit instruction not to change MAS and the unavailable build/publish path for a changed MAS image. The reviewed baseline provenance is confirmed (`011ff75459fc8f29be086a3c0de6229957b41ad8` → `sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85`), but no MAS implementation changes are retained. A local Podman build reached the Dockerfile step that downloads `https://certs.corp.redhat.com/certs/Current-IT-Root-CAs.pem`, then failed with `curl: (6) Could not resolve host: certs.corp.redhat.com`; a host lookup also returned no address. The configured Konflux pipelines require a GitLab pull-request or push event; the user has not authorized a commit or push. The image was not built, and the chart still uses `latest`. Do not pin the baseline digest as if it contained implementation changes.

#### SPIKE-01: Define INITIATE Retry Equivalence

- **Objective:** Specify when an INITIATE retry returns an existing reference and when Praxis rejects the request.
- **Design sections:** Retries, concurrency, and revocation; Options A and B; Minimal implementation outline.
- **Dependencies:** None.
- **Implementation scope:** Resolve DEC-03 and DEC-04. Define the trusted execution key, immutable request fields, initiating-subject comparison, concurrent requests, and required process or storage boundary. Preserve the rule that a new public submission creates a new execution.
- **Acceptance criteria:** A short contract lists same-request retry, changed-subject, changed-scope, changed-target, revoked execution, concurrent retry, and multi-replica outcomes.
- **Required tests and verification:** PRX-02 adds manager tests proving duplicate active retries inspect the subject without creating another renewable grant; changed subject, scope, or target and revoked execution are denied; a different Workflow ID creates a new reference; and concurrent requests establish once. Include an inactive or expired Token_A case.
- **Status:** DONE. Contract: index by the configured trusted deployment scope and parent Workflow ID; equivalent retries require the same authenticated initiator, active introspected OAuth subject, canonical target set, and canonical scope set. Reuse the reference only while active. Reject an inactive/expired retry token, changed bindings, or a revoked execution. A new Workflow ID always establishes a new grant. Serialize lookup and creation within the manager. The first PoC remains a single Praxis replica because the chart uses one replica and the stores are process-local; multi-replica uniqueness needs a shared atomic index. Restart survival remains out of scope under DEC-06.

#### SPIKE-02: Verify Temporal Start and Cancellation Semantics

- **Objective:** Confirm the recovery behavior required by submit compensation and terminal cleanup.
- **Design sections:** Proposed execution sequence; Ordered implementation checklist; Final acceptance evidence.
- **Dependencies:** ENAB-01.
- **Implementation scope:** Resolve DEC-07 against MAS's `TemporalSessionEngine` and `SessionWorkflow` using the pinned Temporal SDK. Confirm how to query an ambiguous start by the preallocated Workflow ID and how cancellation-safe activity retries execute.
- **Acceptance criteria:** The design identifies the concrete Temporal APIs and retry policy for ambiguous start, cancellation, and REVOKE transport failure without rerunning graph work.
- **Required tests and verification:** Add a focused Temporal integration test that starts, cancels, and retries cleanup for one execution, and one test for an ambiguous start response.
- **Status:** DONE as SDK behavior evidence; its temporary tests are not retained. During the temporary MAS implementation, the focused suite passed 41 tests, including `test_cancellation_handler_retries_cleanup_without_resuming_workflow` and `test_temporal_can_reconcile_a_start_response_lost_after_acceptance`; four optional guardrail cases were deselected because `ask_guardrails` was unavailable. The tests confirmed lookup by Workflow ID after an accepted start response is lost and cleanup retry after cancellation. The MAS changes and tests were reverted, so this is not current MAS regression coverage.

#### SPIKE-03: Confirm the Accepted Bridge Handoff

- **Objective:** Record the existing bridge's credential handoff contract for Console and ACME.
- **Design sections:** Initiating OAuth credential contract; Connect the validated Console bridge to delegation establishment.
- **Dependencies:** ENAB-01.
- **Implementation scope:** Resolve DEC-02 by inspecting the validated PoC artifacts and the MAS authentication path. Identify which token MAS presents, which RHBK access token becomes Token_A, and which issuer validation applies. Preserve the caller credential needed by MCP and tracing. Do not repeat external-to-internal bridge feasibility testing.
- **Acceptance criteria:** A reviewed credential-flow record distinguishes the Console access token, RH SSO ID token, and RHBK Token_A, and records issuer, audience, mapped subject, and expiry without token values. It documents whether the existing single-issuer validator is sufficient.
- **Required tests and verification:** Compare the PoC's retained validation evidence with the source and runtime configuration identified by ENAB-01. Verify that ACME client provisioning does not depend on the Console issuer.
- **Status:** DONE. The accepted PoC confirms the RH SSO ID token is used as the JWT Authorization Grant assertion and returns RHBK access token `Token_A` separately. By delegated implementation decision, Console and ACME pass that value on the MAS submit request as `X-Delegation-Subject-Token`; MAS forwards it only to Praxis INITIATE, while its authenticated `Authorization` bearer stays in the existing caller/MCP path. The API and Worker service keys remain separate PPE identities. Praxis introspects `Token_A`; MAS does not add a second issuer validator. The chart provisions the ACME federated client in internal RHBK whenever MAS is enabled and RHBK bootstrap is enabled, independently of the MAS API's Console issuer override. The ACME acceptance job uses internal RHBK for its client assertion and service-account grant; `tests/test_chart_acme_issuer.py` and external-issuer Helm rendering verify this split. Console caller integration is an explicit external acceptance dependency, not an unresolved MAS credential contract.

### Milestone 1: Establish the Praxis Session Contract

#### PRX-01: Add Operation-Specific Principal Authorization

- **Objective:** Separate the initiator, executor, original OAuth subject, and revocation authority in the Praxis session contract.
- **Design sections:** The ownership model needs four separate actors; PPE already provides a usable identity contract; Minimal implementation outline.
- **Dependencies:** None.
- **Implementation scope:** Replace the SPIFFE-only manager input and bound_spiffe_id equality with an authentication-neutral principal. Store the initiator and configured executor and revoker policy separately. Consume PPE `AuthenticatedIdentity` for lifecycle authorization. Preserve an optional inbound SPIFFE authenticator for the MAS proxy compatibility profile, but never treat its principal as lifecycle authority. Preserve root_subject, workflow correlation, target and scope ceilings, status, and secret reference.
- **Acceptance criteria:** API, Worker, and lifecycle authorities can be configured independently; a principal with no operation permission is denied; the workflow ID and target checks remain; SVID-only callers cannot invoke lifecycle operations.
- **Required tests and verification:** Extend manager tests for allowed and denied principals on INITIATE, ACQUIRE, and REVOKE. Run lifecycle, HTTP lifecycle, proxy, and PPE filter-chain tests. Verify the optional SVID profile rejects invalid credentials, returns 400 when required workflow context is absent, and returns 403 with complete context because SVID identity alone cannot authorize ACQUIRE.
- **Status:** DONE. `cargo +1.95.0 test --locked -p praxis-workflow-delegation-filter` passed 27 tests; one live Workload API test was ignored. Clippy passed for all extension targets. PPE API, Worker, and outsider permissions pass through the filter chain. A valid SVID without workflow context returns 400. SVID-only ACQUIRE and REVOKE with context and INITIATE and RECOVER requests return 403; invalid SVID returns 401. PPE identities retain operation-specific authorization, and Praxis-to-Agent JWT-SVID issuance remains available.

#### PRX-02: Make INITIATE and REVOKE Retryable

- **Objective:** Make one MAS execution map to one delegation reference across retries and allow authorized cleanup to retry credential deletion.
- **Design sections:** Retries, concurrency, and revocation; Options A and B; Proposed execution sequence.
- **Dependencies:** PRX-01 and SPIKE-01.
- **Implementation scope:** Add an execution index to the delegation store and serialize lookup plus creation. Return the existing reference only for an equivalent, active execution. Reject changed bindings and revoked executions. Make repeated REVOKE recheck authority and retry deletion while keeping the session revoked. Preserve ACQUIRE refresh, rotation, and target exchange ordering.
- **Acceptance criteria:** Identical INITIATE retries return the same reference without another renewable-grant establishment. Different submissions receive different references. Changed bindings are denied. A failed credential deletion can be retried without reactivating the session. ACQUIRE after revocation is denied.
- **Required tests and verification:** Extend [lifecycle.rs](../extensions/workflow-delegation-filter/tests/lifecycle.rs) with concurrent and sequential INITIATE retries, changed-binding denial, deletion failure and retry, repeated authorized REVOKE, unauthorized REVOKE, and post-revocation ACQUIRE denial. Retain the existing rotation regression tests.
- **Status:** DONE. The lifecycle, HTTP lifecycle, and proxy suites pass (15 tests total): `cargo +1.95.0 test -p praxis-workflow-delegation-filter --test lifecycle --test http_lifecycle --test proxy`. `cargo +1.95.0 clippy -p praxis-workflow-delegation-filter --all-targets -- -D warnings` passes. Duplicate INITIATE introspects the active subject without issuing another grant, checks canonical bindings, and serializes concurrent retries; repeated REVOKE retries idempotent credential deletion while preserving the revoked state.

#### PRX-03: Configure PPE Authentication and Test the Filter Chain

- **Objective:** Verify the selected API-key identity contract through the real Praxis filter chain.
- **Design sections:** PPE already provides a usable identity contract; Minimal MAS-to-Praxis authentication contract; Ordered implementation checklist.
- **Dependencies:** PRX-01 and PRX-02.
- **Implementation scope:** Add the header-phase identity/api-key policy before workflow_delegation in [praxis.yaml](../charts/workflow-delegation/files/praxis.yaml). Add separate API and Worker key references and subject projection in the Helm templates without embedding key material in values. Make the PPE lifecycle profile and optional SVID compatibility profile mutually exclusive, and test each profile through the Praxis filter chain.
- **Acceptance criteria:** The API principal can INITIATE and retry; the Worker principal can ACQUIRE and REVOKE; an unauthorized principal is denied; an invalid key is rejected; a repeated REVOKE succeeds; and ACQUIRE after revocation fails. Praxis-to-Agent SVID issuance remains available.
- **Required tests and verification:** Add tests/ppe_authentication.rs for the filter-chain boundary and extend lifecycle.rs. Verify the identity/api-key resolver fixture in the policy engine, including the `Bearer mas_` prefix, denied keys, and missing identity. Render the default and MAS delegation chart configurations and validate the values schema and generated Praxis policy.
- **Status:** DONE. `cargo +1.95.0 test --locked -p praxis-workflow-delegation-filter` passed 27 tests; one live Workload API test was ignored. `cargo +1.95.0 clippy -p praxis-workflow-delegation-filter --all-targets -- -D warnings` passed. The PPE filter-chain test uses the chart's API-key policy and covers API INITIATE/retry/recovery, Worker ACQUIRE/REVOKE, invalid and missing keys, outsider denial, and ACQUIRE after revocation. Strict Helm lint passed for default and PPE values. Rendered default, PPE, and SVID compatibility configurations parsed successfully; Helm schema validation rejected simultaneous PPE lifecycle and SVID compatibility profiles. The standard Praxis binary validated the local PPE integration example with temporary policy and key files.

#### PRX-04: Remove the Standalone Rust Orchestrator

- **Objective:** Make MAS the only workflow orchestrator, remove the separate Rust workflow implementation, and preserve the ACME-to-MAS acceptance path.
- **Design sections:** MAS application session and execution; A2A integration; Initiating OAuth credential contract; Accepted design addendum and user clarification that MAS is the orchestrator.
- **Dependencies:** PRX-03.
- **Implementation scope:** Remove the Rust Orchestrator role, direct ACME-to-Rust caller flow, orchestrator route/configuration, and chart profile. Preserve Agent A/B, the MAS ACME acceptance caller, MAS API/Worker workloads, the optional MAS Worker SPIFFE proxy, and SPIFFE credentials used for downstream Agents and MAS federation. Keep ACME client bootstrap and token acquisition on internal RHBK regardless of the MAS API's Console issuer override; configure the ACME access-token audience separately.
- **Acceptance criteria:** No standalone Rust Orchestrator workload, route, role, or direct caller remains in the app or chart. MAS remains deployed as the orchestrator; Agent A/B and ACME-to-MAS acceptance remain selectable. An external MAS API issuer does not disable internal ACME client provisioning or change the ACME token endpoint, client-assertion audience, or independently configured access-token audience.
- **Required tests and verification:** Run the demo app unit tests and chart lint/render checks for default and MAS configurations. Render an external Console issuer profile and verify the internal RHBK ACME client, token endpoint, assertion audience, and separate access-token audience while preserving the MAS API issuer. Search chart resources and app roles for the removed Rust path; review the MAS acceptance job and ensure it still selects `mas-acme-agent`.
- **Status:** DONE. `cargo +1.95.0 test --locked --manifest-path demo/app/Cargo.toml` passed (6 tests), `cargo +1.95.0 clippy --locked --manifest-path demo/app/Cargo.toml --all-targets -- -D warnings` passed, and formatting checks passed. The ACME helper requires the configured Agent A and Agent B UIDs in successful results and dispatches, rejects repeated or unexpected UIDs, and records the verified UIDs in trace evidence. Offline Helm lint and default/MAS renders passed with an explicit apps domain. Six tests in `tests/test_chart_acme_issuer.py` verify internal RHBK provisioning, token endpoint and assertion audience, independent/defaulted ACME access-token audience, preservation of the external MAS API issuer/audience, configurable expected Agent UIDs, and rejection of duplicate UIDs. The app has no Orchestrator role, workflow implementation, or direct ACME-to-Rust client. The chart has no Rust profile, route, ConfigMap, or Deployment. Rendered resources contain MAS API/Worker, Agent A/B, and the MAS ACME test, with no Rust Orchestrator resources.

#### SPIKE-04: Verify Target Token Claims and ACME Renewability

- **Objective:** Establish that RHBK policy produces the claims required by both target Agents and that ACME can establish renewable authorization.
- **Design sections:** Renewable authorization implementation; Initiating OAuth credential contract; Agent selection and discovery.
- **Dependencies:** PRX-03.
- **Implementation scope:** Resolve DEC-08 using a known supported RHBK initiating credential and the ACME service-account credential. Verify Agent A and Agent B target audiences, issuer, mapped subject, agent.invoke scope, expiry, and refresh-token rotation.
- **Acceptance criteria:** Evidence establishes both target token profiles and ACME renewable-grant behavior without logging raw tokens. If RHBK policy does not issue the expected scope, record the policy change required before MAS acceptance.
- **Required tests and verification:** Run a focused live acquisition for each target, then a second acquisition using the rotated renewable credential. Verify claims from Agent-side evidence and record token acquisition and expiry times.
- **Status:** BLOCKED by unavailable live cluster access and missing RHBK claim evidence. The retained ACME pod log shows two Agent dispatches and responses but `failure_recorded=true`; cleanup returned 403. It records no successful Agent claims or refresh rotation. Current verification could not inspect the release or Secret references: `helm status workflow -n workflow-delegation --output json` reported that the cluster requires client credentials, and `oc get secrets` and `oc get pods` returned Unauthorized. Keep token capture disabled. A focused live Praxis acquisition and a second acquisition after Token_A expiry remain required. This task depends on PRX-03, which is complete; it does not depend on building a new MAS image.

#### SPIKE-05: Define Recovery for a Lost INITIATE Response

- **Objective:** Resolve the DEC-13 crash window without persisting `Token_A` or creating a second delegation grant.
- **Design sections:** Retries, concurrency, and revocation; Minimal implementation outline; DEC-13.
- **Dependencies:** PRX-02 and PRX-03.
- **Implementation scope:** Define an authenticated recovery operation for a grant that Praxis created before MAS durably stored its reference. Scope lookup to the MAS API principal, parent Workflow ID, and immutable target/scope bindings. Return only the reference and preserve the subject stored by INITIATE. The recovery operation does not create, refresh, acquire, revoke, or rebind a grant.
- **Acceptance criteria:** The contract specifies authorization, idempotency, subject binding, mismatched-binding rejection, and response data. A repeated recovery returns only the same opaque reference. The API principal cannot use this operation to obtain target credentials or establish another grant.
- **Required tests and verification:** Review the configured principal policy and add manager and HTTP-filter tests under PRX-05 for repeated recovery, wrong principal, changed targets or scopes, absent or inactive grants, and no authorization-server create or refresh calls.
- **Status:** DONE. The user selected this contract. PRX-05 implements the recovery path and verifies its authorization and no-mutation behavior.

#### PRX-05: Recover an Existing INITIATE Reference

- **Objective:** Let the authenticated MAS API recover a reference when Praxis committed INITIATE but MAS lost the response before persisting it.
- **Design sections:** Retries, concurrency, and revocation; Minimal implementation outline; DEC-13.
- **Dependencies:** PRX-02, PRX-03, and SPIKE-05.
- **Implementation scope:** Add a dedicated POST recovery path that reads the authenticated principal, Workflow ID, target list, and scopes. Return the existing session reference only when the active session matches the original API principal and immutable bindings. Do not require or store `Token_A`; do not inspect the OAuth server or alter the stored subject; do not create, refresh, acquire, or revoke a session.
- **Acceptance criteria:** Repeated recovery returns the same reference for the same active session and bindings. Wrong principals, changed targets or scopes, absent sessions, and revoked sessions are denied. The API principal remains unable to ACQUIRE. Recovery makes no OAuth authorization-server calls and changes no session or credential state.
- **Required tests and verification:** Add manager tests for matching and mismatched requests, no authorization-server calls, and unchanged session/credential state. Add HTTP-filter and PPE filter-chain tests for API authorization, Worker and outsider denial, response shape, cache control, and method/path validation. Run the focused Praxis test and Clippy suites.
- **Status:** DONE. The extension test suite passes 27 tests with one live Workload API test ignored. Clippy passes for all extension targets. Manager tests verify stable reference recovery, unchanged stored subject and session metadata, denial for wrong principals or bindings, denial after revocation, and no authorization-server create, inspect, or refresh calls. HTTP and PPE tests verify the no-store response, API-only access, Worker/outsider denial, and SVID-only denial.

### Milestone 2: Connect MAS Submission to Praxis

#### MAS-01: Connect the Accepted Identity Bridge

- **Objective:** Make the accepted bridge's RHBK authorization available to the MAS submission path without creating another bridge implementation.
- **Design sections:** Initiating OAuth credential contract; Connect the validated Console bridge to delegation establishment; Ordered implementation checklist.
- **Dependencies:** ENAB-01, SPIKE-03, PRX-03, and SPIKE-04.
- **Implementation scope:** Accept `X-Delegation-Subject-Token` only on authenticated session submit requests and pass it as a distinct, transient service input. Do not include it in request logs, tracing attributes, `RunContext`, MongoDB, or Temporal payloads. Translate it to the Praxis INITIATE `x-workflow-subject-token` header; authenticate that call with the API service key. Configure API and Worker keys through runtime Secret references. Keep the caller `Authorization` credential in the current MCP and tracing path. Do not add an issuer validator or bridge implementation in MAS.
- **Acceptance criteria:** MAS distinguishes the caller bearer from bridge-issued `Token_A`; the submit route requires `Token_A` only when delegation is enabled; Praxis receives the API principal and `Token_A` separately; raw token values are absent from logs/traces; the API and Worker keys resolve to distinct stable principals. Console and ACME callers are documented to provide their respective internal RHBK token.
- **Required tests and verification:** Unit-test request parsing and header forwarding, missing-token behavior when delegation is enabled, legacy behavior when disabled, caller credential preservation, and log/trace redaction. Verify that ACME's client-credentials token acquisition does not depend on the Console issuer. Confirm Console caller adoption in the external acceptance environment.
- **Status:** BLOCKED by the explicit instruction not to change MAS. The Praxis ACME caller sends its RHBK access token in `X-Delegation-Subject-Token`, but the current MAS baseline does not parse or forward that header. The temporary MAS client, tracing changes, and tests were reverted. The external Console caller source is also absent from the available checkout and still must adopt the contract before live acceptance.

#### MAS-02: Initialize Delegation Before Temporal Start

- **Objective:** Create and propagate one Praxis delegation reference for each MAS submission.
- **Design sections:** MAS application session and execution; MAS propagation; RunContext compatibility adjustment; Proposed execution sequence.
- **Dependencies:** ENAB-01, MAS-01, PRX-02, PRX-03, PRX-05, SPIKE-02, and SPIKE-05.
- **Implementation scope:** Add optional delegation_session_id to RunContext while preserving credentials. Add the MAS outbound Praxis client and configuration. After parent Workflow ID allocation and before Temporal start, call INITIATE with fixed targets and scopes. If MAS loses the INITIATE response before saving the reference, call RECOVER with the same API principal, Workflow ID, targets, and scopes. Compensate definitive pre-start failures. For an ambiguous Temporal start, query the allocated Workflow ID before revoking. If start and query both fail, persist the DEC-12 reconciliation record and leave the delegation active. Let submit retries reuse the same execution; do not claim public submit idempotency.
- **Acceptance criteria:** Temporal receives the reference and original Workflow ID in its serialized context. A lost INITIATE response recovers the same reference without another grant or a changed stored subject. A submit retry for the same execution reuses its delegation. A later submission receives a new reference. Renewable credentials and the ID token never enter RunContext. Reconciliation survives MAS process restart, retains an active or uncertain workflow's delegation, and revokes only after a conclusive terminal or cannot-run result.
- **Required tests and verification:** Add unit tests for request construction and failure compensation, plus Temporal integration tests for successful start, definitive failure, and ambiguous start. Simulate loss of the INITIATE response and verify RECOVER returns the existing reference without another authorization-server call. Simulate loss of both the start response and the describe response, restart the reconciler, and verify that it retains the grant while Temporal remains unavailable. Verify that terminal and definitive cannot-run outcomes trigger idempotent REVOKE and that a non-definitive not-found response does not. Verify serialized RunContext compatibility and Worker retrieval from Temporal payloads.
- **Status:** BLOCKED by the explicit instruction not to change MAS. The current source does not call Praxis INITIATE, RECOVER, add `delegation_session_id` to `RunContext`, or compensate failed starts. A temporary implementation passed its focused tests but was reverted. DEC-12 remains a reconciliation recommendation; Praxis now provides the DEC-13 recovery endpoint, but the current MAS baseline does not call it.

### Milestone 3: Use Delegation for A2A Calls

#### MAS-03: Attach Delegation Context to A2A Requests

- **Objective:** Authenticate each delegated A2A request independently and provide the execution reference and correlation ID on every request.
- **Design sections:** A2A integration; Agent selection and discovery; RunContext compatibility adjustment; SPIFFE optionality.
- **Dependencies:** ENAB-01, MAS-02, and PRX-03.
- **Implementation scope:** Update the A2A node factory and node, the separate provider factory path, and provider/client request handling for discovery, send, polling, and streaming reconnect. For delegated requests, use the Worker service key and trusted execution context; fail closed when either is missing. Do not fall back to the submitter token or repeat the RH SSO grant. Preserve nondelegated A2A, MCP, and tracing behavior. Populate Agent A and Agent B cards and route their base and advertised interface URLs through Praxis.
- **Acceptance criteria:** Praxis receives the Worker principal, opaque reference, and original parent Workflow ID on each relevant request. Both routed targets acquire the correct target token. A delegated request with missing context fails closed. Existing MCP caller-token behavior and submitter attribution remain unchanged.
- **Required tests and verification:** Add focused transport tests for discovery, send, polling, and streaming reconnect headers, including the independent provider factory. Test that missing context does not use caller-token fallback. Verify both static Agent Cards and all advertised URLs. Do not claim live streaming support from the current non-streaming simulators.
- **Status:** BLOCKED by the explicit instruction not to change MAS. The current MAS baseline does not attach the Worker key, delegation reference, or Workflow ID to its A2A requests. The temporary request-context and streaming-resubscription implementation and its tests were reverted. The Praxis chart and Agent routes do not prove that MAS sends those headers; live target claims and streaming behavior remain unverified.

### Milestone 4: Revoke the Original Execution

#### MAS-04: Revoke Delegation Through Terminal Activities

- **Objective:** Revoke the delegation that belongs to the completed, failed, or cancelled execution.
- **Design sections:** MAS terminal lifecycle hooks; Proposed execution sequence; Ordered implementation checklist.
- **Dependencies:** ENAB-01, MAS-02, SPIKE-02, and PRX-02.
- **Implementation scope:** Add RevokeDelegationParams, a lifecycle activity, Worker registration, and cancellation-safe workflow cleanup. Pass the original parent execution context to REVOKE. Retry transport failures without rerunning graph work or replacing its business outcome. Do not look up a reference from MongoDB's mutable latest execution state.
- **Acceptance criteria:** Normal completion, failure, and cancellation all revoke the original reference. Authorized repeated cleanup succeeds. Unauthorized cleanup is denied. Subsequent ACQUIRE fails. The graph result remains the workflow result when cleanup retries.
- **Required tests and verification:** Add activity and workflow tests for completion, failure, cancellation, activity retry, and a later submission sharing the application session. Run the focused Temporal cancellation integration test from SPIKE-02.
- **Status:** BLOCKED by the explicit instruction not to change MAS. The current MAS baseline has no delegation REVOKE activity. The temporary lifecycle activity and cancellation cleanup code were reverted; Praxis REVOKE behavior remains covered by Praxis-side tests.

### Milestone 5: Verify the Composed Lifecycle

#### ACC-01: Run Console and ACME Acceptance

- **Objective:** Prove the integrated delegation lifecycle across the existing ingress, MAS, Temporal, Praxis, and both Agents.
- **Design sections:** Final acceptance evidence; Ordered implementation checklist.
- **Dependencies:** MAS-01, MAS-02, MAS-03, MAS-04, PRX-03, PRX-04, PRX-05, SPIKE-02, and SPIKE-04.
- **Implementation scope:** Extend the MAS front-door acceptance harness and the ACME harness to run the existing Agent A and Agent B workflow for both initiators. Reuse prior ingress and bridge evidence; verify the composed flow. Exercise another Worker receiving the serialized Temporal context if the configured task queue supports replacement.
- **Acceptance criteria:** One execution has one reference; an INITIATE retry reuses it; a later submission gets a different one. Pause and resume the Worker so the initial RHBK Token_A expires before acquisition. Both Agent results report success with the expected issuer, subject, target audience, agent.invoke scope, and valid expiry. Subsequent acquisitions use stored renewable authorization and rotation without another INITIATE or RH SSO grant. Normal completion, failure, and cancellation revoke the original execution. Existing MCP behavior, tracing, and Praxis lifecycle regressions remain intact.
- **Required tests and verification:** Run the Rust lifecycle and proxy suites, PPE filter-chain and retry tests, MAS unit and Temporal integration tests, focused A2A transport tests, Helm rendering and schema checks, and the live Console and ACME acceptance flows. Assert AgentResult success, completed downstream task state, and Agent evidence; MAS COMPLETED alone is insufficient. Confirm no standalone Rust Orchestrator resource is deployed. Record claims and credential timing without raw tokens.
- **Status:** BLOCKED by the explicit instruction not to change MAS, ENAB-02, SPIKE-04, external Console caller adoption, and live evidence. The current MAS front-door test creates a question/final-answer blueprint rather than invoking Agent A and Agent B. The ACME caller now requires successful results and dispatches for the configured Agent A and Agent B UIDs (`agent_a` and `agent_b` in the demo blueprint), rejects repeated or unexpected Agent UIDs, and its local tests pass. Verification passed with 6 Rust app tests, 6 focused chart tests, 14 repository Python tests, app Clippy and formatting, Helm lint, and `git diff --check`. The current MAS baseline ignores the proposed subject-token header, and the deployment uses a mutable image with delegation disabled. No live target-claim or renewable-token evidence exists.

## Requirements-to-Tasks Traceability

| Design requirement | Tasks |
| --- | --- |
| One opaque delegation reference per submitted execution; retain the Workflow ID check | PRX-02, MAS-02, ACC-01 |
| Do not treat identifiers or a valid Worker token as authorization | PRX-01, PRX-03, MAS-03 |
| Separate OAuth subject, API initiator, Worker executor, and revocation authority | PRX-01, PRX-03, MAS-01 |
| Use API and Worker service identities through PPE API-key resolution | PRX-03, MAS-01 |
| Preserve optional MAS Worker JWT-SVID authentication without granting lifecycle authority; keep it exclusive from PPE lifecycle mode | DEC-11, PRX-01, PRX-03 |
| Reuse the accepted RH SSO ID-token bridge and pass RHBK Token_A to existing renewal | SPIKE-03, MAS-01, ACC-01 |
| Keep ACME federated-client provisioning and internal RHBK token acquisition independent of the MAS Console issuer | SPIKE-03, PRX-04, SPIKE-04, ACC-01 |
| Carry bridge-issued RHBK Token_A separately from MAS caller Authorization and keep it out of logs and Temporal | DEC-02, MAS-01, MAS-02, ACC-01 |
| Preserve refresh, rotation ordering, target exchange, and target lifetime checks | PRX-02, SPIKE-04, ACC-01 |
| Make INITIATE idempotent for equivalent retries and distinguish new submissions | SPIKE-01, PRX-02, MAS-02, ACC-01 |
| Make REVOKE retryable after deletion failure and deny later ACQUIRE | PRX-02, PRX-03, MAS-04, ACC-01 |
| Carry the opaque reference in RunContext without removing credentials or storing renewable secrets | MAS-02, MAS-03 |
| Authenticate A2A calls independently and propagate execution context on discovery, send, polling, and reconnect | MAS-03 |
| Use fixed Agent A and Agent B routes with pinned Agent Cards | MAS-03, ACC-01 |
| Revoke using the original execution context on completion, failure, and cancellation | SPIKE-02, MAS-04, ACC-01 |
| Handle definitive and ambiguous Temporal start failures without revoking a running execution | SPIKE-02, MAS-02 |
| Recover an INITIATE reference after a MAS crash without persisting Token_A or creating a second grant | SPIKE-05, PRX-05, MAS-02 |
| Preserve MCP caller-token behavior, submitter tracing, and nondelegated A2A; make MAS the sole orchestrator and remove the standalone Rust workflow | PRX-04, MAS-01, MAS-03, ACC-01 |
| Preserve Praxis-to-Agent JWT-SVID issuance and the ACME-to-MAS workload assertion | PRX-04, MAS-03, ACC-01 |
| Verify target claims and ACME renewable authorization without raw token logging | SPIKE-04, MAS-01, ACC-01 |
| Keep ingress topology and existing MAS session and chat state contracts | MAS-02, MAS-04, ACC-01 |
| Keep restart durability and forced-termination cleanup explicit rather than implied | DEC-06, DEC-09, ENAB-01 |
| Build and deploy MAS from a source revision associated with an immutable image digest | ENAB-02, ACC-01 |

## Risky Assumptions Requiring a Spike

Complete these checks before relying on the corresponding behavior:

- **MAS image provenance (blocked):** ENAB-02's local image build stopped because `certs.corp.redhat.com` did not resolve. A mutable latest tag cannot establish that the deployed code matches the editable source; resume the build through a path that can obtain the required corporate certificate, then record source-to-image provenance.
- **Bridge handoff (contract decided):** Console and ACME supply RHBK `Token_A` through `X-Delegation-Subject-Token`, separately from the MAS caller's `Authorization`. MAS forwards it only to Praxis INITIATE. The external Console caller is not present in these checkouts and must implement this contract before live Console acceptance.
- **Idempotency identity (resolved):** SPIKE-01 and PRX-02 define and test same-execution retry equivalence, changed-binding rejection, and serialized creation without repeating the renewable grant.
- **Process-local state (accepted initial limitation):** The chart has one Praxis replica, but its stores are in memory. A restart loses active grants. Durable storage remains out of the initial scope under DEC-06; revisit if rollout requirements change.
- **Temporal cleanup and reconciliation (partially verified):** Temporary SPIKE-02 tests verified lookup by Workflow ID after an accepted start response was lost and cancellation-handler activity retries. Those tests were reverted with the MAS changes. They do not prove when a not-found response after a start timeout means the workflow can no longer run. MAS-02/MAS-04 must preserve the business outcome and must not compensate while start status remains unknown. DEC-12 recommends durable reconciliation until Temporal provides conclusive evidence.
- **INITIATE response persistence (implemented within Praxis process lifetime):** PRX-05 adds recovery by API principal, Workflow ID, and exact target/scope bindings. It returns only the existing reference and does not change the stored OAuth subject or call the authorization server. The current in-memory Praxis store still loses sessions on Praxis restart under DEC-06.
- **RHBK claims (blocked):** SPIKE-04 must prove that local target policy matches issued audience and scope claims, and that ACME can refresh its grant after Token_A expires. Current attempts to inspect the live cluster fail because client credentials are unavailable; retained ACME evidence does not show successful claims or refresh rotation.
- **A2A streaming behavior (not implemented in the current MAS checkout):** The temporary implementation tested `SubscribeToTask`, but was reverted under the user's no-MAS-changes instruction. The current Agent simulators advertise `streaming=false`; there is no retained MAS reconnect implementation or live streaming evidence.

## Recommended Next Task

No unblocked implementation task remains under the current scope. Praxis lifecycle authorization, retry handling, PPE configuration, reference recovery, chart rendering, and Rust Orchestrator removal are implemented and verified. SPIKE-04 is blocked on live cluster credentials and RHBK evidence; its Praxis prerequisite is complete. The user has explicitly prohibited MAS checkout changes, so MAS-01 through MAS-04 and composed acceptance remain blocked. ENAB-02 needs a build path for the corporate certificate host and a Konflux Git event; the user has not authorized a commit or push. After live access is restored, resume SPIKE-04; when MAS changes are allowed, implement MAS-01, then continue through MAS-02, MAS-03, MAS-04, and ACC-01. Do not claim the MAS integration or deployment is complete.
