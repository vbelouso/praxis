# Workflow Delegation Implementation Plan

**Plan basis:** [MAS workflow delegation design review](researches/mas-workflow-delegation-session-design-review.md), the current Praxis checkout, and the deployed MAS behavior recorded in that review.

**Scope:** MAS is the only workflow orchestrator and its source code remains unchanged. Implementation belongs in Praxis, Praxis-owned integration adapters, chart configuration, and acceptance callers. The separate Rust Orchestrator and its direct ACME caller are removed; the Rust demo retains Agent A, Agent B, and the ACME-to-MAS acceptance caller. No task authorizes editing, rebuilding, or publishing MAS.

**Service boundary:** Praxis and its integration adapters must not connect to Temporal, query its workflows/history, intercept its protocol, or depend on its internal graph execution APIs. Temporal remains internal to MAS. Integration uses public MAS HTTP APIs and A2A traffic. The existing MAS API, Worker, and Temporal deployment resources remain infrastructure configuration, not Praxis runtime dependencies on Temporal APIs.

**Planning correction:** The review's proposed `RunContext`, submit-service, A2A factory, and Temporal activity changes conflict with the user's no-MAS-source-changes constraint. Those implementation proposals are superseded, not prerequisites awaiting permission. SPIKE-06 completed the public-interface investigation below. Existing session/workflow IDs are usable, but session polling alone does not satisfy execution-specific authorization and cleanup. The user resolved DEC-14 on 10 November 2026: a separate MAS session per run and a Praxis reference allocated before submission, linked to the MAS Workflow ID afterward. Implementation follows that selected contract; MAS edits and Temporal access remain excluded.

## Current Implementation Comparison

The following comparison separates code present in this checkout from behavior that the design review observed in the deployed MAS image.
It reflects the current checkout. Local component verification does not establish that the deployed MAS flow exercises those components.

| Area | Present in this checkout | Missing or limited |
| --- | --- | --- |
| Delegation reference and session | Praxis creates an opaque 256-bit reference and records the original OAuth subject, initiator, executor/revoker policy, Workflow ID, targets, scopes, and status. Refer to [session.rs](../extensions/workflow-delegation-filter/src/session.rs) and [manager.rs](../extensions/workflow-delegation-filter/src/manager.rs). | SPIKE-07 verifies an upfront URL label survives real MAS A2A calls through a local Praxis listener. The adapter now implements alias lookup and lifecycle coordination under the selected DEC-14 identifier contract. Composed deployment remains unverified. |
| OAuth renewal and target exchange | The RHBK adapter introspects the initiating access token, establishes renewable authorization, refreshes it, persists refresh-token rotation before target exchange, and obtains target-specific tokens. Refer to [rhbk.rs](../extensions/workflow-delegation-filter/src/rhbk.rs). | The adapter calls this lifecycle before MAS submission, but composed deployment is unverified. SPIKE-04 verifies target claims, including agent.invoke, in isolated realms on the deployed RHBK build. Praxis scope checks remain local admission checks; they do not request a particular issued OAuth scope. |
| Praxis lifecycle endpoints | INITIATE, RECOVER, ACQUIRE through routed A2A requests, and REVOKE consume PPE identity with operation-specific permissions. The filter validates a Workflow ID and strips internal headers downstream. Refer to [filter.rs](../extensions/workflow-delegation-filter/src/filter.rs). | The unchanged MAS image does not invoke this lifecycle. The optional SVID proxy authenticates callers but grants no lifecycle authority. |
| Retry and cleanup behavior | An execution index serializes equivalent INITIATE retries. RECOVER returns an existing reference without OAuth calls. REVOKE retries credential deletion while retaining revoked state. Refer to [lifecycle.rs](../extensions/workflow-delegation-filter/tests/lifecycle.rs) and [http_lifecycle.rs](../extensions/workflow-delegation-filter/tests/http_lifecycle.rs). | Lifecycle invocation and terminal observation through an external integration remain unverified. |
| Storage and deployment | The workflow-delegation Helm chart deploys one Praxis replica and configures the Rust extension. Refer to [praxis.yaml](../charts/workflow-delegation/files/praxis.yaml) and [workloads.yaml](../charts/workflow-delegation/templates/workloads.yaml). | The extension accepts only explicitly test-only in-memory storage. A Praxis restart or filter reload loses all sessions and renewable credentials. This plan does not claim restart survival. |
| PPE identity | Praxis Core publishes AuthenticatedIdentity, and the chart configures identity/api-key resolution before the delegation filter. Refer to [policy.md](../praxis-src/docs/filters/http/security/policy.md) and [extensions.rs](../praxis-src/crates/filter/src/extensions.rs). | The new profile mounts credentials in the Praxis adapter and loopback relay, not MAS containers. Tests verify isolation; live operator credentials and deployment remain required. |
| MAS source and deployment | Read-only baseline: `/home/vbelouso/repo/projects/uei/mas`, revision `011ff75459fc8f29be086a3c0de6229957b41ad8`. The reviewed digest `sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b` matches its OCI revision labels and live API/Worker image IDs. The chart pins that digest. | The live release still declares a mutable tag. Applying the chart pin is a deployment step; no MAS rebuild is needed. |
| Existing MAS configuration | A2A nodes accept `base_url`, `agent_card`, and `bearer_token`; the independent A2A provider also accepts static `additional_headers`. Both factories can forward the existing caller bearer. Submit returns `sessionId` and `workflowId`, and persisted state includes that workflow ID as `turn_observability.turn_id`. | The outgoing node sends the reusable thread ID as `context_id`, without the MAS task ID or workflow ID. REST state does not continuously publish the live dispatch mapping. The public-interface probe verifies these limits. |
| MAS lifecycle integration | Praxis owns the lifecycle adapter, loopback PPE relay, managed ACME caller, and optional legacy SPIFFE proxy. | The delegated profile implements one-session-per-run coordination. The unchanged default compatibility profile supplies no delegation lifecycle. Baseline Agent-result behavior and external Console adoption still prevent full acceptance. |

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

**Verification:** All 14 checks passed using `/tmp/mas-workflow-spike/.venv/bin/python` with the original checkout as `--mas-root`. The [probe](../scripts/verify-mas-session-contract.py) imports the original MAS routes, service, projector, lifecycle, state, thread, A2A, MCP header factory, and tracing attribution code. It substitutes authentication, storage, graph construction, and the execution transport; it makes no network calls. It checks the reviewed revision, rejects imports from a different source checkout, and verifies repository cleanliness before and after. Eleven checks establish API behavior and counterexamples. Three additional checks verify caller credentials, MCP header fallback and static-token precedence, trace context, and submitter attribution. These checks do not establish a live cluster or composed OAuth acceptance result.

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

**Remaining scope:** The local experiment proves upfront request labeling with isolated configurations. It does not establish real INITIATE/ACQUIRE/REVOKE, renewable-token behavior, streaming/polling, terminal cleanup, or live OpenShift acceptance. Each existing MAS session retains one blueprint ID. DEC-14 now resolves this constraint through separate sessions, private drafts, and a Praxis execution key linked to the later MAS Workflow ID.

## Dedicated-Session Integration Contract

On 10 November 2026, the user selected **a separate MAS session for each run**. Praxis allocates its execution key and delegation before submission, then links the returned MAS session and Workflow ID. This selection supersedes same-session continuation and knowing the MAS-generated parent ID before submission.

The implementation has these boundaries:

- The Praxis adapter reserves a run, initializes or recovers its grant, saves an isolated inline blueprint, creates one MAS session, and attempts submission once. MAS retains graph planning, traversal, and execution.
- The existing `x-workflow-id` lifecycle field carries the stable Praxis execution key. The adapter separately records the authoritative MAS Workflow ID; these identifiers are linked, not equal.
- `POST /_praxis/mas/runs` with `{}` reserves a known key. `POST /_praxis/mas/runs/<key>/submit` supplies `{"inputs": {...}}`. A lost response never authorizes another graph submission.
- Fixed Agent A/B cards advertise run-specific loopback addresses. A relay bound only to the MAS Worker pod's loopback interface injects its mounted Worker service key. Neither service key enters MAS configuration, credentials, or Temporal payloads.
- The API adapter authenticates the Worker before alias lookup, discards supplied context headers, and injects the immutable execution key and grant reference for the existing Praxis filter.
- The opted-in chart exposes the owner-checked wrapper and exact health endpoints. Raw public MAS APIs are denied. NetworkPolicies prevent direct access bypass. This enforces one submit per managed session and protects state that unchanged MAS does not restrict by owner.
- ACME uses its MAS-accepted RHBK bearer as Token_A. A different Console bridge credential requires an authenticated identity-mapping handoff; arbitrary credential substitution is denied. External Console adoption remains outstanding.
- Background observation rereads a separately supplied MAS administrator bearer on every request. Its supply and renewal remain operator/integration requirements. The adapter never retains the initial caller token for polling.
- Observation checks the dedicated session's original turn ID around its status read. Confirmed completion, failure, or cancellation triggers retryable revocation. A cancel acknowledgement, timeout, missing observation, or changed handle never proves termination.
- MAS session state and private blueprints remain available for history. Revoked records remain as tombstones, with a bounded process-local registry. Automatic artifact retention policies and restart durability remain outside this initial integration.

The core, HTTP boundary, chart, and acceptance caller pass component verification. Component tests do not establish deployed lifecycle acceptance. The reviewed MAS image's Agent-result success defect remains a separate acceptance blocker.

## Integration Verification and Remaining Gates

The implementation is in the [adapter core](../charts/workflow-delegation/files/mas_delegation/core.py), [HTTP adapter and Worker relay](../charts/workflow-delegation/files/mas_delegation/server.py), [chart resources](../charts/workflow-delegation/templates/mas-delegation.yaml), and [ACME acceptance caller](../demo/app/src/main.rs). MAS source remains unchanged.

Verification on 10 November 2026:

- The repository Python suite ran 107 tests: 105 passed and two opt-in SDK tests skipped. The active tests include 27 lifecycle tests, 31 real HTTP boundary tests, 20 credential-probe safety tests, and 12 delegated-chart checks. Both SDK tests passed separately with the reviewed MAS dependency environment. The HTTP tests use controlled MAS and Praxis peers; they do not exercise the production OAuth filter or a live workflow.
- Lifecycle verification covers separate concurrent runs, lost INITIATE and submit responses, credential-provider failures, definitive rejection, cancellation acknowledgement, matching terminal observations, revocation retries, and retained results. HTTP regression tests reproduce truncated chunked submission responses and non-JSON schema errors. MAS 401/403/422 rejects before execution and triggers cleanup; 409/500 or transport uncertainty preserves the grant until matching terminal observation.
- The unchanged MAS draft/config validators and real A2A node factory accepted both generated Agent configurations with network and DNS disabled. The separate five-test routing probe verifies actual SDK request labeling through a real local Praxis router. Both [SDK composition tests](../tests/test_mas_delegation_sdk.py) passed with SDK 1.2.2: actual MAS nodes used adapter-generated drafts, the production HTTP adapter, and the loopback relay for concurrent A/B calls, delayed reconstruction, working-task polling, and saved-task reconnects. Send and GetTask polling carried the same immutable run context while preserving the original caller credential in MAS. Revoking the original run denied a later SDK call with HTTP 409 without reaching the Agent peer; the other run remained active. MAS lifecycle, Praxis/OAuth, and Agent responses were controlled peers in this test. Loopback-only networking, forbidden Temporal imports, reviewed source revision, import origin, and checkout cleanliness were enforced.
- Bounded SSE forwarding passes two-hop tests for delivery before upstream completion, Last-Event-ID reconnects, fresh Worker authentication and run lookup, revoked-run denial, downstream disconnect cleanup, response redaction, truncated streams, and capacity/byte/deadline limits. Fixed cards still advertise streaming=false. These are transport checks with controlled peers, not live MAS streaming or Agent-success acceptance.
- The Rust acceptance application passed all 13 tests, Clippy with warnings denied, and formatting checks. Strict Helm lint passed for default and delegated profiles; rendered-profile tests verify ingress restrictions, credential isolation, network policies, and ACME configuration. The chart can pause or resume the Worker through mas.worker.replicas. Tests verify scaling leaves Praxis, adapter, and API deployment/configuration unchanged. The caller records selected initiating-token claims without its raw value and reports lifecycle phase changes for the delayed-start test. The chart README documents the isolated expiry procedure; that live procedure remains unexecuted.
- SPIKE-04's isolated live tests verified renewal and both Agents' claims; Agent B acquired its token after Token_A expiry. Agent A was called before that expiry. Twenty safety tests additionally cover lost resource-creation responses, ownership-checked cleanup, and same-origin and cross-origin redirect denial on every credential-bearing probe path. These fault tests were local; the successful live probe removed every temporary realm and Pod.
- Incoming servers admit eight handlers before creating threads. Absolute socket deadlines interrupt continuously dripping request lines, headers, bodies, and upstream chunk framing; regressions verify watchdog termination and capacity recovery. The incoming read deadline ends before application work or SSE delivery. HTTP readiness and TCP liveness preserve the registry under saturation.
- Managed acceptance retains the existing successful-dispatch/result gate and additionally verifies the actual JSON responses from both Agents: identity, original issuer/subject, target audience, scope, validity at validation time, task completion, Praxis workload identity, and stripped internal headers. The expiry-test flag requires both target token issue times to follow the original Token_A expiry. A production-response/trace regression proves managed Agents omit unrelated claims and raw tokens even with capture enabled; compatibility capture remains intact. Chart tests bind these checks to the actual Agent settings and reject raw capture in the delegated profile. Strict lint also passes with the Worker paused and expiry mode enabled.
- Three independent reviews covered reuse, correctness/security, and resource handling. Their findings were fixed and verified. Ruff and whitespace checks passed. The MAS checkout remains clean. No current realm or application deployment was changed.

Reproduce the repository checks with the built standard Praxis executable:

```sh
PRAXIS_TEST_BINARY=target/debug/praxis python3 -B -m unittest discover -s tests -p 'test_*.py'
cargo +1.95.0 test --locked --manifest-path demo/app/Cargo.toml
cargo +1.95.0 clippy --locked --manifest-path demo/app/Cargo.toml --all-targets -- -D warnings
```

Run the SDK composition test with the reviewed MAS dependencies installed in the selected interpreter:

```sh
MAS_ROOT=/path/to/reviewed/mas /path/to/mas-venv/bin/python -B -m unittest discover -s tests -p test_mas_delegation_sdk.py -v
```

| Remaining gate | Why it remains open | Required evidence |
| --- | --- | --- |
| Composed delegated-profile deployment | Local HTTP peers and isolated OAuth tests verify different parts of the flow. The live release still uses its prior profile. | Run the new adapter/relay and acceptance caller with the reviewed MAS image, PPE keys, source blueprint, and a current independently renewed MAS administrator credential. Verify acquisition and original-execution cleanup across the real services. |
| Existing ACME client migration and caller issuer | The current client lacks the tested persistent-session setting. Existing bootstrap refuses to overwrite it. MAS accepts one configured issuer; the existing external Console issuer must not be silently replaced. | Use a separately configured ACME test profile or an explicitly reviewed migration. Record the profile and preserve the Console issuer contract. |
| Console bridge handoff | The external connector/caller is absent. A different RHBK token cannot be trusted merely because it arrives beside a valid MAS bearer. | Identify the existing bridge's authenticated caller-to-subject mapping and connect it to the wrapper. Keep credential-substitution requests denied until that contract is verified. |
| Reviewed MAS Agent-result behavior | The baseline converter emits `state`/`is_success`, while its node reads `status`. A completed non-streaming response therefore becomes an unsuccessful Agent result. | A compatible unchanged upstream image or supported configuration must pass the existing strong Agent-result checks. No MAS source edit, fabricated success, streaming substitution, or weakened acceptance is authorized. |

Thirteen tasks are DONE. SPIKE-03, MAS-01 through MAS-04, and ACC-01 are BLOCKED on the remaining gates above; each task records completed component work and outstanding verification. Neither successful transport nor MAS `COMPLETED` alone satisfies final acceptance.

Read-only cluster revalidation on 10 November 2026 confirmed that both named MAS API and Worker containers still use digest `sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b`. The existing release has no delegation-adapter Deployment or dedicated PPE service-key/observer Secrets. The MAS checkout remains clean, and its converter/node metadata mismatch remains present. No live release, realm, credential, or MAS source was changed during this revalidation. This confirms outstanding deployment prerequisites, not a passing or newly attempted live acceptance test.

## Accepted Design Decisions

The following requirements remain within the agreed scope. Source-changing mechanisms from the review are excluded as described above:

- Create one delegation per submitted execution. Under DEC-14, initialize using the Praxis key and retain the later MAS Workflow ID separately. Enforce one submit per dedicated MAS session.
- Treat identifiers as selectors and consistency checks, never as authorization. Authenticate each API or Worker call independently.
- Reuse the validated RH SSO ID Token to RHBK JWT Authorization Grant bridge and the existing RHBK refresh and Standard Token Exchange V2 sequence.
- Use PPE's identity/api-key resolver for separate initiation and execution authorities. The API adapter uses `mas-api`; the loopback relay uses `mas-worker`. DEC-05 records the credential ownership and chart isolation.
- Preserve MAS `RunContext`, caller credentials, MCP authentication, and tracing. Do not introduce new ID-token or renewable-credential fields in Temporal payloads.
- Keep the fixed Agent A and Agent B targets, the agent.invoke local scope ceiling, and the current Praxis ingress. Use pinned Agent Cards with Praxis endpoints for these resources.
- MAS is the only workflow orchestrator. Do not deploy or retain a separate Rust workflow Orchestrator or its direct ACME-to-Rust caller.
- Keep the MAS `OrchestratorNode` and Temporal session workflow as the orchestration implementation. “Remove the Rust Orchestrator” means removing the duplicate Praxis demo workflow only.
- Use PPE API-key identity resolution for MAS API and Worker delegation lifecycle requests. Preserve optional inbound JWT-SVID validation for the MAS Worker proxy compatibility profile, but do not grant lifecycle permissions to SVID identity. Keep this profile mutually exclusive with PPE lifecycle delegation. Praxis-to-Agent JWT-SVID issuance and the ACME-to-MAS RHBK client assertion remain separate uses of SPIFFE.
- Keep durable storage and cleanup after forced termination outside this initial integration unless the product owner confirms either requirement for the first rollout.

The Praxis chart contains a proposed contract for namespace `mas`, principals `mas-api` and `mas-worker`, and separate operator-provided service keys. The unchanged MAS image consumes neither the former delegation environment variables nor a subject-token submit header. The adapter profile removes those MAS environment variables and places credential handling in Praxis-owned code under DEC-14. Do not place key material in Helm values or introduce it into Temporal payloads.

## Architectural Decisions and Open Questions

Resolve the following items through the listed spikes or before the affected task starts. Resolved decisions are recorded with their scope; the plan does not assume an answer where the design review leaves one open.

| ID | Question or decision | Status and evidence |
| --- | --- | --- |
| DEC-01 | Which unchanged MAS baseline does the integration target? | Resolved: revision `011ff75459fc8f29be086a3c0de6229957b41ad8` and the digest recorded above. The source checkout is read-only evidence. No MAS source or image build work belongs in this plan. |
| DEC-02 | Where can the existing bridge hand RHBK `Token_A` to Praxis while preserving MAS caller authentication? | Selected ACME path: the Praxis ingress adapter validates the caller through MAS and passes that same RHBK bearer transiently to INITIATE under independent mas-api authority. A different Console bridge token needs its authenticated subject-mapping handoff; the external Console caller/bridge connector is absent. Do not change the existing external-issuer profile or claim adoption. |
| DEC-03 | Which fields define an identical INITIATE retry, including how Praxis confirms that the initiating subject has not changed without creating another renewable grant? | Resolved for PRX-02: require the same authenticated API principal, active introspected OAuth subject, target set, and scope set for the same Workflow ID. Introspection must not create a grant. An inactive or expired retry token is denied; raw token strings are never compared. |
| DEC-04 | What execution-index consistency boundary applies if Praxis has more than one process or pod? | Resolved for the first PoC: retain the chart's single Praxis replica and serialize within one manager/store. A multi-replica deployment needs a shared atomic execution index and is outside this milestone. |
| DEC-05 | Which principal names and key references does Praxis support, and which component uses each key? | The API adapter owns mas-api initiation/recovery/revocation credentials. The loopback Worker relay owns only the mas-worker key. MAS containers receive neither. Operator-provided hash-indexed key Secrets retain the existing PPE contract. A separate current MAS administrator bearer supports blueprint management and observation. |
| DEC-06 | Does the first rollout require sessions to survive Praxis restart or filter reload? | Resolved per the accepted design scope: restart survival is out of scope for the initial PoC. Current in-memory storage loses session metadata and renewable credentials; a durability requirement expands the plan. |
| DEC-07 | Which existing public API exposes execution start and terminal state? | SPIKE-06/SPIKE-02 verify submit responses, staged turn IDs, current session status, and cancellation acknowledgement. These are usable session APIs, but they do not expose historical execution status or continuously publish dispatch-to-execution bindings. The local probe reproduces the limitations. Direct Temporal observation is excluded by DEC-15. |
| DEC-12 | How does public integration handle an unknown submit result? | Resolved for the dedicated-session contract: retain UNKNOWN, recover only that session's staged handle, and never resubmit graph work. Require matching turn IDs around terminal status before revocation. Missing/nonterminal observations retain the grant; timeout alone never compensates. Adapter tests cover this without Temporal access. |
| DEC-13 | How can the initiating integration recover a committed INITIATE reference after losing its response? | Resolved by the user and implemented in Praxis: authenticate as the original API principal and provide Workflow ID plus exact target/scope bindings. Return only the existing active reference; do not create, refresh, acquire, rebind the OAuth subject, or require persisted Token_A. This does not require a MAS source change. |
| DEC-08 | Does the configured RHBK issuance policy put agent.invoke on both target tokens, and is the ACME service-account grant renewable? | Verified in isolated realms on deployed RHBK 26.6.9: ACME client_credentials.use_refresh_token=true enables the retained SAME_SESSION renewable exchange. Both Agents verified claims; Agent B acquired after Token_A expiry; replacement credentials were used. A separate enforced-rotation profile rejected consumed-token replay. Source realm remains unchanged and requires explicit client migration. Refer to the redacted verification artifact. |
| DEC-09 | Must a forced workflow termination, reset, or exhausted cleanup retries revoke automatically? | Resolved for the initial integration: the accepted design covers normal completion, failure, and cancellation only. Forced termination recovery remains out of scope unless separately required. |
| DEC-10 | Is a standalone Rust workflow Orchestrator retained as a fallback beside MAS? | Resolved by the user: no. MAS is the orchestrator. The Rust Orchestrator role, direct Rust caller path, route, config, and chart profile are removed. The Rust demo retains Agent A/B and the ACME-to-MAS acceptance caller. |
| DEC-11 | Can the optional MAS Worker SPIFFE proxy profile coexist with PPE lifecycle delegation, and does its SVID authorize operations? | Resolved from the checked-in MAS proxy contract: no. `mas.enableSpiffe` enables optional caller SVID validation for proxy compatibility; it authenticates the request but grants no INITIATE, ACQUIRE, or REVOKE permission. `mas.delegation.enabled` selects PPE lifecycle authentication. The chart rejects both profiles enabled together. |
| DEC-14 | Which public integration contract supplies per-execution context and lifecycle without MAS edits or Temporal access? | Resolved by the user on 10 November 2026: separate MAS session per run, Praxis reference before submission, and MAS Workflow ID linked afterward. The Dedicated-Session Integration Contract records ownership, one-submit enforcement, Worker authentication, observation, history retention, and changed identifier semantics. Implementation passes component verification; deployed acceptance remains open. |
| DEC-15 | Can Praxis or its integration adapters access Temporal directly? | Resolved by the user: no. Temporal is internal to MAS. Do not add clients, polling, history/state queries, protocol interception, or direct backend dependencies. Existing MAS-facing HTTP/A2A contracts are the integration boundary. |

## Ordered Milestones and Tasks

Task status covers implementation and required verification. TODO tasks are planned and not started. BLOCKED tasks cannot proceed until the stated prerequisite is available; they can contain completed component work without satisfying all acceptance criteria.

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
- **Status:** DONE as a feasibility investigation with a negative result for session polling alone. All 14 checks in `scripts/verify-mas-session-contract.py` pass against the unchanged reviewed revision. The Public MAS Contract Investigation section records the usable APIs, pre-response engine submission, non-live REST state, filtered stream data, thread reuse, and cancellation/status limits. No complete lifecycle is claimed. DEC-14 now selects a dedicated-session contract instead of relying on shared-session polling. Temporal access remains excluded by DEC-15.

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
- **Status:** DONE as a public-interface investigation. The 14-check probe covers these cases and caller/MCP/tracing compatibility. It confirms current-session terminal status is available, while original-execution reconciliation across later submissions is not supplied by these endpoints. DEC-14 resolves the latter limitation by enforcing one submission per dedicated session; MAS-04 implements observation under that contract. Earlier reverted MAS/Temporal tests are historical evidence only and do not establish current integration coverage.

#### SPIKE-03: Confirm the Existing Bridge Handoff

- **Objective:** Identify a supported handoff of bridge-issued RHBK authorization to Praxis while preserving unchanged MAS authentication.
- **Design sections:** Initiating OAuth credential contract; Connect the validated Console bridge to delegation establishment.
- **Dependencies:** ENAB-01 and SPIKE-06.
- **Implementation scope:** Resolve DEC-02 using the retained bridge evidence and an external integration surface demonstrated by SPIKE-06. Distinguish the Console bearer, RH SSO ID token, RHBK Token_A, and service authentication. Preserve MAS caller credentials for MCP and tracing. Do not add MAS issuer validation or header parsing.
- **Acceptance criteria:** Record which component receives each credential and its issuer, audience, subject mapping, and expiry without token values. Demonstrate that Praxis receives valid initiating authorization and MAS receives a bearer accepted by its existing validator. No unconsumed header is treated as a working handoff.
- **Required tests and verification:** Verify internal RHBK ACME provisioning independently of the Console issuer, then exercise the selected handoff with unchanged MAS. Record the external Console caller dependency without asserting it adopted a new contract.
- **Status:** BLOCKED on the absent external Console connector and its authenticated caller-to-subject handoff. ACME same-bearer handoff is implemented in the adapter and HTTP tests preserve MAS caller authentication. The validated Console bridge remains accepted prior evidence; its actual authenticated handoff/connector and external caller adoption are absent. A distinct unverified bridge token is rejected. No unused header is treated as MAS integration.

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
- **Status:** DONE. `cargo +1.95.0 test --locked --manifest-path demo/app/Cargo.toml` passed (13 tests), `cargo +1.95.0 clippy --locked --manifest-path demo/app/Cargo.toml --all-targets -- -D warnings` passed, and formatting checks passed. The ACME helper requires the configured Agent A and Agent B UIDs in successful results and dispatches, rejects repeated or unexpected UIDs, and records the verified UIDs in trace evidence. Offline Helm lint and default/MAS renders passed with an explicit apps domain. Seven tests in `tests/test_chart_acme_issuer.py` verify internal RHBK provisioning, token endpoint and assertion audience, independent/defaulted ACME access-token audience, preservation of the external MAS API issuer/audience, configurable expected Agent UIDs, rejection of duplicate UIDs, and immutable MAS baseline image references. The app has no Orchestrator role, workflow implementation, or direct ACME-to-Rust client. The chart has no Rust profile, route, ConfigMap, or Deployment. Rendered resources contain MAS API/Worker, Agent A/B, and the MAS ACME test, with no Rust Orchestrator resources.

#### SPIKE-04: Verify Target Token Claims and ACME Renewability

- **Objective:** Establish that RHBK policy produces the claims required by both target Agents and that ACME can establish renewable authorization.
- **Design sections:** Renewable authorization implementation; Initiating OAuth credential contract; Agent selection and discovery.
- **Dependencies:** PRX-03.
- **Implementation scope:** Resolve DEC-08 using a known supported RHBK initiating credential and the ACME service-account credential. Verify Agent A and Agent B target audiences, issuer, mapped subject, agent.invoke scope, expiry, and refresh-token rotation.
- **Acceptance criteria:** Evidence establishes both target token profiles and ACME renewable-grant behavior without logging raw tokens. If RHBK policy does not issue the expected scope, record the policy change required before MAS acceptance.
- **Required tests and verification:** Run a focused live acquisition for each target, then a second acquisition using the rotated renewable credential. Verify claims from Agent-side evidence and record token acquisition and expiry times.
- **Status:** DONE for the credential investigation and isolated Agent verification. The current realm's ACME grant reproducibly fails renewable establishment with HTTP 400 because it has a transient session. On deployed RHBK 26.6.9.redhat-00002, the single client attribute client_credentials.use_refresh_token=true fixes this while retaining requester SAME_SESSION. Real temporary Agents verified issuer, subject, target audience, agent.invoke, expiry, and Praxis workload identity. Agent B token iat was seven seconds after Token_A expiry. Both refreshes returned replacements; the next acquisition used the first replacement. A separate rotation-enabled profile rejected consumed-token replay with 400 invalid_grant; functional renewal also passed with rotation disabled. All temporary realms/pods were removed. [Redacted evidence](verification/rhbk-acme-renewal-2026-11-10.json) records both profiles and cleanup. Twenty probe safety tests pass, including creation-response loss, ownership-checked cleanup, and credential-bearing redirect denial. The chart provisions the compatible client attribute only in the new delegation profile; an existing mismatched client is rejected rather than silently overwritten. Existing live realm migration and composed acceptance remain pending.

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

The MAS-prefixed task IDs identify integration with MAS, not ownership of MAS source changes. All implementation in these tasks belongs to Praxis-owned code and supported deployment configuration. Their adapters use the completed SPIKE-06 investigation and selected DEC-14 contract.

#### MAS-01: Integrate the Initiating Authorization Handoff

- **Objective:** Deliver the existing bridge's RHBK authorization to Praxis without changing MAS caller authentication.
- **Design sections:** Initiating OAuth credential contract; Connect the validated Console bridge to delegation establishment; Ordered implementation checklist.
- **Dependencies:** SPIKE-06, SPIKE-03, PRX-03, and SPIKE-04.
- **Implementation scope:** Implement only the Praxis-owned caller/ingress integration demonstrated by the spikes. Preserve the existing MAS Authorization contract. Supply the initiating credential transiently to Praxis INITIATE with the separate initiation-service identity. Correct or remove unused header/environment scaffolding once its replacement is proved; do not add a MAS consumer for it.
- **Acceptance criteria:** Praxis receives authenticated initiating authorization bound to the correct caller and execution; MAS accepts its existing caller bearer. Tokens are absent from new logs, persisted adapter state, and new Temporal fields. Service credentials resolve to distinct configured principals.
- **Required tests and verification:** Test the supported ingress/caller path, invalid or missing initiating credentials, subject/caller mismatch, redaction, and preservation of existing MAS/MCP authentication. Verify ACME issuer independence; record external Console caller adoption separately.
- **Status:** BLOCKED on SPIKE-03's external Console handoff and composed deployment verification. The Praxis adapter implements ACME handoff, validates the caller through MAS before allocating run state, rejects unsupported credential substitution, and preserves the original bearer on MAS create/submit. HTTP boundary tests pass. External Console adoption and deployed ACME verification remain outstanding; no MAS consumer is added.

#### MAS-02: Bind Delegation to the Submitted Execution

- **Objective:** Associate one Praxis reference with the authoritative MAS execution through external integration.
- **Design sections:** MAS application session and execution; MAS propagation; Proposed execution sequence. The proposed `RunContext` modification is superseded by the scope constraint.
- **Dependencies:** SPIKE-06, MAS-01, PRX-02, PRX-03, PRX-05, SPIKE-02, and SPIKE-05.
- **Implementation scope:** Implement the execution association proved by SPIKE-06 in Praxis-owned integration. Preserve existing MAS handle generation and `RunContext`. Use INITIATE/RECOVER with immutable targets/scopes. Handle definitive failure and unknown start according to the externally verified DEC-12 contract; do not silently add durable storage or resubmit graph work.
- **Acceptance criteria:** DEC-14 explicitly resolves the original parent-Workflow-ID and before-engine-submit requirements using the completed SPIKE-06 findings before this task starts. Do not silently weaken either requirement. Equivalent initialization/recovery reuses the reference without another grant. Later submissions receive different references. Unknown start never causes premature revocation. No additional credentials enter MAS context or Temporal payloads.
- **Required tests and verification:** Test lost INITIATE/submit responses, retries, delayed Worker start, definitive failure, and concurrent/later submissions. Verify recovery makes no additional grant and cannot rebind the stored subject. Prove the externally observed identity agrees with the original execution.
- **Status:** BLOCKED on MAS-01 and composed deployment verification. The adapter implements the selected dedicated-session contract, pre-submit INITIATE/RECOVER, immutable run mapping, concurrent distinct references, and one-shot submission. Tests cover lost responses, definitive rejection, credential-provider failure, staged-handle reconciliation, and no premature revocation. Real unchanged MAS validates generated drafts under a network guard. Deployment/composed verification remains outstanding. No RunContext or MAS submit-service edits are retained.

### Milestone 3: Bind A2A Requests Through Praxis Integration

The following task depends on proving an execution selector supported by unchanged MAS.

#### MAS-03: Bind and Authenticate Delegated A2A Requests

- **Objective:** Authenticate each delegated A2A request independently and associate it with its original execution.
- **Design sections:** A2A integration; Agent selection and discovery; SPIFFE optionality. The proposed A2A factory changes are superseded by the scope constraint.
- **Dependencies:** SPIKE-06, MAS-02, and PRX-03.
- **Implementation scope:** Use existing MAS Agent resource configuration and the Praxis-owned egress integration selected by SPIKE-06. Configure pinned Agent A/B cards and base/advertised interface URLs. Add service authentication and execution context at the proven external boundary. Do not modify MAS node/provider factories, replace caller credentials with delegation references, or guess an execution from a shared caller token.
- **Acceptance criteria:** Praxis receives the authorized execution principal, reference, and stable Praxis execution key. The adapter separately verifies and retains the linked original MAS Workflow ID under DEC-14. Concurrent executions cannot select each other's grant. Missing or inconsistent association fails closed. Both targets receive their own tokens. Existing unrelated A2A, MCP, and tracing behavior remains compatible.
- **Required tests and verification:** Exercise send/poll and applicable discovery/reconnect paths through the selected external integration. Test missing/forged context, concurrency, retries, advertised endpoints, and delayed execution after Token_A expiry. Do not infer streaming support from non-streaming simulators.
- **Status:** BLOCKED on MAS-02 and production OAuth/filter acquisition in the composed deployment. The alias lookup requires independently authenticated Worker calls. Fixed pinned cards, loopback relay, header replacement, and immutable key/reference injection are implemented. HTTP tests cover concurrent/old references, wrong principals, paths, and context stripping; chart tests verify mount isolation and ingress restrictions. SPIKE-07 separately proves real MAS transport. Both opt-in SDK tests verify actual send/poll/saved-task reconnect through the new adapter and relay; 31 HTTP tests include incremental SSE forwarding, reconnect authorization, bounded admission, and absolute request/stream read deadlines. The demo cards remain non-streaming. Production OAuth/filter acquisition and live workflow acceptance remain unverified. No MAS source modification is required.

### Milestone 4: Clean Up the Original Execution Externally

The following task uses authoritative terminal observation established by SPIKE-02.

#### MAS-04: Revoke Delegation From Verified Terminal State

- **Objective:** Revoke the original execution's delegation after completion, failure, or cancellation without adding MAS activities.
- **Design sections:** MAS terminal lifecycle hooks; Proposed execution sequence; Ordered implementation checklist. The proposed activity/workflow edits are superseded by the scope constraint.
- **Dependencies:** SPIKE-06, MAS-02, SPIKE-02, and PRX-02.
- **Implementation scope:** Implement cleanup in the Praxis-owned integration proved by the spikes. Observe the original execution; call idempotent REVOKE and retry transport failures independently of graph work. Do not derive the reference from mutable latest-session state or treat a cancel request as terminal completion. Do not add a second orchestrator.
- **Acceptance criteria:** Completion, failure, and confirmed cancellation revoke the correct reference. Repeated authorized cleanup succeeds; later ACQUIRE fails. A different dedicated MAS session remains unaffected; same-session continuation is excluded by DEC-14. Unknown execution state retains its explicit unresolved status and preserves the MAS outcome.
- **Required tests and verification:** Test all three terminal paths, status/cleanup transport failures, repeated cleanup, and an independent later run in a different dedicated session. Verify that cleanup cannot rerun graph work or revoke another active execution.
- **Status:** BLOCKED on MAS-02 and deployed original-execution cleanup using a current independent observation credential. The adapter checks only its original dedicated session, verifies the turn ID, distinguishes cancel acknowledgement, and retries REVOKE without changing business outcome or deleting MAS history. Tests cover all terminal paths, changed workflow, observation/provider failure, and cleanup retry. The server schedules independent observations with bounded concurrency. Live cleanup using a current observation credential remains unverified. No MAS Temporal activity/workflow edits are retained.

### Milestone 5: Verify the Composed Lifecycle

Complete acceptance only after the supported integration and the independent credential checks pass.

#### ACC-01: Run Console and ACME Acceptance

- **Objective:** Prove the composed lifecycle across the existing ingress, unchanged MAS/Temporal, Praxis integration, and both Agents.
- **Design sections:** Final acceptance evidence; Ordered implementation checklist.
- **Dependencies:** MAS-01, MAS-02, MAS-03, MAS-04, PRX-03, PRX-04, PRX-05, SPIKE-02, SPIKE-04, and SPIKE-06.
- **Implementation scope:** Extend Praxis-owned acceptance callers to exercise the Agent A/B blueprint for both initiators. Reuse prior bridge/ingress evidence. Record the unchanged MAS image digest. Run component checks before live acceptance and verify that the Helm release has an enabled registered test.
- **Acceptance criteria:** One execution has one reference; an equivalent initialization retry reuses it; later submissions differ. Delayed Worker execution succeeds after Token_A expiry using stored renewable authorization. Both Agents verify issuer, subject, audience, scope, and expiry. Renewal and rotation do not repeat INITIATE or the RH SSO grant. Completion, failure, and cancellation revoke the original reference. Concurrent/later submissions, MCP, and tracing remain correct. MAS remains the sole orchestrator and its source remains unchanged.
- **Required tests and verification:** Run relevant Praxis lifecycle/PPE/proxy tests, adapter integration tests, Helm/schema checks, and live Console/ACME flows. Assert successful results from both configured Agent UIDs, downstream task completion, and claim evidence; MAS COMPLETED alone is insufficient. Record credential timings without raw tokens. Do not require new tests or source changes in the MAS checkout.
- **Status:** BLOCKED on the reviewed MAS image's reproducible nonstreaming AgentResult.success defect, external Console handoff/adoption, and deployed integration verification. Source audit and real converter checks establish no supported response/config workaround: converter constructs state/is_success metadata, while the node reads missing status. Streaming is not a valid substitute and is not claimed. The dedicated-session adapter, chart, and ACME caller pass component verification, including actual Agent evidence validation and an optional strict two-target post-expiry check. SPIKE-04 now proves a compatible service-account policy with real temporary Agents, not a composed MAS lifecycle. Live source realm/workloads remain unchanged; no MAS rebuild is requested.

## Requirements-to-Tasks Traceability

Source-changing mechanisms from the review are retained below as explicit scope conflicts, rather than omitted requirements or approved MAS tasks.

| Design requirement | Tasks and disposition |
| --- | --- |
| Keep MAS source and image unchanged; MAS is the sole orchestrator | ENAB-01, ENAB-02, PRX-04, SPIKE-06, ACC-01. Hard implementation constraint. |
| Keep Praxis independent of Temporal; use public MAS HTTP and A2A interfaces | DEC-15, SPIKE-06, SPIKE-02, MAS-01 through MAS-04, ACC-01. Hard implementation constraint. |
| One opaque reference per execution; retain parent Workflow ID association | PRX-02, SPIKE-06, MAS-02, ACC-01. DEC-14 stores linked Praxis/MAS IDs separately and excludes same-session continuation. |
| INITIATE after parent Workflow ID allocation and before Temporal submission | Explicitly superseded by the user-selected DEC-14 timing: initialize under the Praxis execution key before submit, then retain the MAS Workflow ID separately. SPIKE-06, MAS-02, ACC-01 track verification. |
| Identifiers and a valid Worker token are insufficient authorization | PRX-01, PRX-03, MAS-03 |
| Separate OAuth subject, initiator, executor, and revocation authority | PRX-01, PRX-03, SPIKE-06, MAS-01, MAS-03 |
| Use distinct service identities through PPE API-key resolution | PRX-03, SPIKE-06, MAS-01, MAS-03. DEC-05 resolves adapter/key ownership; chart tests verify credential mount isolation. |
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
| Build the relationship before execution and preserve a run label on concurrent/delayed Agent calls | SPIKE-07, MAS-02, MAS-03. Adapter lookup and real SDK composition verified locally; deployed verification remains open. |
| Revoke the original execution on completion, failure, and cancellation | SPIKE-02, MAS-04, ACC-01. MAS lifecycle activity/workflow modifications are excluded. |
| Handle definitive/ambiguous start failure without revoking a running execution | SPIKE-06, SPIKE-02, MAS-02 |
| Recover a committed reference without storing Token_A or creating another grant | SPIKE-05, PRX-05, MAS-02 |
| Preserve caller credentials, MCP, tracing, unrelated A2A, and session/chat state | SPIKE-06, MAS-01, MAS-02, MAS-03, MAS-04, ACC-01. DEC-14 replaces shared-session continuation with retained state in separate sessions. |
| Preserve Praxis-to-Agent SVID issuance and ACME workload assertion | PRX-04, MAS-03, ACC-01 |
| Verify target claims, delayed acquisition, and renewable authorization without raw-token logging | SPIKE-04, MAS-03, ACC-01 |
| Preserve existing ingress topology and MAS handle generation | SPIKE-06, MAS-01, MAS-02. Any incompatible adapter proposal requires an explicit architectural decision. |
| Keep restart durability and forced-termination cleanup explicit | DEC-06, DEC-09, DEC-12, SPIKE-02. No new durability guarantee is assumed. |
| Pin the reviewed baseline source revision and immutable image digest | ENAB-02, ACC-01. No MAS image rebuild is required. |

## Risky Assumptions Requiring a Spike

Complete these checks before relying on the corresponding behavior:

- **Public execution association (component verification complete):** SPIKE-06 establishes the limits of session polling. SPIKE-07 positively verifies isolated per-run Agent URLs and pinned-card URLs through real MAS transport and local Praxis. The user selected dedicated sessions and preallocated Praxis keys; the adapter implements that contract and passes SDK composition tests. Deployed lifecycle verification remains open. Do not bypass these decisions through Temporal.
- **Bridge handoff (ACME implemented; Console external):** MAS does not consume the proposed subject-token header. The new adapter supports the same-bearer ACME handoff and preserves MAS caller credentials; a distinct Console bridge credential still requires its authenticated identity mapping. The Console source is absent from these checkouts.
- **Public start/terminal observation (limits verified):** SPIKE-02 reproduces the difference between a cancel acknowledgement and terminal state, lost submit response, and replacement of the latest session snapshot. No general original-execution cleanup guarantee is claimed. Both the former MAS-owned reconciler and direct Temporal access are excluded.
- **RHBK claims (isolated policy verified):** SPIKE-04 now proves the ACME service-account path with the compatible client attribute in isolated realms, real Agent B validation after Token_A expiry, both Agents' claims, and replacement use. The existing realm still needs explicit migration; these tests do not prove the composed adapter lifecycle or that both Agents were called after expiry.
- **Observation throughput (demo limitation):** The registry retains at most 10,000 runs, while eight workers observe pending sessions through sequential MAS reads. Slow responses or a backlog delay revocation. The record cap bounds memory, not cleanup time. Establish a measured latency target and load evidence before treating this profile as a production cleanup guarantee.
- **Process-local state (accepted initial limitation):** Praxis has one replica and in-memory stores. Restart loses active sessions and grants. Do not claim recovery after a Praxis restart or introduce new durability requirements silently.
- **INITIATE recovery (verified within Praxis process lifetime):** PRX-05 returns the existing reference using the original API principal, Workflow ID, and immutable bindings. It neither changes the subject nor calls the OAuth server. External use remains part of MAS-02.
- **A2A transport coverage (partially verified):** SPIKE-07 proves non-streaming JSON-RPC request labeling with the baseline client. REST-only cards are incompatible with its default transport selection. The SDK composition tests additionally verify polling and saved-task reconnect; controlled HTTP tests verify incremental SSE forwarding and reconnect authorization. Those peers do not establish live MAS streaming or composed OAuth acceptance. The reproduced MAS result-metadata mismatch still prevents successful-Agent acceptance.
- **Image provenance (verified for the baseline):** The chart pins the reviewed MAS digest. Live image IDs agree, but the installed release still declares a mutable tag. A source-free integration must retain the baseline image and cannot depend on a rebuilt MAS.

## Recommended Next Task

The next implementation task is MAS-02's isolated ACME deployment verification once its external prerequisites are available. Use the verified RHBK client setting, a separate internal-issuer profile, PPE credentials, a published Praxis-owned acceptance image, and an independently renewed MAS observation credential. Component and SDK/relay verification is complete; the remaining-gates table identifies the external Console and baseline-result dependencies. No unblocked implementation task remains in this checkout. Retain the reviewed MAS image and the user's dedicated-session contract. Do not mark composed acceptance complete while the baseline Agent-result defect or external Console integration remains unresolved. Neither issue authorizes MAS source edits or Temporal access.
