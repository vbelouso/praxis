# Workflow Delegation Architecture

Praxis manages Workflow Delegation Sessions above standard OAuth operations. It owns INITIATE, ACQUIRE, REVOKE, session policy, renewable credential use, and downstream credential injection. Red Hat build of Keycloak (RHBK) remains the authorization server and token issuer.

## Components and Trust Boundaries

```mermaid
flowchart TD
    O[Orchestrator] -->|JWT-SVID and workflow context| F[Praxis workflow_delegation filter]
    F -->|Validate caller| W[SPIFFE Workload API]
    F --> M[DelegationManager]
    M --> D[DelegationStore: session metadata]
    M --> S[CredentialStore: renewable secrets]
    M --> I[AuthorizationServer interface]
    I --> R[RhbkAuthorizationServer]
    R -->|HTTPS introspection, refresh, exchange| K[RHBK]
    F -->|Short-lived target Bearer token| A[Downstream Agent]
```

The standard Praxis server discovers the extension through its external-filter metadata when the crate is a direct server dependency. The filter owns a reusable, bounded HTTP client for authorization-server calls. Refer to [Integration Details](integration/README.md) for registration and package alignment.

The filter runs after routing and before load balancing. Routing selects a cluster, the filter checks the session and target policy, and load balancing selects an endpoint. INITIATE and REVOKE return local responses. A downstream request triggers ACQUIRE.

## Credential Roles

| Credential | Purpose | Handling |
| --- | --- | --- |
| Caller JWT-SVID | Authenticates the calling workload to Praxis | Validated through the SPIFFE Workload API and withheld from Agents |
| Initiating access token | Establishes renewable authorization during INITIATE | Used only during INITIATE |
| Renewable credential | Continues authorization after the initiating token expires | Stored through `CredentialStore` and withheld from callers |
| Execution access token | Authorizes a downstream Agent request | Short-lived, target-specific, and injected by Praxis |

The caller JWT-SVID and initiating access token represent separate identities and authority. The JWT-SVID identifies the workload that calls Praxis. RHBK introspection of the initiating access token establishes the immutable `root_subject` for the session.

The `delegation_session_id` is an opaque lookup reference. It does not authenticate the caller. Each lifecycle request also requires a valid JWT-SVID for the configured audience, the session's bound SPIFFE ID, the matching workflow ID, and an authorized target and scope.

## Identity Model

| Value | Established by | Meaning |
| --- | --- | --- |
| `root_subject` | RHBK introspection during INITIATE | OAuth subject whose authorization starts the workflow |
| `authenticated_workload` | Workload API validation on each operation | Immediate caller's validated SPIFFE ID |
| `bound_spiffe_id` | Stable identity recorded during INITIATE | Workload allowed to use and revoke the session |
| `workflow_id` | Caller input checked against session metadata | Workflow correlation and state binding |
| `current_actor` | Not represented in the current token flow | Semantic downstream actor identity |

The extension authenticates callers with SPIFFE JWT-SVIDs. It does not derive workflow authority from mTLS certificate metadata or `peer_identity_trust`. The Orchestrator's SPIFFE ID identifies the caller; it does not identify a downstream Agent. The current flow does not carry an RFC 8693 actor token or nested `act` lineage.

## Session and Secret Storage

`DelegationSession` stores an opaque ID, workflow ID, root subject, bound SPIFFE ID, status, allowed targets, scope ceiling, creation time, optional expiration, and a `SecretRef`. `DelegationStore` manages session metadata. `CredentialStore` stores renewable secrets separately. Secret types use secrecy and zeroization support, and token-bearing types avoid ordinary Debug output.

Production hosts provide durable `DelegationStore` and `CredentialStore` implementations. Protect renewable credentials with the deployment's access controls and secret-storage policies. The included YAML factory uses in-memory stores for integration validation; set `test_only_in_memory_storage: true` to select that mode. A process restart or pipeline reload removes its sessions and secrets.

The manager's asynchronous mutex serializes ACQUIRE and REVOKE within one manager instance. It protects refresh-token rotation from concurrent requests handled by that manager. It does not coordinate separate managers or processes. A multi-manager deployment must route each session to one active manager or provide equivalent coordination.

INITIATE leaves `expires_at` unset. RHBK controls renewable credential lifetime and idle policy. The extension refreshes on demand and does not perform proactive renewal or reauthentication.

## Initiating a Session

The caller sends `POST /_praxis/delegations/initiate` with a JWT-SVID in `Authorization`, the initiating access token in `x-workflow-subject-token`, and workflow, target, and scope context:

```http
Authorization: Bearer <caller-JWT-SVID>
x-workflow-subject-token: <initiating-access-token>
x-workflow-id: W123
x-workflow-targets: agent-c
x-workflow-scope: agent.invoke
```

Praxis validates the JWT-SVID through the local SPIFFE Workload API and records the returned SPIFFE ID as the session owner. The RHBK adapter introspects the initiating token and requires an active response with a non-empty subject. That subject becomes `root_subject`.

The RHBK adapter uses Standard Token Exchange to establish renewable authorization for the continuation audience. The continuation audience must equal the requester client ID. The manager stores the renewable secret and creates session metadata with its reference. The response contains only `delegation_session_id`.

The initiating token and caller JWT-SVID are not retained as session metadata. Caller headers and request JSON cannot set or replace `root_subject`.

## Acquiring a Target Credential

The Orchestrator sends a downstream request with a fresh JWT-SVID, workflow ID, delegation session ID, and optional local scope. Praxis validates the caller and checks session status, expiration if set, workflow match, SPIFFE ownership, target allowlisting, and scope policy.

The manager loads the renewable secret and uses the OAuth refresh-token grant to obtain a fresh base access token. It then exchanges that token for the configured target audience. Each ACQUIRE performs both operations. The manager stores a rotated renewable credential and updates the session reference before it completes the request.

Praxis rejects empty, malformed, non-Bearer, zero-lifetime, and over-limit execution credentials. It replaces the caller's Authorization header with a sensitive target Bearer header, removes internal workflow headers before forwarding, and removes an upstream Authorization response header.

Praxis scopes are local policy values. RHBK roles, client scopes, audience mappers, and claims must separately grant the target permissions that the Agent enforces. The adapter does not send Praxis scopes as OAuth `scope` parameters.

## Revoking a Session

The session owner sends `POST /_praxis/delegations/revoke` with a fresh JWT-SVID, workflow ID, and session ID. Praxis verifies the owner and workflow, marks the session revoked, and deletes the renewable secret. Later ACQUIRE requests fail closed.

REVOKE does not call the RHBK revocation endpoint. Target access tokens that RHBK already issued remain valid until expiry. Requests admitted before revocation can already be in flight.

## Authorization Server Integration

`AuthorizationServer` defines establish, refresh, and target-acquisition operations. `RhbkAuthorizationServer` implements those operations with standard OAuth introspection, refresh-token, and token-exchange requests.

RHBK endpoints use HTTPS. Each request has a configurable deadline and a 16 KiB response-body limit. Token responses reject unknown fields and require valid Bearer credentials. The deadline applies to each request in an operation.

The extension uses either a named requester client-secret environment variable or SPIFFE JWT-SVID assertions for Keycloak Federated Client Authentication. In assertion mode, the adapter omits `client_id` and RHBK resolves the requester from the assertion subject.

## Operational Requirements

Configure RHBK for introspection, refresh-token use, Standard Token Exchange, continuation and target audiences, and target permissions. If RHBK rejects a refresh or the renewable credential expires, ACQUIRE fails closed. The workflow owner must establish a new authorized session through the deployment's reauthorization process.

Use durable session and credential stores for production sessions. Coordinate refresh-token rotation across the topology. Keep the default in-memory mode for isolated integration runs.

## Validation

Lifecycle tests use a fake authorization server and verify continuation after the initiating token is discarded, refresh rotation, policy denial, store failures, and revocation. The HTTP pipeline tests verify the lifecycle, credential injection, header stripping, and revocation without additional pipeline extensions, and reject unauthenticated requests. The OpenShift integration test exercises SPIFFE validation, RHBK exchange and refresh, target credential injection, and revocation.

## Policy Engine Delegation

[PPE Delegation and Workflow Sessions](docs/architecture/ppe-delegation.md) compares token exchange, scope handling, and the renewable-session boundary. PPE is an optional policy integration candidate, not a required session service.
