# Workflow Delegation Architecture

MAS is the workflow orchestrator. Praxis owns INITIATE, RECOVER, ACQUIRE, REVOKE, session policy, renewable credential use, and downstream credential injection. Red Hat build of Keycloak (RHBK) remains the authorization server and token issuer.

## Components and Trust Boundaries

```mermaid
flowchart TD
    API[MAS API] -->|API key| PPE[PPE identity and API-key policy]
    Worker[MAS Worker] -->|Worker key and execution context| PPE
    PPE -->|AuthenticatedIdentity| F[Praxis workflow_delegation filter]
    Worker -. optional compatibility path .->|JWT-SVID| WA[Workload API validator]
    WA -. caller identity only .-> F
    F --> M[DelegationManager]
    M --> D[DelegationStore: session metadata]
    M --> S[CredentialStore: renewable secret]
    M --> I[AuthorizationServer interface]
    I --> R[RhbkAuthorizationServer]
    R -->|HTTPS introspection, refresh, exchange| K[RHBK]
    F -->|Target OAuth token and Praxis JWT-SVID| A[Agent A or Agent B]
```

The PPE and optional SVID paths are mutually exclusive chart profiles. PPE identities authorize the delegation lifecycle. The optional MAS Worker SPIFFE proxy profile validates a caller JWT-SVID but does not grant INITIATE, ACQUIRE, or REVOKE permission. The current proxy strips workflow context, so a validated request without session context fails with HTTP 400; complete context is still denied with HTTP 403 unless PPE authenticated the caller. The separate Rust Orchestrator and its direct ACME caller are not deployed.

The standard Praxis server discovers the extension through its external-filter metadata when the crate is a direct server dependency. The filter owns a reusable, bounded HTTP client for authorization-server calls. Refer to [Integration Details](integration/README.md) for registration and package alignment.

The filter runs after routing and before load balancing. Routing selects a cluster, the filter checks the session and target policy, and load balancing selects an endpoint. INITIATE, RECOVER, and REVOKE return local responses. A downstream request triggers ACQUIRE.

## Credential Roles

| Credential | Purpose | Handling |
| --- | --- | --- |
| MAS API key | Authenticates the API principal for INITIATE and compensating REVOKE | PPE resolves it to a stable `AuthenticatedIdentity` |
| MAS Worker key | Authenticates the Worker principal for ACQUIRE and terminal REVOKE | PPE resolves it independently from the API key |
| Optional caller JWT-SVID | Authenticates a compatibility proxy request | Validated for one configured audience; grants no lifecycle permission |
| RHBK Token_A | Establishes renewable authorization during INITIATE | Used only during INITIATE and never placed in Temporal payloads |
| Renewable credential | Continues authorization after Token_A expires | Stored through `CredentialStore` and withheld from MAS |
| Execution access token | Authorizes one downstream Agent request | Short-lived, target-specific, and injected by Praxis |
| Praxis JWT-SVID | Authenticates Praxis to the target Agent | Fetched from the Workload API for the Agent audience |

The API key, Worker key, and Token_A represent separate authority. PPE identity identifies the immediate lifecycle caller. RHBK introspection of Token_A establishes the immutable `root_subject` for the workflow session.

The `delegation_session_id` is an opaque lookup reference. It does not authenticate the caller. Each lifecycle request authenticates independently through PPE and must satisfy the operation-specific principal policy. The optional SVID compatibility profile cannot satisfy that policy.

## Identity Model

| Value | Established by | Meaning |
| --- | --- | --- |
| `root_subject` | RHBK introspection during INITIATE | OAuth subject whose authorization starts the workflow |
| `initiator_principal` | PPE identity during INITIATE | Service principal that creates the session and may compensate submission |
| `executor_principals` | Praxis operation policy | Principals permitted to acquire target credentials |
| `revoker_principals` | Praxis operation policy | Principals permitted to revoke the session |
| `workflow_id` | MAS parent execution | Correlation value checked against session metadata; not caller authentication |
| `delegation_session_id` | Praxis | Opaque reference selecting one session; not a bearer credential |
| `authenticated_workload` | Optional Workload API validation | Caller identity evidence for the compatibility proxy only |

The extension does not derive lifecycle authority from mTLS certificate metadata or `peer_identity_trust`. A MAS Worker's SPIFFE ID does not replace PPE authorization. The current flow does not carry an RFC 8693 actor token or nested `act` lineage.

## Session and Secret Storage

`DelegationSession` stores an opaque ID, workflow ID, root subject, initiating principal, configured executor and revoker principals, status, allowed targets, scope ceiling, creation time, optional expiration, and a `SecretRef`. `DelegationStore` manages session metadata. `CredentialStore` stores renewable secrets separately. Secret types use secrecy and zeroization support, and token-bearing types avoid ordinary Debug output.

The current YAML factory uses explicitly test-only in-memory stores. A process restart or pipeline reload removes sessions and secrets. Production hosts need durable `DelegationStore` and `CredentialStore` implementations and must protect renewable credentials.

The manager's asynchronous mutex serializes lifecycle operations within one manager instance and protects refresh-token rotation from concurrent requests handled by that manager. It does not coordinate separate managers or processes. The current demo uses one Praxis replica; a multi-manager deployment needs a shared atomic execution index and coordination. Durable storage and restart recovery remain outside the initial PoC scope.

RHBK controls renewable credential lifetime and idle policy. The extension refreshes on demand and does not perform proactive renewal or reauthentication.

## Initiating a Session

The MAS API sends `POST /_praxis/delegations/initiate` with its PPE API key, RHBK Token_A in `x-workflow-subject-token`, and workflow, target, and scope context:

```http
Authorization: Bearer <mas-api-key>
x-workflow-subject-token: <rhbk-token-a>
x-workflow-id: W123
x-workflow-targets: agent-a,agent-b
x-workflow-scope: agent.invoke
```

PPE validates the key and publishes the configured API principal. Praxis introspects Token_A through RHBK and requires an active response with a non-empty subject. That subject becomes `root_subject`. The RHBK adapter then establishes renewable authorization for the continuation audience, which must equal the requester client ID. Praxis stores the renewable secret separately and returns only `delegation_session_id`.

An equivalent INITIATE retry for the same authenticated initiator and parent Workflow ID reuses the active reference after confirming the same active OAuth subject, target set, and scope set. It does not establish another renewable grant. A new Workflow ID creates a new session. The API key and Token_A are not retained as session metadata.

## Acquiring a Target Credential

MAS propagates the opaque session reference and original parent Workflow ID in trusted execution context. The Worker sends each routed A2A request with its PPE API key, `x-workflow-id`, and `x-workflow-delegation-session`. Praxis checks the Worker principal, session status, workflow match, target allowlist, and scope ceiling.

The manager refreshes the renewable authorization, exchanges the resulting access token for the configured target audience, and enforces `max_token_lifetime_seconds`. If RHBK rotates the renewable credential, Praxis stores the replacement before completing the operation. Praxis sends the short-lived OAuth token and a target-audience JWT-SVID to the Agent. It strips the internal workflow, session, target, scope, and subject-token headers before forwarding.

Praxis scopes are local policy values. RHBK roles, client scopes, audience mappers, and claims must separately grant the target permissions that the Agent enforces. The adapter does not send Praxis scopes as OAuth `scope` parameters.

## Revoking a Session

The MAS API can revoke a session after a definitive submit failure. The Worker can revoke it through terminal cleanup after completion, failure, or cancellation. Both use an authorized PPE principal, the original workflow ID, and the opaque session reference. Praxis marks the session revoked and deletes its renewable secret. Authorized repeated REVOKE requests retry credential deletion; later ACQUIRE requests fail closed.

REVOKE does not call the RHBK revocation endpoint. Target access tokens already issued remain valid until expiry, and requests admitted before revocation can already be in flight.

## Authorization Server Integration

`AuthorizationServer` defines establish, refresh, and target-acquisition operations. `RhbkAuthorizationServer` implements those operations with OAuth introspection, refresh-token, and token-exchange requests.

RHBK endpoints use HTTPS. Each request has a configurable deadline and a 16 KiB response-body limit. The extension uses either a named requester client-secret environment variable or SPIFFE JWT-SVID assertions for Keycloak Federated Client Authentication. In assertion mode, RHBK resolves the requester from the assertion subject.

## Validation

Lifecycle tests use a fake authorization server and verify continuation after Token_A is discarded, refresh rotation, policy denial, store failures, and revocation. The PPE filter-chain test verifies API and Worker permissions, invalid keys, and cleanup. A separate compatibility test verifies that valid inbound SVID authentication reaches context validation but cannot grant lifecycle access. The live Workload API test validates outbound JWT-SVID issuance and is ignored unless explicitly enabled. The current MAS baseline does not implement the Praxis delegation lifecycle; the end-to-end flow remains blocked by the user's instruction not to change MAS and by the missing immutable implementation image.

## Policy Engine Delegation

[PPE Delegation and Workflow Sessions](docs/architecture/ppe-delegation.md) compares token exchange, scope handling, and the renewable-session boundary. PPE authenticates MAS lifecycle callers; Praxis owns the renewable workflow session and authorization lifecycle.
