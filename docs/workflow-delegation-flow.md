# Workflow Delegation Request Flow

This document describes the demo request from the ACME caller through workflow completion. It names each credential by its type and purpose so the HTTP Bearer scheme is not confused with the credential carried in it.

## Request and Credential Roles

| Credential | Sent on | Purpose | Validator |
| --- | --- | --- | --- |
| Caller SPIFFE JWT-SVID | `Authorization: Bearer` from ACME caller to Orchestrator and during task polling | Identifies the calling workload | Orchestrator validates it through the local SPIFFE Workload API |
| Orchestrator SPIFFE JWT-SVID | `Authorization: Bearer` from Orchestrator to Praxis | Identifies the workload allowed to manage and continue the workflow | Praxis validates it through the local SPIFFE Workload API |
| Initiating OAuth access token (Token_A) | `x-workflow-subject-token` during INITIATE only | Establishes the OAuth subject and renewable workflow authorization | Orchestrator verifies it with RHBK keys; Praxis introspects it at RHBK |
| Praxis SPIFFE JWT-SVID | `client_assertion` on Praxis-to-RHBK requests; `x-spiffe-jwt-svid` on Praxis-to-Agent requests | Authenticates the Praxis workload to RHBK or to the target Agent | RHBK Federated Client Authentication or the Agent's local SPIFFE Workload API |
| Renewable OAuth credential | Praxis-to-RHBK refresh request only | Continues the workflow after Token_A expires | RHBK |
| Target OAuth access token | `Authorization: Bearer` from Praxis to Agent | Grants the OAuth authority for one target operation | Agent verifies signature, issuer, audience, expiry, and scope against RHBK configuration |

The word `Bearer` names the HTTP authorization scheme. It does not identify the token format or issuer. For example, `Authorization: Bearer <SPIFFE JWT-SVID>` carries a SPIFFE workload identity, while `Authorization: Bearer <OAuth access token>` carries OAuth authority. The receiving service uses a different validator for each credential.

The chart mounts the SPIFFE Workload API socket into each application workload through the CSI driver. Each workload asks the API for a JWT-SVID for the destination audience. The chart does not provide a static JWT-SVID file.

## End-to-End Sequence

```mermaid
sequenceDiagram
    autonumber
    participant C as ACME caller
    participant O as Orchestrator
    participant P as Praxis filter and manager
    participant W as Local SPIFFE Workload API
    participant R as RHBK
    participant D as Delegation and credential stores
    participant A as Agent A or Agent B

    Note over C,A: Each workload has a CSI-mounted Workload API socket and fetches its own JWT-SVID for the destination audience.

    C->>R: Demo only: password grant obtains Token_A
    C->>W: Fetch JWT-SVID for audience workflow-orchestrator
    W-->>C: Caller SPIFFE JWT-SVID
    C->>O: POST /message:send; Authorization Bearer = caller JWT-SVID; x-workflow-subject-token = Token_A
    O->>W: Validate caller JWT-SVID and obtain caller SPIFFE ID
    W-->>O: Validated caller identity
    O->>R: Verify Token_A signature and claims
    R-->>O: Token_A claims, including root subject and expiry
    O-->>C: A2A task accepted in working state with task ID

    par Workflow execution continues in the background
    O->>W: Fetch JWT-SVID for Praxis audience
    W-->>O: Orchestrator SPIFFE JWT-SVID
    O->>P: POST /_praxis/delegations/initiate; Authorization Bearer = Orchestrator JWT-SVID; send workflow, targets, scopes, and Token_A
    P->>W: Validate Orchestrator JWT-SVID
    W-->>P: Authenticated Orchestrator SPIFFE ID
    P->>R: Introspect Token_A; authenticate Praxis client with a separate SPIFFE client_assertion
    R-->>P: Active token and immutable root subject
    P->>R: Standard Token Exchange of Token_A for renewable authorization; authenticate Praxis client with SPIFFE client_assertion
    R-->>P: OAuth response with renewable refresh credential
    P->>D: Store renewable credential separately from session metadata
    P->>D: Store session ID, workflow ID, root subject, bound Orchestrator SPIFFE ID, target and scope policy, and secret reference
    P-->>O: 201 with opaque delegation_session_id only
    Note over C,O: Token_A is discarded after INITIATE. Later workflow calls use the session ID and a fresh Orchestrator JWT-SVID.

    loop For each target, Agent A and then Agent B
        O->>W: Fetch fresh JWT-SVID for Praxis audience
        W-->>O: Orchestrator SPIFFE JWT-SVID
        O->>P: Routed request with Authorization Bearer = Orchestrator JWT-SVID; workflow ID and session ID
        P->>W: Validate caller JWT-SVID
        W-->>P: Authenticated Orchestrator SPIFFE ID
        P->>D: Load active session and renewable credential
        D-->>P: Session metadata and renewable credential
        Note over P: Check workflow match, bound caller, target allowlist, and requested scope ceiling
        P->>R: Refresh renewable credential; authenticate Praxis client with SPIFFE client_assertion
        R-->>P: Fresh base OAuth access token and optional rotated renewable credential
        opt RHBK rotated the renewable credential
            P->>D: Store replacement and update the session reference
            P->>D: Delete the previous renewable credential
        end
        P->>R: Standard Token Exchange for the routed target audience
        R-->>P: Short-lived target OAuth access token
        P->>W: Fetch Praxis JWT-SVID for the target Agent audience
        W-->>P: Praxis SPIFFE JWT-SVID
        P->>A: Forward request; Authorization Bearer = target OAuth token; x-spiffe-jwt-svid = Praxis JWT-SVID
        Note over P,A: Praxis removes workflow, session, target, scope, and subject-token headers before forwarding.
        A->>W: Validate x-spiffe-jwt-svid for the Agent audience
        W-->>A: Praxis SPIFFE ID
        Note over A: Verify the OAuth token locally with RHBK JWKS; check issuer, audience, expiry, and required scope.
        Note over A: The Agent accepts only when both the Praxis workload identity and OAuth authority checks pass.
        A-->>P: Agent result and redacted validation evidence
        P-->>O: Result; Praxis removes Authorization and x-spiffe-jwt-svid response headers
    end

    O->>W: Fetch fresh JWT-SVID for Praxis audience
    W-->>O: Orchestrator SPIFFE JWT-SVID
    O->>P: POST /_praxis/delegations/revoke with workflow ID and session ID
    P->>W: Validate Orchestrator JWT-SVID
    W-->>P: Authenticated Orchestrator SPIFFE ID
    P->>D: Mark session REVOKED and delete renewable credential
    P-->>O: 204 revoked

    O->>W: Fetch fresh JWT-SVID for Praxis audience
    W-->>O: Orchestrator SPIFFE JWT-SVID
    O->>P: Attempt another routed request with the revoked session
    P->>D: Load session
    D-->>P: Session is REVOKED or its renewable credential is absent
    P-->>O: 403 denied; no credential is issued
    O-->>C: A2A task completed with Agent A and Agent B evidence
    and Caller polls until the task reaches a terminal state
    loop While polling for task completion
        C->>W: Fetch fresh JWT-SVID for Orchestrator audience
        W-->>C: Caller SPIFFE JWT-SVID for the same workload identity
        C->>O: GET /tasks/{task_id}; Authorization Bearer = caller JWT-SVID
        O-->>C: Current task state or completed workflow result
    end
    end
```

## Following the Requests

1. **The ACME caller starts the request.** In this demo only, the caller obtains Token_A from RHBK with a password grant. Production callers obtain an initiating OAuth token from their normal user authentication flow. The ACME caller separately fetches a SPIFFE JWT-SVID for the Orchestrator audience.

2. **The Orchestrator authenticates the workload and creates a task.** It validates the caller JWT-SVID through its local Workload API, verifies Token_A with the RHBK issuer keys, creates a workflow ID, and returns an A2A task in the working state.

3. **The Orchestrator initializes the delegation session.** It sends Token_A in `x-workflow-subject-token`, not in the `Authorization` header. The `Authorization` header carries the Orchestrator SPIFFE JWT-SVID. Praxis validates that SVID and binds its SPIFFE ID to the session.

4. **Praxis establishes renewable OAuth authorization.** Praxis introspects Token_A at RHBK and records its immutable OAuth subject as `root_subject`. Praxis then uses Standard Token Exchange to obtain renewable authorization. In this chart configuration, Praxis authenticates itself to RHBK with Federated Client Authentication and a separate SPIFFE JWT-SVID in the `client_assertion` field, with the RHBK issuer as its audience. That assertion identifies the Praxis workload; it does not carry Token_A's user authority.

5. **Praxis stores the session and returns its reference.** Praxis keeps the renewable credential in the credential store. Session metadata stores the workflow ID, root subject, authenticated Orchestrator SPIFFE ID, allowed targets, scope ceiling, and renewable credential reference. The response contains only the opaque `delegation_session_id`.

6. **The Orchestrator invokes each Agent through Praxis.** It sends a fresh Orchestrator JWT-SVID and the workflow and session identifiers. It does not send Token_A again. Praxis validates the same bound SPIFFE identity, session state, workflow match, target policy, and scope ceiling.

7. **Praxis obtains a target credential.** For each routed request, Praxis uses the stored renewable credential to refresh authorization at RHBK, stores any rotated credential, and exchanges the fresh access token for the target audience. Praxis enforces the configured maximum token lifetime.

8. **Praxis sends two separate credentials to the Agent.** The `Authorization` header carries the target-specific OAuth access token. The `x-spiffe-jwt-svid` header carries a Praxis JWT-SVID for the Agent audience. The Agent validates the SVID with its local Workload API and checks that it identifies the expected Praxis workload. Separately, it verifies the OAuth token's issuer, audience, expiry, and required scope.

9. **The workflow runs on Agent A and Agent B.** The demo routes both the Agent Card request and the operation request through Praxis. Each routed request passes through ACQUIRE. Praxis removes internal workflow headers before forwarding and removes both credential headers from the response. The Orchestrator checks that each Agent received the unchanged root subject and that no internal headers reached the Agent.

10. **The Orchestrator revokes the session.** It calls REVOKE with a fresh JWT-SVID, workflow ID, and session ID. Praxis marks the session revoked and deletes the renewable credential. A subsequent request using that session is denied.

11. **The caller receives the final task result.** The Orchestrator marks the A2A task complete only after the Agent checks pass and the post-revocation ACQUIRE attempt is denied. The caller polls with fresh JWT-SVIDs for the same workload identity. Polling does not require Token_A.

## Identity and Authorization Boundaries

- **SPIFFE identity** answers which workload is making a request. Praxis and the Agents validate JWT-SVIDs through their local Workload APIs.
- **OAuth authorization** answers which user authority the workflow carries and what the target token permits. RHBK issues and refreshes OAuth tokens; Agents validate target tokens against RHBK's issuer and audience configuration.
- **The Orchestrator SPIFFE ID** is the authenticated workload bound to the session. The session does not infer an Agent identity from the Orchestrator.
- **The root subject** is the OAuth subject established from Token_A during INITIATE. It is separate from the caller SPIFFE ID.
- **The workflow ID** correlates requests. It does not authenticate a caller.
- **The delegation session ID** is an opaque store lookup reference. It is not a bearer credential.
- **Renewable credentials** remain inside Praxis's delegation security boundary and never reach the Orchestrator or Agents.
- **An Agent request** is accepted only after both checks succeed: Praxis workload identity and target-specific OAuth authority.

## PoC Boundaries

The chart uses test-only in-memory session and credential stores. A Praxis restart or pipeline reload loses active sessions. The PoC assumes that RHBK keeps the renewable credential valid for the test workflow. It does not implement renewable credential expiry recovery, proactive renewal, reauthentication, or durable multi-replica coordination.

A successful REVOKE denies later ACQUIRE requests. Target OAuth tokens already issued by RHBK remain usable until they expire.
