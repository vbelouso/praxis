# Praxis Workflow Delegation Extension

Praxis Workflow Delegation manages long-running workflow authorization inside a Praxis host. It provides INITIATE, ACQUIRE, and REVOKE, applies target and scope policy, and injects short-lived credentials for downstream Agents. Red Hat build of Keycloak (RHBK) remains the OAuth authorization server and token issuer.

## Integrating the Filter

The crate exports the `workflow_delegation` HTTP filter and uses Praxis's external-filter registration metadata. A host can register the filter and provide Praxis's shared HTTP client through the public `ServerComposition` pipeline extension API.

The supplied `praxis-workflow-host` demonstrates the registration and transport hook. Refer to [Integration Details](../../integration/README.md) for customer-host integration and version requirements.

Place the router before `workflow_delegation` and load balancing after it. The router selects the target cluster; the delegation filter checks its policy before forwarding. Route the INITIATE and REVOKE paths through the same filter chain.

## Identity and Trust

`root_subject` identifies the OAuth subject whose authorization starts the workflow. Praxis obtains this value from RHBK introspection during INITIATE and stores it in session metadata.

Praxis authenticates each caller with a short-lived SPIFFE JWT-SVID in the `Authorization: Bearer` header. The filter validates the token through the local SPIFFE Workload API for the configured `workload_auth.jwt_svid_audience`. The resulting SPIFFE ID is the stable caller identity.

The Praxis workload must access the SPIFFE Workload API socket. For a CSI-mounted socket, configure `SPIFFE_ENDPOINT_SOCKET` with the socket path exposed to the container. Configure transport TLS separately. The extension uses JWT-SVID identity for workflow authorization and does not authorize the caller from mTLS certificate metadata or `peer_identity_trust`.

The session binds to the SPIFFE ID that INITIATE authenticated. Later requests can use a renewed JWT-SVID for that same SPIFFE ID. The `delegation_session_id` is an opaque lookup reference. The session ID and `workflow_id` do not authenticate callers.

## Credential Roles

| Credential | Purpose | Handling |
| --- | --- | --- |
| Caller JWT-SVID | Authenticates the calling workload to Praxis | Validated through the Workload API and never sent to an Agent |
| Initiating access token | Establishes workflow authorization during INITIATE | Used only during INITIATE |
| Renewable credential | Continues authorization after the initiating token expires | Stored through `CredentialStore` and never returned by the lifecycle API |
| Execution access token | Authorizes one downstream Agent request | Short-lived, target-specific, and injected by Praxis |

## Initiating a Session

Send `POST /_praxis/delegations/initiate` with a caller JWT-SVID, the initiating OAuth access token in `x-workflow-subject-token`, and the workflow, target, and scope context:

```http
Authorization: Bearer <caller-JWT-SVID>
x-workflow-subject-token: <initiating-access-token>
x-workflow-id: W123
x-workflow-targets: agent-c
x-workflow-scope: agent.invoke
```

Praxis validates the workload identity, introspects the initiating token through RHBK, and records its trusted subject. It then uses standard OAuth token exchange to establish renewable authorization. The manager stores the renewable secret separately from session metadata and returns only `delegation_session_id`.

## Acquiring a Target Credential

ACQUIRE occurs as part of a routed downstream request. The Orchestrator sends a fresh caller JWT-SVID, `x-workflow-id`, and `x-workflow-delegation-session`. Praxis checks the active session, workflow match, bound SPIFFE ID, target allowlist, and scope ceiling.

The manager refreshes the renewable authorization, exchanges the resulting access token for the configured target audience, and enforces `max_token_lifetime_seconds`. Praxis replaces the caller's Authorization header with a sensitive Bearer header for the Agent. It removes the internal workflow, session, target, scope, and subject-token headers before forwarding.

Every ACQUIRE performs a refresh and target exchange. If RHBK rotates the renewable credential, Praxis stores the replacement and updates the session reference before it completes the operation. A manager-local mutex serializes lifecycle operations within that manager instance.

Praxis scope values are local policy checks. Configure RHBK roles, client scopes, audience mappers, and claims separately to grant the Agent permissions that it enforces.

## Revoking a Session

Send `POST /_praxis/delegations/revoke` with a fresh caller JWT-SVID, `x-workflow-id`, and `x-workflow-delegation-session`. Praxis verifies the session owner, marks the session revoked, and deletes its renewable credential. Later ACQUIRE requests fail closed.

REVOKE does not revoke target access tokens that RHBK already issued. Those tokens remain valid until their expiry.

## Configuring RHBK

Configure absolute HTTPS token and introspection endpoints, a requester client, a continuation audience that matches the requester client ID, and target audiences. Select exactly one requester authentication method:

- Set `requester_client_secret_env` to the name of an environment variable that contains the client secret.
- Set `requester_client_assertion_audience` to the RHBK issuer audience and configure Keycloak Federated Client Authentication for the Praxis SPIFFE identity.

RHBK must permit introspection, refresh-token use, and Standard Token Exchange for the requester. It must issue the audiences and target permissions required by the Agents. Praxis does not send its logical scope values as OAuth `scope` parameters.

## Production Storage and Coordination

Production hosts must provide durable `DelegationStore` and `CredentialStore` implementations through `DelegationManager`. Protect renewable credentials with the deployment's secret-storage controls. The included YAML factory and example host use in-memory stores for integration validation. This mode requires `test_only_in_memory_storage: true` and loses state after restart or pipeline reload.

The manager's mutex serializes operations within one instance. A deployment with multiple manager instances must route each session to one active instance or provide equivalent refresh-token coordination. The store interfaces do not provide distributed locking, high availability, transactions, or secret encryption.

RHBK controls renewable credential lifetime. If RHBK rejects a refresh, ACQUIRE fails closed. The extension does not proactively renew credentials or reauthenticate users. Define a workflow restart or reauthorization path for expired renewable credentials.

## Request Errors and Integration Tests

Malformed lifecycle context returns 400. Missing or invalid caller JWT-SVIDs return 401. Session and policy denials return 403. Workload API, RHBK, and storage failures return 503.

The lifecycle tests use a fake authorization server and in-memory stores. The OpenShift integration test exercises SPIFFE validation, RHBK exchange and refresh, target credential injection, and revocation. Refer to the [integration test guide](tests/e2e/openshift/README.md) for its environment requirements.
