# MAS Workflow Delegation Flow

MAS is the workflow orchestrator. Praxis owns execution delegation, renewable authorization, and target-token injection. No standalone Rust workflow orchestrator participates in this flow.

The current API contract keeps the MAS caller credential separate from the internal RHBK access token used to establish delegation. The caller sends RHBK `Token_A` on `X-Delegation-Subject-Token`; MAS presents it only to Praxis INITIATE. For ACME, its internal RHBK access token can also be the value on `Authorization`. For Console, the caller keeps its existing MAS access token on `Authorization` and supplies the bridge result separately.

## Credential Roles

| Credential | Sent on | Purpose | Validator or owner |
| --- | --- | --- | --- |
| MAS caller access token | `Authorization: Bearer` on the MAS submit request | Authenticates the caller and preserves existing MCP and submitter-tracing behavior | MAS's configured caller-token validator |
| RHBK `Token_A` | `X-Delegation-Subject-Token` on submit, then `x-workflow-subject-token` from MAS to Praxis INITIATE | Establishes the OAuth subject for renewable delegation | Praxis introspects it with RHBK; MAS does not copy it into `RunContext` or Temporal |
| MAS API service key | `Authorization: Bearer` from MAS API to Praxis INITIATE and compensation REVOKE | Resolves to the PPE `mas-api` principal | Praxis PPE identity policy |
| MAS Worker service key | `Authorization: Bearer` from MAS Worker to Praxis ACQUIRE and REVOKE | Resolves to the PPE `mas-worker` principal | Praxis PPE identity policy |
| Delegation reference | `RunContext.delegation_session_id` in the Temporal payload and `x-workflow-delegation-session` on Worker requests | Selects one Praxis execution record | Praxis checks it together with the authenticated principal and Workflow ID |
| Renewable OAuth credential | Praxis-to-RHBK refresh request only | Continues authorization after `Token_A` expires | Stored in Praxis's credential store |
| Target OAuth access token | `Authorization: Bearer` from Praxis to Agent A or Agent B | Grants one target-specific operation | Agent checks issuer, subject, audience, scope, and expiry |
| Praxis JWT-SVID | `x-spiffe-jwt-svid` from Praxis to an Agent | Authenticates the Praxis workload | Agent validates it through the SPIFFE Workload API |

The `Bearer` scheme does not define a token's issuer or meaning. The MAS caller token, the API and Worker service keys, and Praxis's injected target token are separate credentials with separate validators.

## Execution Sequence

```mermaid
sequenceDiagram
    autonumber
    participant C as Console or ACME caller
    participant B as Accepted Console bridge
    participant M as MAS API
    participant T as Temporal
    participant W as MAS Worker
    participant P as Praxis
    participant R as RHBK
    participant A as Agent A or Agent B

    opt Console submission
        C->>B: Use existing RH SSO ID-token bridge
        B-->>C: Internal RHBK Token_A
    end
    Note over C: ACME obtains its internal RHBK access token directly.
    C->>M: Submit with caller Authorization and X-Delegation-Subject-Token
    M->>M: Allocate the parent Workflow ID
    M->>P: INITIATE with mas-api key, Token_A, Workflow ID, targets, and scope
    P->>R: Introspect Token_A and establish renewable authorization
    R-->>P: OAuth subject and renewable credential
    P-->>M: Opaque delegation reference
    M->>T: Start SessionWorkflow with RunContext reference and original caller credentials
    T-->>C: HTTP 202 with session and Workflow IDs

    T->>W: Execute workflow activity with serialized context
    W->>P: A2A request with mas-worker key, reference, and Workflow ID
    P->>R: Refresh and exchange for the selected Agent audience
    R-->>P: Short-lived target access token
    P->>A: Forward routed request with target access token and Praxis JWT-SVID
    A-->>P: Agent response
    P-->>W: Response with internal delegation headers removed
    W->>T: Complete, fail, or cancel graph execution
    T->>W: Run terminal cleanup activity
    W->>P: REVOKE original reference and Workflow ID
    P->>P: Mark revoked and delete renewable credential
```

## Target Request and Failure Handling

This section describes the target MAS behavior. The current MAS baseline does not implement this lifecycle, and the user has prohibited changes to the MAS checkout. Praxis chart settings and the ACME header alone do not enable delegation.

1. MAS requires `X-Delegation-Subject-Token` only when `PRAXIS_DELEGATION_ENABLED=true`. It leaves the existing `Authorization` credential in `RunContext.credentials` for current caller behavior.
2. MAS allocates and persists the parent Workflow ID, calls INITIATE with fixed `agent-a`, `agent-b`, and `agent.invoke` policy, then durably stores the returned opaque reference before attaching it to `RunContext` and starting Temporal. If MAS loses the INITIATE response before storing the reference, it calls `POST /_praxis/delegations/recover` with the API key, Workflow ID, targets, and scopes. Praxis returns the existing reference without changing the stored OAuth subject or creating a grant.
3. A transport retry of INITIATE reuses the same Workflow ID. A separate public submit creates a new execution and is not HTTP-idempotent.
4. If Temporal reports a definitive start failure, MAS compensates with REVOKE. If the start response is lost, MAS describes the preallocated Workflow ID. A confirmed execution proceeds normally; a confirmed not-found result allows compensation.
5. If both start and describe fail, MAS records an indeterminate result with the Workflow ID and keeps the delegation active because a workflow might exist. The recommended recovery is a durable MAS-owned reconciliation record keyed by Workflow ID. A reconciler queries that execution, retains the delegation and alerts while Temporal is unavailable, and retries REVOKE only after Temporal confirms a terminal or definitively unable-to-run execution. SPIKE-02 must verify that a not-found result is conclusive before the reconciler uses it. DEC-12 records this recommendation; it is not implemented.
6. Delegated A2A nodes must select `delegation_target` and contain a static Agent Card. MAS routes all advertised interface URLs through the configured Praxis base URL. This avoids protected Agent Card discovery during API-side graph construction. Nodes without a delegation target retain their existing A2A behavior.
7. The MAS Worker sends the Worker key, opaque reference, and original Workflow ID on delegated A2A calls. The caller token is never used as a fallback for these nodes. MCP continues to use the caller credential.
8. The Temporal terminal activity revokes by its own Workflow ID and original RunContext reference. It does not read MongoDB's mutable latest session state. Cleanup retries transport errors and does not replace the graph's success, failure, or cancellation result.
9. MAS tracing filters `X-Delegation-Subject-Token` before passing headers to tracing adapters. The token is not logged or serialized into MongoDB or Temporal.

## Current Deployment State

`mas.delegation.enabled=true` provisions the API and Worker service-key references and enables the PPE profile. Keep the API-key directory and raw keys in external Secrets. The profile is mutually exclusive with `mas.enableSpiffe`.

The current MAS baseline does not implement the lifecycle described in this document, and the chart uses a mutable MAS image. The ACME acceptance caller sends its internal RHBK access token on the proposed submit header; the external Console caller must adopt the same header contract. Track implementation, image provenance, live target claims, and composed acceptance in the [implementation plan](IMPLEMENTATION.md).
