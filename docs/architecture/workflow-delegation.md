# Workflow Delegation Architecture

Praxis manages Workflow Delegation Sessions above standard OAuth operations. It owns INITIATE, ACQUIRE, REVOKE, session policy, renewal, and downstream credential injection. RHBK remains the authorization server and token issuer.

## Runtime Components

```text
Orchestrator
    | workflow request and caller JWT-SVID
    v
Praxis workflow_delegation filter
    | DelegationManager
    +--> DelegationStore: session metadata
    +--> CredentialStore: renewable credential
    +--> AuthorizationServer: RHBK adapter
    +--> downstream request with short-lived target credential
```

The filter runs after routing and before load balancing. Routing selects a cluster; the filter checks session and target policy; load balancing selects the endpoint. INITIATE and REVOKE return local responses. Other requests trigger ACQUIRE.

The standard Praxis server discovers the filter at build time through its external-filter metadata. The filter owns a reusable, bounded authorization-server HTTP client and requires no transport registration hook.

## Identity and Credentials

| Value | Meaning |
| --- | --- |
| `root_subject` | Immutable OAuth subject from RHBK introspection during INITIATE |
| `authenticated_workload` | Immediate caller identity validated through the SPIFFE Workload API |
| `bound_spiffe_id` | Stable workload identity allowed to operate the session |
| `workflow_id` | Correlation value checked against stored session metadata |
| `delegation_session_id` | Opaque session lookup reference that does not authenticate the caller |

The caller JWT-SVID authenticates the workload to Praxis. Token_A supplies the OAuth authorization at INITIATE. The renewable credential stays in server-side credential storage. Each downstream Agent receives a short-lived target token.

Praxis validates JWT-SVIDs for the configured audience through the local SPIFFE Workload API. Transport TLS is separate from workload authorization. The extension does not derive identity from client certificate metadata or `peer_identity_trust`.

## Session and Secret Storage

`DelegationSession` stores the workflow, root subject, caller SPIFFE ID, status, target and scope policy, timestamps, and a `SecretRef`. `CredentialStore` holds the renewable credential separately from session metadata.

The extension exposes `DelegationStore` and `CredentialStore` interfaces. Production hosts provide durable implementations and apply their secret-protection and access-control policies. The included YAML factory uses in-memory implementations for integration validation. Set `test_only_in_memory_storage: true` only when running that validation mode; its state disappears after process restart or pipeline reload.

A manager instance serializes refresh and revoke operations with an in-process mutex. This protects rotating credentials within that manager. A multi-manager deployment must route each session to one active manager or add coordination that serializes rotation across managers. The storage interfaces do not provide transactions, distributed locks, high availability, or encryption by themselves.

## Initiating a Session

The caller sends `POST /_praxis/delegations/initiate` with a JWT-SVID in `Authorization`, Token_A in `x-workflow-subject-token`, and workflow, target, and scope context.

Praxis validates the workload JWT-SVID, introspects Token_A through RHBK, and stores the non-empty RHBK subject as immutable `root_subject`. The RHBK adapter uses standard token exchange to establish renewable authorization. Praxis stores the renewable secret through `CredentialStore` and stores only its reference in session metadata. The response contains the opaque `delegation_session_id`.

The initiating access token is used only during INITIATE. The workflow ID and session ID bind request state but do not prove authority.

## Acquiring a Target Credential

A downstream request includes a fresh caller JWT-SVID, workflow ID, and delegation session ID. The router selects a configured target. Praxis checks the active session, workflow match, SPIFFE owner, target allowlist, and scope ceiling.

The manager uses the renewable credential to refresh a base access token, then exchanges it for the target audience. The manager performs these operations for each ACQUIRE and updates the stored secret reference when RHBK rotates the renewable credential. Praxis enforces the configured maximum token lifetime, replaces the caller Authorization header with the target Bearer token, and strips internal workflow headers.

Praxis scope values are local policy. RHBK roles, client scopes, audience mappers, and claims must separately grant the permissions that the target Agent enforces.

## Revoking a Session

The owner sends `POST /_praxis/delegations/revoke` with a fresh JWT-SVID, workflow ID, and session ID. Praxis marks the session revoked and deletes the renewable secret. Later ACQUIRE requests fail closed. REVOKE does not revoke target access tokens that RHBK already issued; those credentials expire according to their token lifetime.

## Production Deployment Requirements

Configure RHBK to support the required introspection, refresh-token, and token-exchange operations. Keep RHBK URLs on HTTPS. Set bounded request deadlines and token lifetimes. Use a durable session store and a protected credential store for production sessions.

The authorization server controls renewable credential lifetime and policy. If RHBK rejects a refresh, ACQUIRE fails closed. The extension does not perform proactive renewal or reauthentication. A deployment must define how a workflow starts a new authorized session after its renewable credential expires.

The manager mutex coordinates one manager instance. Deployments with more than one manager must provide session affinity or equivalent shared coordination for rotating refresh credentials. Existing target tokens can remain valid until expiry after session revocation.

## Integration Validation

The repository includes lifecycle tests and an OpenShift integration test that exercises INITIATE, Token_A expiry, ACQUIRE for a later Agent, root-subject continuity, and REVOKE. The test stores use in-memory implementations; production deployment requires durable stores and topology-specific coordination.
