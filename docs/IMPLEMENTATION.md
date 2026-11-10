# Workflow Delegation Implementation Plan

**Plan basis:** [MAS workflow delegation design review](researches/mas-workflow-delegation-session-design-review.md), the current Praxis checkout, and the deployed MAS behavior recorded in that review.

**Scope:** MAS is the only workflow orchestrator and its source code remains unchanged. Implementation belongs in Praxis, Praxis-owned integration adapters, chart configuration, and acceptance callers. The separate Rust Orchestrator and its direct ACME caller are removed; the Rust demo retains Agent A, Agent B, and the ACME-to-MAS acceptance caller. No task authorizes editing, rebuilding, or publishing MAS.

**Service boundary:** Praxis and its integration adapters must not connect to Temporal, query its workflows/history, intercept its protocol, or depend on its internal graph execution APIs. Temporal remains internal to MAS. Integration uses public MAS HTTP APIs and A2A traffic. The existing MAS API, Worker, and Temporal deployment resources remain infrastructure configuration, not Praxis runtime dependencies on Temporal APIs.

**Planning correction:** The review's proposed `RunContext`, submit-service, A2A factory, and Temporal activity changes conflict with the user's no-MAS-source-changes constraint. Those implementation proposals are superseded, not prerequisites awaiting permission. SPIKE-06 completed the public-interface investigation below. Existing session/workflow IDs are usable, but session polling alone does not satisfy execution-specific authorization and cleanup. The remaining architectural decision is DEC-14, not permission to modify MAS or access Temporal.

## Current Implementation Comparison

The following comparison separates code present in this checkout from behavior that the design review observed in the deployed MAS image.
It reflects the current checkout. Local component verification does not establish that the deployed MAS flow exercises those components.

| Area | Present in this checkout | Missing or limited |
| --- | --- | --- |
| Delegation reference and session | Praxis creates an opaque 256-bit reference and records the original OAuth subject, initiator, executor/revoker policy, Workflow ID, targets, scopes, and status. Refer to [session.rs](../extensions/workflow-delegation-filter/src/session.rs) and [manager.rs](../extensions/workflow-delegation-filter/src/manager.rs). | SPIKE-07 verifies an upfront URL label survives real MAS A2A calls through a local Praxis listener. Production alias-to-delegation lookup, lifecycle integration, and parent-ID semantics remain incomplete. |
| OAuth renewal and target exchange | The RHBK adapter introspects the initiating access token, establishes renewable authorization, refreshes it, persists refresh-token rotation before target exchange, and obtains target-specific tokens. Refer to [rhbk.rs](../extensions/workflow-delegation-filter/src/rhbk.rs). | This flow is not connected to MAS submission. Praxis scope checks are local admission checks; the request does not ask RHBK to issue a particular OAuth scope. The issued scope still needs evidence. |
| Praxis lifecycle endpoints | INITIATE, RECOVER, ACQUIRE through routed A2A requests, and REVOKE consume PPE identity with operation-specific permissions. The filter validates a Workflow ID and strips internal headers downstream. Refer to [filter.rs](../extensions/workflow-delegation-filter/src/filter.rs). | The unchanged MAS image does not invoke this lifecycle. The optional SVID proxy authenticates callers but grants no lifecycle authority. |
| Retry and cleanup behavior | An execution index serializes equivalent INITIATE retries. RECOVER returns an existing reference without OAuth calls. REVOKE retries credential deletion while retaining revoked state. Refer to [lifecycle.rs](../extensions/workflow-delegation-filter/tests/lifecycle.rs) and [http_lifecycle.rs](../extensions/workflow-delegation-filter/tests/http_lifecycle.rs). | Lifecycle invocation and terminal observation through an external integration remain unverified. |
| Storage and deployment | The workflow-delegation Helm chart deploys one Praxis replica and configures the Rust extension. Refer to [praxis.yaml](../charts/workflow-delegation/files/praxis.yaml) and [workloads.yaml](../charts/workflow-delegation/templates/workloads.yaml). | The extension accepts only explicitly test-only in-memory storage. A Praxis restart or filter reload loses all sessions and renewable credentials. This plan does not claim restart survival. |
| PPE identity | Praxis Core publishes AuthenticatedIdentity, and the chart configures identity/api-key resolution before the delegation filter. Refer to [policy.md](../praxis-src/docs/filters/http/security/policy.md) and [extensions.rs](../praxis-src/crates/filter/src/extensions.rs). | The chart's proposed MAS service-key environment variables have no consumer in the unchanged MAS image. Adapter ownership of these identities is unresolved; rendering Secrets does not prove integration. |
| MAS source and deployment | Read-only baseline: `/home/vbelouso/repo/projects/uei/mas`, revision `011ff75459fc8f29be086a3c0de6229957b41ad8`. The reviewed digest `sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b` matches its OCI revision labels and live API/Worker image IDs. The chart pins that digest. | The live release still declares a mutable tag. Applying the chart pin is a deployment step; no MAS rebuild is needed. |
| Existing MAS configuration | A2A nodes accept `base_url`, `agent_card`, and `bearer_token`; the independent A2A provider also accepts static `additional_headers`. Both factories can forward the existing caller bearer. Submit returns `sessionId` and `workflowId`, and persisted state includes that workflow ID as `turn_observability.turn_id`. | The outgoing node sends the reusable thread ID as `context_id`, without the MAS task ID or workflow ID. REST state does not continuously publish the live dispatch mapping. The public-interface probe verifies these limits. |
| MAS lifecycle integration | Praxis owns an ACME-to-MAS harness and optional SPIFFE proxy. | The proxy replaces Authorization with a SVID and strips workflow headers. Neither it nor the harness currently implements a complete external lifecycle. An unsupported submit header does not make unchanged MAS initiate delegation. |

## Public MAS Contract Investigation

The investigation completed on 10 November 2026 against clean MAS revision `011ff75459fc8f29be086a3c0de6229957b41ad8`. Session state and workflow execution already belong to each other. No replacement identifier model is needed. The following table distinguishes the available information from the remaining interface gaps.

| Public interface or behavior | Verified result | Integration implication |
| --- | --- | --- |
| `POST /user.session.submit` | Returns both `sessionId` and `workflowId`. The same workflow ID appears in `turn_observability.turn_id` in staged state. | Retain the original pair in Praxis-owned integration; do not infer a run from caller identity alone. |
| A later submit to the same session | Produces another workflow handle and replaces the current session snapshot. Earlier submitted context still contains its original handle. | Session ID alone does not select the earlier execution. Serializing submissions would not by itself distinguish delayed HTTP requests from a closed earlier run. |
| `GET /session.state.get` | Reads the stored graph snapshot. Live node dispatches are not continuously persisted; successful completion stores final graph state, while failure/cancellation need not store in-progress dispatches. | Polling cannot reliably discover the first outgoing A2A request's execution association while that request waits for authorization. |
| `GET /session.subscribe` | Ordinary node-completion events filter out `threads`, `workspaces`, `inter_packets`, and `turn_observability`. Workplan snapshots omit a complete parent-workflow/child-context association. | The existing stream is not a complete execution-binding feed. Do not derive authorization from UI event timing. |
| Outgoing A2A request | The node passes `task.thread_id` as context ID. Active threads can be reused; distinct internal task IDs do not reach this request. Independently generated A2A message IDs have no exposed parent-run mapping. | A delayed W1 request and a W2 request can have the same context and target. Selecting whichever workflow is currently active can select W2's grant for W1. |
| `GET /session.status.get` | Reports current session status, not execution history. | Useful for a controlled single-submission session. It does not establish an earlier execution's terminal state after another submission changes the snapshot. State and status are separate HTTP reads, not an atomic execution-status response. |
| `POST /session.cancel` | Can return `status=CANCELLED` while stored status remains RUNNING until the backend handles cancellation. | Treat the response as acknowledgement; do not revoke from that response alone. |
| Initialization ordering | The service stages the handle and calls its execution engine before returning the submit response. An engine response failure can produce HTTP 500 with a staged submission still present. | Public response interception cannot guarantee initialization after handle allocation but before execution submission, or conclude that a timed-out submission cannot run. |

Reproduce the bounded checks with a Python environment containing the reviewed MAS dependencies:

```sh
python -B scripts/verify-mas-session-contract.py --mas-root /path/to/reviewed/mas
```

**Verification:** All 11 checks passed using `/tmp/mas-workflow-spike/.venv/bin/python` with the original checkout as `--mas-root`. The [probe](../scripts/verify-mas-session-contract.py) imports the original MAS routes, service, projector, lifecycle, state, thread, and A2A code. It substitutes authentication, storage, graph construction, and the execution transport; it makes no network calls. It checks the reviewed revision, rejects imports from a different source checkout, and verifies repository cleanliness before and after. These checks establish local API behavior and counterexamples, not a live cluster or composed OAuth acceptance result.

**Conclusion:** Reuse MAS's existing `(sessionId, workflowId)` association. The current public session/state/status/stream interfaces and shared A2A configuration do not alone provide safe per-execution egress binding and terminal cleanup under every retained requirement. A public lifecycle/correlation contract must close those gaps. Direct Temporal access is excluded. Do not implement a session-only lookup that silently changes the delegation lifetime or associates a delayed request with a later grant.

## Upfront Run Routing Experiment

The user requested a test of registering the relationship before starting MAS and carrying its lookup key in each Agent address. This experiment verifies that transport mechanism; it does not implement the full delegation lifecycle.

The [routing probe](../scripts/verify-mas-run-routing.py) uses unchanged MAS blueprint save/update route handlers, inline configuration validation/resolution, node deployment serialization, node reconstruction, and the real A2A SDK. Requests pass through the existing local Praxis executable, configured with its standard router and load balancer, to a loopback receiver. Authentication validation, blueprint storage, and the receiving run-to-reference dictionary are fixtures. No MAS session workflow is started, no production delegation filter or OAuth server is involved, and no Temporal connection is made.

The experiment produced these results:

- Two separately saved inline configurations retain different `/runs/<reference>/agent-a` and `/agent-b` addresses. Eight concurrent calls across JSON-RPC-only and mixed-interface cards arrive with the correct reference, despite sharing the same synthetic bearer and A2A conversation ID.
- An already serialized first-run configuration keeps its original addresses when a later configuration is saved and even when the original draft is subsequently updated. A reconstructed delayed node still sends the first-run reference for both Agents.
- Changing only `base_url` fails the intended labeling: the real SDK sends to the supplied Agent Card interface address. Every advertised interface URL must carry the same run reference.
- The pinned MAS SDK defaults to JSON-RPC. A card advertising only HTTP+JSON is rejected before sending; a mixed card selects its compatible JSON-RPC interface. The experiment does not claim HTTP+JSON transport support in the unchanged default MAS client.
- A separate baseline limitation was reproduced: a completed wire response has metadata `state=TASK_STATE_COMPLETED` and `is_success=true`, but the MAS node reads `metadata.status` and records `AgentResult.success=false` with status `unknown`. This mismatch is in unchanged MAS code. It is documented, not fixed or hidden by the routing result; full workflow success cannot be inferred from successful HTTP transport.

A2A resources must use bare local RIDs with inline configuration in each isolated draft. An entry that retains `$ref:<inventory-id>` still loads shared inventory and ignores its supplied override configuration. Do not edit shared Agent inventory to install per-run addresses.

Reproduce the test with the reviewed MAS dependencies and a built standard Praxis binary:

```sh
python -B scripts/verify-mas-run-routing.py \
  --mas-root /path/to/reviewed/mas \
  --praxis-binary target/debug/praxis
```

**Verification:** All five checks passed on 10 November 2026 in 39.128 seconds against clean MAS revision `011ff75459fc8f29be086a3c0de6229957b41ad8` with A2A SDK `1.2.2`, which matches `uv.lock`. The probe validates each temporary Praxis configuration, starts its own loopback processes, and removes them on completion. The success-mapping check is a passing reproduction of an existing defect, not a passing business-result acceptance test. Ruff lint and formatting checks pass. The MAS checkout remains clean; no production deployment was changed.

**Remaining scope:** The local experiment proves upfront request labeling with isolated configurations. It does not establish real INITIATE/ACQUIRE/REVOKE, renewable-token behavior, streaming/polling, terminal cleanup, or live OpenShift acceptance. Each existing MAS session retains one blueprint ID, so separate drafts do not automatically provide per-submission overrides within one continuing session. Caller/configuration ownership, reuse of existing sessions, and the original parent-workflow-ID requirement remain explicit decisions in DEC-14.

## Accepted Design Decisions

The following requirements remain within the agreed scope. Source-changing mechanisms from the review are excluded as described above:

- Create one delegation session per submitted execution and retain parent Workflow ID consistency. Prove how external integration obtains and propagates that association before implementation.
- Treat identifiers as selectors and consistency checks, never as authorization. Authenticate each API or Worker call independently.
- Reuse the validated RH SSO ID Token to RHBK JWT Authorization Grant bridge and the existing RHBK refresh and Standard Token Exchange V2 sequence.
- Use PPE's identity/api-key resolver for separate initiation and execution authorities. The existing principal names are `mas-api` and `mas-worker`; which Praxis-owned adapters hold those keys requires SPIKE-06 evidence.
- Preserve MAS `RunContext`, caller credentials, MCP authentication, and tracing. Do not introduce new ID-token or renewable-credential fields in Temporal payloads.
- Keep the fixed Agent A and Agent B targets, the agent.invoke local scope ceiling, and the current Praxis ingress. Use pinned Agent Cards with Praxis endpoints for these resources.
- MAS is the only workflow orchestrator. Do not deploy or retain a separate Rust workflow Orchestrator or its direct ACME-to-Rust caller.
- Keep the MAS `OrchestratorNode` and Temporal session workflow as the orchestration implementation. “Remove the Rust Orchestrator” means removing the duplicate Praxis demo workflow only.
- Use PPE API-key identity resolution for MAS API and Worker delegation lifecycle requests. Preserve optional inbound JWT-SVID validation for the MAS Worker proxy compatibility profile, but do not grant lifecycle permissions to SVID identity. Keep this profile mutually exclusive with PPE lifecycle delegation. Praxis-to-Agent JWT-SVID issuance and the ACME-to-MAS RHBK client assertion remain separate uses of SPIFFE.
- Keep durable storage and cleanup after forced termination outside this initial integration unless the product owner confirms either requirement for the first rollout.

The Praxis chart contains a proposed contract for namespace `mas`, principals `mas-api` and `mas-worker`, and separate operator-provided service keys. The unchanged MAS image does not consume its proposed delegation environment variables or `X-Delegation-Subject-Token` header. These are integration scaffolding, not working MAS settings or an accepted handoff contract. DEC-14 must select a public integration contract before MAS-01 through MAS-04 proceed. Do not place key material in Helm values or introduce it into Temporal payloads.

## Architectural Decisions and Open Questions

Resolve the following items through the listed spikes or before the affected task starts. Resolved decisions are recorded with their scope; the plan does not assume an answer where the design review leaves one open.

| ID | Question or decision | Status and evidence |
| --- | --- | --- |
| DEC-01 | Which unchanged MAS baseline does the integration target? | Resolved: revision `011ff75459fc8f29be086a3c0de6229957b41ad8` and the digest recorded above. The source checkout is read-only evidence. No MAS source or image build work belongs in this plan. |
| DEC-02 | Where can the existing bridge hand RHBK `Token_A` to Praxis while preserving MAS caller authentication? | Open for SPIKE-03/SPIKE-06. The previous claim that MAS forwards `X-Delegation-Subject-Token` was an invalid planning assumption: the baseline ignores it. A Praxis-owned ingress adapter is a candidate, not a selected contract. Preserve the existing MAS bearer/issuer contract; do not infer that internal RHBK credentials pass the currently configured external issuer. The external Console caller is absent from these checkouts. |
| DEC-03 | Which fields define an identical INITIATE retry, including how Praxis confirms that the initiating subject has not changed without creating another renewable grant? | Resolved for PRX-02: require the same authenticated API principal, active introspected OAuth subject, target set, and scope set for the same Workflow ID. Introspection must not create a grant. An inactive or expired retry token is denied; raw token strings are never compared. |
| DEC-04 | What execution-index consistency boundary applies if Praxis has more than one process or pod? | Resolved for the first PoC: retain the chart's single Praxis replica and serialize within one manager/store. A multi-replica deployment needs a shared atomic execution index and is outside this milestone. |
| DEC-05 | Which principal names and key references does Praxis support, and which component uses each key? | Praxis-side contract verified: namespace `mas`, subjects `mas-api` and `mas-worker`, operator-provided API-key directory and service-key Secrets. The directory maps SHA-256 hashes to subjects. Adapter/key ownership is open for SPIKE-06; the baseline does not consume the proposed MAS environment variables. |
| DEC-06 | Does the first rollout require sessions to survive Praxis restart or filter reload? | Resolved per the accepted design scope: restart survival is out of scope for the initial PoC. Current in-memory storage loses session metadata and renewable credentials; a durability requirement expands the plan. |
| DEC-07 | Which existing public API exposes execution start and terminal state? | SPIKE-06/SPIKE-02 verify submit responses, staged turn IDs, current session status, and cancellation acknowledgement. These are usable session APIs, but they do not expose historical execution status or continuously publish dispatch-to-execution bindings. The local probe reproduces the limitations. Direct Temporal observation is excluded by DEC-15. |
| DEC-12 | How does public integration handle an unknown submit result? | The probe verifies HTTP 500 can coexist with staged state and an execution submission attempt. A lost response is not proof that no execution can run. Public session status does not provide complete historical reconciliation. This guarantee remains unresolved under DEC-14. The previous MAS-owned reconciler and direct Temporal lookup are excluded, not selected solutions. Preserve unknown state and do not revoke based on timeout alone. |
| DEC-13 | How can the initiating integration recover a committed INITIATE reference after losing its response? | Resolved by the user and implemented in Praxis: authenticate as the original API principal and provide Workflow ID plus exact target/scope bindings. Return only the existing active reference; do not create, refresh, acquire, rebind the OAuth subject, or require persisted Token_A. This does not require a MAS source change. |
| DEC-08 | Does the configured RHBK issuance policy put agent.invoke on both target tokens, and is the ACME service-account grant renewable? | Stage A evidence verifies successful Agent A and Agent B claims and a later acquisition after Token_A expiry. That run used the Stage A Rust Orchestrator and a user-session password grant, not the current ACME service-account path. The current ACME Helm job failed after two dispatches and two responses; it did not record successful Agent claims. No RHBK audit evidence confirms refresh-token rotation. |
| DEC-09 | Must a forced workflow termination, reset, or exhausted cleanup retries revoke automatically? | Resolved for the initial integration: the accepted design covers normal completion, failure, and cancellation only. Forced termination recovery remains out of scope unless separately required. |
| DEC-10 | Is a standalone Rust workflow Orchestrator retained as a fallback beside MAS? | Resolved by the user: no. MAS is the orchestrator. The Rust Orchestrator role, direct Rust caller path, route, config, and chart profile are removed. The Rust demo retains Agent A/B and the ACME-to-MAS acceptance caller. |
| DEC-11 | Can the optional MAS Worker SPIFFE proxy profile coexist with PPE lifecycle delegation, and does its SVID authorize operations? | Resolved from the checked-in MAS proxy contract: no. `mas.enableSpiffe` enables optional caller SVID validation for proxy compatibility; it authenticates the request but grants no INITIATE, ACQUIRE, or REVOKE permission. `mas.delegation.enabled` selects PPE lifecycle authentication. The chart rejects both profiles enabled together. |
| DEC-14 | Which public integration contract supplies per-execution context and lifecycle without MAS edits or Temporal access? | Partially established by SPIKE-07: an upfront run label in isolated inline Agent/Card URLs survives real MAS transport through local Praxis, including concurrency and delayed reconstruction. This is the tested correlation mechanism, not an implemented delegation lifecycle. Remaining decisions: who creates/cleans per-run configuration, how continuing sessions obtain per-submission isolation, and whether Praxis correlates by its own preallocated execution key while retaining the later MAS workflow ID separately. The latter changes the original parent-ID timing contract and is not silently accepted. Terminal reporting remains unresolved. |
| DEC-15 | Can Praxis or its integration adapters access Temporal directly? | Resolved by the user: no. Temporal is internal to MAS. Do not add clients, polling, history/state queries, protocol interception, or direct backend dependencies. Existing MAS-facing HTTP/A2A contracts are the integration boundary. |

## Ordered Milestones and Tasks

Task status describes the current implementation state. TODO tasks are planned and not started. BLOCKED tasks need the stated prerequisite before implementation can begin.

### Milestone 0: Remove Integration Blockers

#### ENAB-01: Identify the Read-Only MAS Baseline

- **Objective:** Identify the unchanged MAS source revision and supported integration surfaces for read-only inspection.
- **Design sections:** Evidence and its limits; Ordered implementation checklist.
- **Dependencies:** None.
- **Implementation scope:** Locate the read-only source repository and verify the review paths. Track provenance and pin the existing image separately in ENAB-02. Do not edit or rebuild MAS.
- **Acceptance criteria:** The local checkout contains the reviewed files and its revision and cleanliness are recorded.
- **Required tests and verification:** Inspect the Temporal, A2A, auth, and `RunContext` paths named in the review; record the source revision and repository cleanliness. No feature test is required for this source-discovery task.
- **Status:** DONE. The read-only checkout is `/home/vbelouso/repo/projects/uei/mas`, at `011ff75459fc8f29be086a3c0de6229957b41ad8`. Its working tree is clean, verified again on 10 November 2026. No MAS implementation changes are retained. ENAB-02 records image provenance.

#### ENAB-02: Pin the Reviewed MAS Baseline Image

- **Objective:** Pin the reviewed MAS baseline to its verified source revision and immutable image digest.
- **Design sections:** Evidence and its limits; Ordered implementation checklist; Final acceptance evidence.
- **Dependencies:** ENAB-01.
- **Implementation scope:** Use the existing MAS source revision and image provenance. Pin the chart to the verified baseline digest. Do not modify or rebuild MAS source as part of this task.
- **Acceptance criteria:** The reviewed baseline source revision and image digest are recorded together, both API and Worker chart resources use that immutable digest, and no MAS source change is represented as implemented.
- **Required tests and verification:** Verify the source revision and digest against the running pods, then render the chart and assert that both MAS workloads use the digest. Do not infer provenance from matching filenames alone.
- **Status:** DONE for the reviewed baseline. Source revision `011ff75459fc8f29be086a3c0de6229957b41ad8` and digest `sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b` match the recorded OCI provenance and the live MAS API and Worker image IDs. The chart now pins this digest, and a chart test verifies both workloads render it. A previous rebuild attempt was outside scope; no MAS image was rebuilt or pushed. Publishing a modified MAS image is not an integration prerequisite.

#### SPIKE-01: Define INITIATE Retry Equivalence

- **Objective:** Specify when an INITIATE retry returns an existing reference and when Praxis rejects the request.
- **Design sections:** Retries, concurrency, and revocation; Options A and B; Minimal implementation outline.
- **Dependencies:** None.
- **Implementation scope:** Resolve DEC-03 and DEC-04. Define the trusted execution key, immutable request fields, initiating-subject comparison, concurrent requests, and required process or storage boundary. Preserve the rule that a new public submission creates a new execution.
- **Acceptance criteria:** A short contract lists same-request retry, changed-subject, changed-scope, changed-target, revoked execution, concurrent retry, and multi-replica outcomes.
- **Required tests and verification:** PRX-02 adds manager tests proving duplicate active retries inspect the subject without creating another renewable grant; changed subject, scope, or target and revoked execution are denied; a different Workflow ID creates a new reference; and concurrent requests establish once. Include an inactive or expired Token_A case.
- **Status:** DONE. Contract: index by the configured trusted deployment scope and parent Workflow ID; equivalent retries require the same authenticated initiator, active introspected OAuth subject, canonical target set, and canonical scope set. Reuse the reference only while active. Reject an inactive/expired retry token, changed bindings, or a revoked execution. A new Workflow ID always establishes a new grant. Serialize lookup and creation within the manager. The first PoC remains a single Praxis replica because the chart uses one replica and the stores are process-local; multi-replica uniqueness needs a shared atomic index. Restart survival remains out of scope under DEC-06.

#### SPIKE-06: Prove Integration Without MAS Source Changes

- **Objective:** Determine whether existing public MAS APIs/configuration support the required per-execution lifecycle without MAS edits or direct Temporal access.
- **Design sections:** Evidence and its limits; A2A integration; Proposed execution sequence; Ordered implementation checklist, steps 4 through 6, subject to the user's service boundary.
- **Dependencies:** ENAB-01 and ENAB-02.
- **Implementation scope:** Trace public submit/status/state/stream APIs and outgoing A2A configuration. Use a bounded local probe against unchanged MAS code. Establish the existing session/workflow association and test whether it reaches egress before authorization is needed. Do not implement another orchestrator, edit MAS, or bypass its service boundary through Temporal.
- **Acceptance criteria:** Record a reproducible public-interface mechanism or precise counterexamples showing which retained requirements it cannot meet. Distinguish missing public information from missing identifiers. Preserve independent service authentication and original OAuth-subject binding. An unsupported mechanism must result in a specific architecture decision, not a request to reverse the no-MAS-changes constraint.
- **Required tests and verification:** For a positive result, demonstrate concurrent/later submissions, delayed execution, retries, and terminal outcomes. For a negative result, reproduce the limiting cases using actual MAS code with controlled external dependencies and document the untested live behavior. Verify the original checkout remains clean.
- **Timing requirement:** The original review initializes after parent handle allocation and before engine submission. The public response is returned after engine submission. Changing that ordering is an explicit DEC-14 decision; initialization before the first Agent call is not silently treated as equivalent.
- **Status:** DONE as a feasibility investigation with a negative result for session polling alone. All 11 checks in `scripts/verify-mas-session-contract.py` pass against the unchanged reviewed revision. The Public MAS Contract Investigation section records the usable APIs, pre-response engine submission, non-live REST state, filtered stream data, thread reuse, and cancellation/status limits. No complete lifecycle is claimed. DEC-14 blocks implementation of the unsupported guarantees; Temporal access is excluded by DEC-15.

#### SPIKE-07: Test Upfront Run Labels in Agent Addresses

- **Objective:** Test whether existing MAS configuration can carry a registered run reference on every Agent request without MAS edits or Temporal access.
- **Design sections:** A2A integration; Agent selection and discovery; Options A and B; Proposed execution sequence; user's upfront-association proposal.
- **Dependencies:** ENAB-01, ENAB-02, and SPIKE-06.
- **Implementation scope:** Add a bounded local probe using separately saved inline blueprints, rewritten Agent Card interfaces, actual MAS deployment serialization and node/client reconstruction, and the real Praxis router/listener. Use a fixture for receiving/mapping requests; do not implement the production lifecycle or alter shared inventory.
- **Acceptance criteria:** Two configurations keep distinct run labels under concurrent A/B requests with identical caller credentials and conversation IDs. A delayed first configuration retains its label after another save/update. A negative control demonstrates Agent Card URL precedence. Report any baseline result-handling or transport limitations without modifying MAS.
- **Required tests and verification:** Run `scripts/verify-mas-run-routing.py` with the unchanged reviewed MAS checkout and `--praxis-binary target/debug/praxis`. Verify on-wire paths and fixture reference selection, serialized configuration isolation, incompatible transport behavior, source cleanliness, lint, and formatting. Do not equate this probe with a running MAS workflow or OAuth acceptance.
- **Status:** DONE for the bounded request-labeling experiment. Five checks pass with the real local Praxis listener and pinned MAS SDK `1.2.2`. Concurrency and delayed-node reconstruction preserve the correct reference; changing only the base URL loses the label, and REST-only cards are incompatible with the baseline default client. The separate `AgentResult.success` mismatch is reproduced and remains unfixed in MAS. The experiment section records the exact scope and limitations.

#### SPIKE-02: Verify Public Start and Terminal Observation

- **Objective:** Establish the actual start, terminal-status, and cancellation guarantees of public MAS interfaces.
- **Design sections:** Proposed execution sequence; Ordered implementation checklist; Final acceptance evidence, adapted to the immutable-MAS and no-Temporal-access constraints.
- **Dependencies:** ENAB-01 and SPIKE-06.
- **Implementation scope:** Inspect and exercise submit/status/state/cancel behavior using the original MAS code with controlled external dependencies. Identify guarantees that cannot be inferred from the current session snapshot. Do not add activities, query Temporal, or modify MAS workflows.
- **Acceptance criteria:** Distinguish submission attempt, submission acknowledgement, cancellation request, and terminal session state. Demonstrate what happens to observation after another submit and identify the unresolved execution-history guarantee. Do not claim a safe cleanup trigger where the APIs do not supply one.
- **Required tests and verification:** Verify completion/failure/cancellation transitions, cancel acknowledgement before terminal status, a lost engine response, and a later submission replacing the visible state. Ensure the bounded probe does not contact a backend or resubmit work to recover an error.
- **Status:** DONE as a public-interface investigation. The 11-check probe covers these cases. It confirms current-session terminal status is available, while original-execution reconciliation across later submissions is not supplied by these endpoints. Cleanup implementation remains blocked on DEC-14. Earlier reverted MAS/Temporal tests are historical evidence only and do not establish current integration coverage.

#### SPIKE-03: Confirm the Existing Bridge Handoff

- **Objective:** Identify a supported handoff of bridge-issued RHBK authorization to Praxis while preserving unchanged MAS authentication.
- **Design sections:** Initiating OAuth credential contract; Connect the validated Console bridge to delegation establishment.
- **Dependencies:** ENAB-01 and SPIKE-06.
- **Implementation scope:** Resolve DEC-02 using the retained bridge evidence and an external integration surface demonstrated by SPIKE-06. Distinguish the Console bearer, RH SSO ID token, RHBK Token_A, and service authentication. Preserve MAS caller credentials for MCP and tracing. Do not add MAS issuer validation or header parsing.
- **Acceptance criteria:** Record which component receives each credential and its issuer, audience, subject mapping, and expiry without token values. Demonstrate that Praxis receives valid initiating authorization and MAS receives a bearer accepted by its existing validator. No unconsumed header is treated as a working handoff.
- **Required tests and verification:** Verify internal RHBK ACME provisioning independently of the Console issuer, then exercise the selected handoff with unchanged MAS. Record the external Console caller dependency without asserting it adopted a new contract.
- **Status:** IN_PROGRESS. Retained PoC evidence establishes the RH SSO ID-token grant to RHBK Token_A. The ACME caller and chart tests establish internal token acquisition independent of the Console issuer. They do not establish a composed handoff. The previous DONE status incorrectly assumed MAS consumed `X-Delegation-Subject-Token`; the baseline ignores it. DEC-02 remains open.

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
- **Status:** DONE. `cargo +1.95.0 test --locked --manifest-path demo/app/Cargo.toml` passed (6 tests), `cargo +1.95.0 clippy --locked --manifest-path demo/app/Cargo.toml --all-targets -- -D warnings` passed, and formatting checks passed. The ACME helper requires the configured Agent A and Agent B UIDs in successful results and dispatches, rejects repeated or unexpected UIDs, and records the verified UIDs in trace evidence. Offline Helm lint and default/MAS renders passed with an explicit apps domain. Seven tests in `tests/test_chart_acme_issuer.py` verify internal RHBK provisioning, token endpoint and assertion audience, independent/defaulted ACME access-token audience, preservation of the external MAS API issuer/audience, configurable expected Agent UIDs, rejection of duplicate UIDs, and immutable MAS baseline image references. The app has no Orchestrator role, workflow implementation, or direct ACME-to-Rust client. The chart has no Rust profile, route, ConfigMap, or Deployment. Rendered resources contain MAS API/Worker, Agent A/B, and the MAS ACME test, with no Rust Orchestrator resources.

#### SPIKE-04: Verify Target Token Claims and ACME Renewability

- **Objective:** Establish that RHBK policy produces the claims required by both target Agents and that ACME can establish renewable authorization.
- **Design sections:** Renewable authorization implementation; Initiating OAuth credential contract; Agent selection and discovery.
- **Dependencies:** PRX-03.
- **Implementation scope:** Resolve DEC-08 using a known supported RHBK initiating credential and the ACME service-account credential. Verify Agent A and Agent B target audiences, issuer, mapped subject, agent.invoke scope, expiry, and refresh-token rotation.
- **Acceptance criteria:** Evidence establishes both target token profiles and ACME renewable-grant behavior without logging raw tokens. If RHBK policy does not issue the expected scope, record the policy change required before MAS acceptance.
- **Required tests and verification:** Run a focused live acquisition for each target, then a second acquisition using the rotated renewable credential. Verify claims from Agent-side evidence and record token acquisition and expiry times.
- **Status:** TODO for the remaining live ACME service-account renewal and refresh-token rotation checks. This is an independent Praxis/RHBK test, not a MAS build dependency. Live cluster access is available; `oc whoami` succeeds. The Stage A evidence from 8 November verifies issuer, subject, target audience, `agent.invoke` scope, token lifetime, and Agent B acquisition two seconds after Token_A expiry. That run used the Stage A Rust Orchestrator and a user-session password grant, so it does not verify the current ACME service-account path or RHBK refresh-token rotation. The running Praxis pod uses the same image digest as that Stage A run. The evidence keeps raw-token capture disabled; Agents verified tokens at runtime, while the offline evidence checker skipped independent signature revalidation. The existing ACME Job pod from 9 November created a MAS session and recorded two dispatches and two responses, but `failure_recorded=true`; session cleanup returned 403. Its logs contain no successful Agent claims. Running `helm test` against release revision 27 returned `TEST SUITE: None`, so the release has no registered Helm test suite. Do not rebuild MAS to complete this Praxis-side spike.

#### SPIKE-05: Define Recovery for a Lost INITIATE Response

- **Objective:** Resolve the DEC-13 crash window without persisting `Token_A` or creating a second delegation grant.
- **Design sections:** Retries, concurrency, and revocation; Minimal implementation outline; DEC-13.
- **Dependencies:** PRX-02 and PRX-03.
- **Implementation scope:** Define an authenticated recovery operation for a grant that Praxis created before the initiating integration stored its reference. Scope lookup to the MAS API principal, parent Workflow ID, and immutable target/scope bindings. Return only the reference and preserve the subject stored by INITIATE. The recovery operation does not create, refresh, acquire, revoke, or rebind a grant.
- **Acceptance criteria:** The contract specifies authorization, idempotency, subject binding, mismatched-binding rejection, and response data. A repeated recovery returns only the same opaque reference. The API principal cannot use this operation to obtain target credentials or establish another grant.
- **Required tests and verification:** Review the configured principal policy and add manager and HTTP-filter tests under PRX-05 for repeated recovery, wrong principal, changed targets or scopes, absent or inactive grants, and no authorization-server create or refresh calls.
- **Status:** DONE. The user selected this contract. PRX-05 implements the recovery path and verifies its authorization and no-mutation behavior.

#### PRX-05: Recover an Existing INITIATE Reference

- **Objective:** Let the authenticated initiation adapter recover a reference when Praxis committed INITIATE but its response was lost.
- **Design sections:** Retries, concurrency, and revocation; Minimal implementation outline; DEC-13.
- **Dependencies:** PRX-02, PRX-03, and SPIKE-05.
- **Implementation scope:** Add a dedicated POST recovery path that reads the authenticated principal, Workflow ID, target list, and scopes. Return the existing session reference only when the active session matches the original API principal and immutable bindings. Do not require or store `Token_A`; do not inspect the OAuth server or alter the stored subject; do not create, refresh, acquire, or revoke a session.
- **Acceptance criteria:** Repeated recovery returns the same reference for the same active session and bindings. Wrong principals, changed targets or scopes, absent sessions, and revoked sessions are denied. The API principal remains unable to ACQUIRE. Recovery makes no OAuth authorization-server calls and changes no session or credential state.
- **Required tests and verification:** Add manager tests for matching and mismatched requests, no authorization-server calls, and unchanged session/credential state. Add HTTP-filter and PPE filter-chain tests for API authorization, Worker and outsider denial, response shape, cache control, and method/path validation. Run the focused Praxis test and Clippy suites.
- **Status:** DONE. The extension test suite passes 27 tests with one live Workload API test ignored. Clippy passes for all extension targets. Manager tests verify stable reference recovery, unchanged stored subject and session metadata, denial for wrong principals or bindings, denial after revocation, and no authorization-server create, inspect, or refresh calls. HTTP and PPE tests verify the no-store response, API-only access, Worker/outsider denial, and SVID-only denial.

### Milestone 2: Connect Submission Through Supported Integration

The MAS-prefixed task IDs identify integration with MAS, not ownership of MAS source changes. All implementation in these tasks belongs to Praxis-owned code and supported deployment configuration. Their adapter mechanisms remain conditional on SPIKE-06.

#### MAS-01: Integrate the Initiating Authorization Handoff

- **Objective:** Deliver the existing bridge's RHBK authorization to Praxis without changing MAS caller authentication.
- **Design sections:** Initiating OAuth credential contract; Connect the validated Console bridge to delegation establishment; Ordered implementation checklist.
- **Dependencies:** SPIKE-06, SPIKE-03, PRX-03, and SPIKE-04.
- **Implementation scope:** Implement only the Praxis-owned caller/ingress integration demonstrated by the spikes. Preserve the existing MAS Authorization contract. Supply the initiating credential transiently to Praxis INITIATE with the separate initiation-service identity. Correct or remove unused header/environment scaffolding once its replacement is proved; do not add a MAS consumer for it.
- **Acceptance criteria:** Praxis receives authenticated initiating authorization bound to the correct caller and execution; MAS accepts its existing caller bearer. Tokens are absent from new logs, persisted adapter state, and new Temporal fields. Service credentials resolve to distinct configured principals.
- **Required tests and verification:** Test the supported ingress/caller path, invalid or missing initiating credentials, subject/caller mismatch, redaction, and preservation of existing MAS/MCP authentication. Verify ACME issuer independence; record external Console caller adoption separately.
- **Status:** BLOCKED on DEC-14's public integration contract and SPIKE-03's remaining handoff evidence. SPIKE-06 is complete; it did not establish a working handoff. The current ACME caller's proposed header is ignored by MAS. Modifying MAS to read it is excluded, not an approval prerequisite.

#### MAS-02: Bind Delegation to the Submitted Execution

- **Objective:** Associate one Praxis reference with the authoritative MAS execution through external integration.
- **Design sections:** MAS application session and execution; MAS propagation; Proposed execution sequence. The proposed `RunContext` modification is superseded by the scope constraint.
- **Dependencies:** SPIKE-06, MAS-01, PRX-02, PRX-03, PRX-05, SPIKE-02, and SPIKE-05.
- **Implementation scope:** Implement the execution association proved by SPIKE-06 in Praxis-owned integration. Preserve existing MAS handle generation and `RunContext`. Use INITIATE/RECOVER with immutable targets/scopes. Handle definitive failure and unknown start according to the externally verified DEC-12 contract; do not silently add durable storage or resubmit graph work.
- **Acceptance criteria:** DEC-14 explicitly resolves the original parent-Workflow-ID and before-engine-submit requirements using the completed SPIKE-06 findings before this task starts. Do not silently weaken either requirement. Equivalent initialization/recovery reuses the reference without another grant. Later submissions receive different references. Unknown start never causes premature revocation. No additional credentials enter MAS context or Temporal payloads.
- **Required tests and verification:** Test lost INITIATE/submit responses, retries, delayed Worker start, definitive failure, and concurrent/later submissions. Verify recovery makes no additional grant and cannot rebind the stored subject. Prove the externally observed identity agrees with the original execution.
- **Status:** BLOCKED on DEC-14's initialization/correlation contract and the handoff in MAS-01. SPIKE-06/SPIKE-02 are completed investigations, not a working adapter. Praxis reference creation and recovery are implemented; the external execution association is not. No `RunContext` or MAS submit-service changes are planned.

### Milestone 3: Bind A2A Requests Through Praxis Integration

The following task depends on proving an execution selector supported by unchanged MAS.

#### MAS-03: Bind and Authenticate Delegated A2A Requests

- **Objective:** Authenticate each delegated A2A request independently and associate it with its original execution.
- **Design sections:** A2A integration; Agent selection and discovery; SPIFFE optionality. The proposed A2A factory changes are superseded by the scope constraint.
- **Dependencies:** SPIKE-06, MAS-02, and PRX-03.
- **Implementation scope:** Use existing MAS Agent resource configuration and the Praxis-owned egress integration selected by SPIKE-06. Configure pinned Agent A/B cards and base/advertised interface URLs. Add service authentication and execution context at the proven external boundary. Do not modify MAS node/provider factories, replace caller credentials with delegation references, or guess an execution from a shared caller token.
- **Acceptance criteria:** Praxis receives the authorized execution principal, reference, and original parent Workflow ID. Concurrent executions cannot select each other's grant. Missing or inconsistent association fails closed. Both targets receive their own tokens. Existing unrelated A2A, MCP, and tracing behavior remains compatible.
- **Required tests and verification:** Exercise send/poll and applicable discovery/reconnect paths through the selected external integration. Test missing/forged context, concurrency, retries, advertised endpoints, and delayed execution after Token_A expiry. Do not infer streaming support from non-streaming simulators.
- **Status:** BLOCKED on DEC-14's remaining lifecycle/configuration ownership decisions and MAS-02. SPIKE-07 verifies the URL-label transport and isolated node snapshots through local Praxis. The production alias lookup, independent service authorization, context extraction/stripping, and actual target-token acquisition are not implemented by that probe. No MAS source modification is a prerequisite.

### Milestone 4: Clean Up the Original Execution Externally

The following task uses authoritative terminal observation established by SPIKE-02.

#### MAS-04: Revoke Delegation From Verified Terminal State

- **Objective:** Revoke the original execution's delegation after completion, failure, or cancellation without adding MAS activities.
- **Design sections:** MAS terminal lifecycle hooks; Proposed execution sequence; Ordered implementation checklist. The proposed activity/workflow edits are superseded by the scope constraint.
- **Dependencies:** SPIKE-06, MAS-02, SPIKE-02, and PRX-02.
- **Implementation scope:** Implement cleanup in the Praxis-owned integration proved by the spikes. Observe the original execution; call idempotent REVOKE and retry transport failures independently of graph work. Do not derive the reference from mutable latest-session state or treat a cancel request as terminal completion. Do not add a second orchestrator.
- **Acceptance criteria:** Completion, failure, and confirmed cancellation revoke the correct reference. Repeated authorized cleanup succeeds; later ACQUIRE fails. Another submission in the same application session remains unaffected. Unknown execution state retains its explicit unresolved status and preserves the MAS outcome.
- **Required tests and verification:** Test all three terminal paths, status/cleanup transport failures, repeated cleanup, and a later submission in the same session. Verify that cleanup cannot rerun graph work or revoke another active execution.
- **Status:** BLOCKED on DEC-14 and MAS-02. The completed SPIKE-06/SPIKE-02 investigations document public-interface limits. Praxis REVOKE is verified; external terminal observation and invocation remain unimplemented. No MAS Temporal activity or workflow edits are planned.

### Milestone 5: Verify the Composed Lifecycle

Complete acceptance only after the supported integration and the independent credential checks pass.

#### ACC-01: Run Console and ACME Acceptance

- **Objective:** Prove the composed lifecycle across the existing ingress, unchanged MAS/Temporal, Praxis integration, and both Agents.
- **Design sections:** Final acceptance evidence; Ordered implementation checklist.
- **Dependencies:** MAS-01, MAS-02, MAS-03, MAS-04, PRX-03, PRX-04, PRX-05, SPIKE-02, SPIKE-04, and SPIKE-06.
- **Implementation scope:** Extend Praxis-owned acceptance callers to exercise the Agent A/B blueprint for both initiators. Reuse prior bridge/ingress evidence. Record the unchanged MAS image digest. Run component checks before live acceptance and verify that the Helm release has an enabled registered test.
- **Acceptance criteria:** One execution has one reference; an equivalent initialization retry reuses it; later submissions differ. Delayed Worker execution succeeds after Token_A expiry using stored renewable authorization. Both Agents verify issuer, subject, audience, scope, and expiry. Renewal and rotation do not repeat INITIATE or the RH SSO grant. Completion, failure, and cancellation revoke the original reference. Concurrent/later submissions, MCP, and tracing remain correct. MAS remains the sole orchestrator and its source remains unchanged.
- **Required tests and verification:** Run relevant Praxis lifecycle/PPE/proxy tests, adapter integration tests, Helm/schema checks, and live Console/ACME flows. Assert successful results from both configured Agent UIDs, downstream task completion, and claim evidence; MAS COMPLETED alone is insufficient. Record credential timings without raw tokens. Do not require new tests or source changes in the MAS checkout.
- **Status:** BLOCKED on DEC-14 and the unimplemented integration in MAS-01 through MAS-04, remaining SPIKE-04 evidence, and external Console caller access. Component verification passed: 27 extension tests (one live Workload API test ignored), 6 app tests, and 15 repository Python tests including 7 chart tests; Clippy, formatting, Helm lint, and diff checks passed. These checks do not prove composed acceptance. The historical live ACME Job failed; Helm release revision 27 has no registered test suite (`TEST SUITE: None`).

## Requirements-to-Tasks Traceability

Source-changing mechanisms from the review are retained below as explicit scope conflicts, rather than omitted requirements or approved MAS tasks.

| Design requirement | Tasks and disposition |
| --- | --- |
| Keep MAS source and image unchanged; MAS is the sole orchestrator | ENAB-01, ENAB-02, PRX-04, SPIKE-06, ACC-01. Hard implementation constraint. |
| Keep Praxis independent of Temporal; use public MAS HTTP and A2A interfaces | DEC-15, SPIKE-06, SPIKE-02, MAS-01 through MAS-04, ACC-01. Hard implementation constraint. |
| One opaque reference per execution; retain parent Workflow ID consistency | PRX-02, SPIKE-06, MAS-02, ACC-01 |
| INITIATE after parent Workflow ID allocation and before Temporal submission | SPIKE-06, MAS-02, DEC-14. Public response arrives after engine submission; do not silently relax it to before-first-Agent-call initialization. |
| Identifiers and a valid Worker token are insufficient authorization | PRX-01, PRX-03, MAS-03 |
| Separate OAuth subject, initiator, executor, and revocation authority | PRX-01, PRX-03, SPIKE-06, MAS-01, MAS-03 |
| Use distinct service identities through PPE API-key resolution | PRX-03, SPIKE-06, MAS-01. External adapter/key ownership remains open. |
| Optional SVID authentication grants no lifecycle authority and is exclusive from PPE mode | DEC-11, PRX-01, PRX-03 |
| Reuse the validated RH SSO ID-token bridge and supply RHBK Token_A to Praxis renewal | SPIKE-03, SPIKE-06, MAS-01, ACC-01 |
| Keep ACME internal RHBK provisioning independent of the Console issuer | PRX-04, SPIKE-03, SPIKE-04, ACC-01 |
| Separate initiating authorization from MAS caller authentication; avoid new secret persistence/logging | DEC-02, SPIKE-03, SPIKE-06, MAS-01. The proposed MAS submit-header consumer is excluded. |
| Preserve refresh, rotation ordering, target exchange, and lifetime checks | PRX-02, SPIKE-04, ACC-01 |
| Equivalent INITIATE retries reuse one grant; new submissions are distinct | SPIKE-01, PRX-02, MAS-02, ACC-01 |
| Retry REVOKE after deletion failure and deny later ACQUIRE | PRX-02, PRX-03, MAS-04, ACC-01 |
| Carry the reference in a new RunContext field | Excluded mechanism: conflicts with immutable MAS. SPIKE-06/MAS-02 must prove an external execution association; do not claim equivalent behavior without evidence. |
| Authenticate every delegated A2A request and bind discovery/send/poll/reconnect correctly | SPIKE-06, MAS-03. MAS factory modifications are excluded. |
| Fixed Agent A/B targets with pinned cards and routed interface URLs | SPIKE-07, MAS-03, ACC-01 |
| Build the relationship before execution and preserve a run label on concurrent/delayed Agent calls | SPIKE-07. Local transport verified; production reference lookup remains MAS-02/MAS-03 work. |
| Revoke the original execution on completion, failure, and cancellation | SPIKE-02, MAS-04, ACC-01. MAS lifecycle activity/workflow modifications are excluded. |
| Handle definitive/ambiguous start failure without revoking a running execution | SPIKE-06, SPIKE-02, MAS-02 |
| Recover a committed reference without storing Token_A or creating another grant | SPIKE-05, PRX-05, MAS-02 |
| Preserve caller credentials, MCP, tracing, unrelated A2A, and session/chat state | SPIKE-06, MAS-01, MAS-02, MAS-03, MAS-04, ACC-01 |
| Preserve Praxis-to-Agent SVID issuance and ACME workload assertion | PRX-04, MAS-03, ACC-01 |
| Verify target claims, delayed acquisition, and renewable authorization without raw-token logging | SPIKE-04, MAS-03, ACC-01 |
| Preserve existing ingress topology and MAS handle generation | SPIKE-06, MAS-01, MAS-02. Any incompatible adapter proposal requires an explicit architectural decision. |
| Keep restart durability and forced-termination cleanup explicit | DEC-06, DEC-09, DEC-12, SPIKE-02. No new durability guarantee is assumed. |
| Pin the reviewed baseline source revision and immutable image digest | ENAB-02, ACC-01. No MAS image rebuild is required. |

## Risky Assumptions Requiring a Spike

Complete these checks before relying on the corresponding behavior:

- **Public execution association (transport verified):** SPIKE-06 establishes the limits of session polling. SPIKE-07 positively verifies isolated per-run Agent URLs and pinned-card URLs through real MAS transport and local Praxis. DEC-14 still governs configuration ownership, ongoing-session semantics, and initialization/cleanup. Do not bypass these decisions through Temporal.
- **Bridge handoff (open):** MAS does not consume the proposed subject-token header. SPIKE-03/SPIKE-06 must demonstrate a handoff at a supported external boundary while preserving the existing MAS caller bearer. The Console source is absent from these checkouts.
- **Public start/terminal observation (limits verified):** SPIKE-02 reproduces the difference between a cancel acknowledgement and terminal state, lost submit response, and replacement of the latest session snapshot. No general original-execution cleanup guarantee is claimed. Both the former MAS-owned reconciler and direct Temporal access are excluded.
- **RHBK claims (partially verified):** Stage A confirms both target claim profiles and acquisition after Token_A expiry using a historical user grant and Rust Orchestrator. It does not prove the current ACME service-account grant or refresh-token rotation. SPIKE-04 can proceed independently through Praxis/RHBK; it needs no MAS rebuild.
- **Process-local state (accepted initial limitation):** Praxis has one replica and in-memory stores. Restart loses active sessions and grants. Do not claim recovery after a Praxis restart or introduce new durability requirements silently.
- **INITIATE recovery (verified within Praxis process lifetime):** PRX-05 returns the existing reference using the original API principal, Workflow ID, and immutable bindings. It neither changes the subject nor calls the OAuth server. External use remains part of MAS-02.
- **A2A transport coverage (partially verified):** SPIKE-07 proves non-streaming JSON-RPC request labeling with the baseline client. REST-only cards are incompatible with its default transport selection. Polling/streaming/reconnect remain unverified. The reproduced MAS result-metadata mismatch also prevents claiming full successful-Agent acceptance from this probe.
- **Image provenance (verified for the baseline):** The chart pins the reviewed MAS digest. Live image IDs agree, but the installed release still declares a mutable tag. A source-free integration must retain the baseline image and cannot depend on a rebuilt MAS.

## Recommended Next Task

Use the positive **SPIKE-07** result to complete **DEC-14** and implement the Praxis side of **MAS-02/MAS-03**: register the correlation before submission, install isolated Agent/Card addresses, resolve their run label to the correct delegation, and preserve independent Worker authentication. The local experiment does not justify changing the original parent-ID contract or continuing-session behavior implicitly. Define configuration ownership and terminal reporting explicitly, and retain the existing MAS result-handling mismatch as a separate acceptance limitation. No MAS edit or Temporal connection is required for the tested transport. **SPIKE-04** remains an independent Praxis/RHBK credential verification task; composed lifecycle acceptance remains incomplete.
