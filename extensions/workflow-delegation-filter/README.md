# Praxis Workflow Delegation Extension

Praxis Workflow Delegation manages long-running workflow authorization inside a Praxis host. It provides INITIATE, RECOVER, ACQUIRE, and REVOKE, applies target and scope policy, and injects short-lived credentials for downstream Agents. Red Hat build of Keycloak (RHBK) remains the OAuth authorization server and token issuer.

## Integrating the Filter

The crate exports the `workflow_delegation` HTTP filter and declares Praxis's external-filter registration metadata. The standard Praxis server discovers it when the crate is a direct server dependency. The filter owns its authorization-server HTTP client.

Refer to [Integration Details](../../integration/README.md) for registration, package alignment, build commands, and version requirements.

Place the router before `workflow_delegation` and load balancing after it. The router selects the target cluster; the delegation filter checks its policy before forwarding. Route the INITIATE, RECOVER, and REVOKE paths through the same filter chain.

## Identity and Trust

`root_subject` identifies the OAuth subject whose authorization starts the workflow. Praxis obtains this value from RHBK introspection during INITIATE and stores it in session metadata.

Praxis authenticates lifecycle callers through PPE's header-phase API-key identity policy. The filter consumes PPE's `AuthenticatedIdentity` and uses its namespace and subject as the stable principal. Configure distinct API and Worker identities: the API principal initiates, recovers, and compensates a submission, while the Worker principal acquires target credentials and performs terminal revocation. A workflow ID or delegation session reference selects a session but does not authorize access.

Praxis still uses the SPIFFE Workload API to obtain target-audience JWT-SVIDs for downstream Agents. For a CSI-mounted socket, configure `SPIFFE_ENDPOINT_SOCKET` with the socket path exposed to the container. Configure transport TLS separately. The delegation lifecycle uses PPE identities, not mTLS certificate metadata or `peer_identity_trust`.

The chart has two mutually exclusive inbound profiles. `mas.delegation.enabled` places PPE's API-key identity policy before the filter and enables operation-specific lifecycle authorization. `mas.enableSpiffe` enables optional caller JWT-SVID validation for the MAS Worker proxy compatibility path. That SVID proves caller identity but grants no INITIATE, RECOVER, ACQUIRE, or REVOKE permission: a routed request without workflow/session context returns 400, and a complete request is denied with 403. Do not enable both profiles at once.

The session records the initiating API principal and separately authorizes configured executor and revoker principals. The `delegation_session_id` is an opaque lookup reference. The session ID and `workflow_id` do not authenticate callers.

## Credential Roles

| Credential | Purpose | Handling |
| --- | --- | --- |
| MAS API or Worker API key | Authenticates a lifecycle caller to Praxis | Validated and mapped to a PPE `AuthenticatedIdentity` before the delegation filter |
| Optional caller JWT-SVID | Authenticates the MAS Worker proxy compatibility request | Validated for the configured audience; does not grant delegation lifecycle permission |
| Praxis JWT-SVID | Authenticates Praxis to the target Agent | Fetched for the configured target audience and sent in `x-spiffe-jwt-svid` |
| Initiating access token | Establishes workflow authorization during INITIATE | Used only during INITIATE |
| Renewable credential | Continues authorization after the initiating token expires | Stored through `CredentialStore` and never returned by the lifecycle API |
| Execution access token | Authorizes one downstream Agent request | Short-lived, target-specific, and injected by Praxis |

## Initiating a Session

Send `POST /_praxis/delegations/initiate` with the MAS API key, the initiating OAuth access token in `x-workflow-subject-token`, and the workflow, target, and scope context:

```http
Authorization: Bearer <mas-api-key>
x-workflow-subject-token: <initiating-access-token>
x-workflow-id: W123
x-workflow-targets: agent-c
x-workflow-scope: agent.invoke
```

PPE validates the API key and publishes the configured MAS API principal as `AuthenticatedIdentity`. Praxis introspects the initiating token through RHBK and records its trusted subject. It then uses standard OAuth token exchange to establish renewable authorization. The manager stores the renewable secret separately from session metadata and returns only `delegation_session_id`.

## Recovering an INITIATE Reference

Send `POST /_praxis/delegations/recover` with the MAS API key, `x-workflow-id`, `x-workflow-targets`, and `x-workflow-scope`. Do not send the initiating access token or a session reference.

Praxis returns the existing opaque reference only when the active session matches the original API principal, Workflow ID, targets, and scopes. Recovery does not change the stored OAuth subject, create or refresh a grant, acquire a target token, or update session state. Praxis returns the response with `Cache-Control: no-store`.

## Acquiring a Target Credential

ACQUIRE occurs as part of a routed downstream request. MAS sends its Worker API key, `x-workflow-id`, and `x-workflow-delegation-session`. Praxis checks the active session, Worker principal, workflow match, target allowlist, and scope ceiling.

The manager refreshes the renewable authorization, exchanges the resulting access token for the configured target audience, and enforces `max_token_lifetime_seconds`. Praxis replaces the Worker's `Authorization` header with the short-lived OAuth Bearer token and adds a target-audience SPIFFE JWT-SVID in `x-spiffe-jwt-svid`. The Agent validates the JWT-SVID through its local Workload API and checks that it identifies the expected Praxis workload. It validates the OAuth token separately for issuer, target audience, and scope. Praxis removes internal workflow, session, target, scope, and subject-token headers before forwarding. It also removes the downstream `Authorization` and `x-spiffe-jwt-svid` response headers before returning the response to MAS.

Set `workload_jwt_svid_audience` for each target. When omitted, the filter uses the target cluster name. The target Agent must validate the JWT-SVID for the same audience.

Every ACQUIRE performs a refresh and target exchange. If RHBK rotates the renewable credential, Praxis stores the replacement and updates the session reference before it completes the operation. A manager-local mutex serializes lifecycle operations within that manager instance.

Praxis scope values are local policy checks. Configure RHBK roles, client scopes, audience mappers, and claims separately to grant the Agent permissions that it enforces.

## Revoking a Session

Send `POST /_praxis/delegations/revoke` with an authorized API or Worker key, `x-workflow-id`, and `x-workflow-delegation-session`. Praxis verifies the configured revoker principal, marks the session revoked, and deletes its renewable credential. Authorized repeated REVOKE requests retry deletion. Later ACQUIRE requests fail closed.

REVOKE does not revoke target access tokens that RHBK already issued. Those tokens remain valid until their expiry.

## Configuring RHBK

Configure absolute HTTPS token and introspection endpoints, a requester client, a continuation audience that matches the requester client ID, and target audiences. Select exactly one requester authentication method:

- Set `requester_client_secret_env` to the name of an environment variable that contains the client secret.
- Set `requester_client_assertion_audience` to the RHBK issuer audience and configure Keycloak Federated Client Authentication for the Praxis SPIFFE identity.

RHBK must permit introspection, refresh-token use, and Standard Token Exchange for the requester. It must issue the audiences and target permissions required by the Agents. Praxis does not send its logical scope values as OAuth `scope` parameters.

## Production Storage and Coordination

Production hosts must provide durable `DelegationStore` and `CredentialStore` implementations through `DelegationManager`. Protect renewable credentials with the deployment's secret-storage controls. The included YAML factory uses in-memory stores for integration validation. This mode requires `test_only_in_memory_storage: true` and loses state after restart or pipeline reload.

The manager's mutex serializes operations within one instance. A deployment with multiple manager instances must route each session to one active instance or provide equivalent refresh-token coordination. The store interfaces do not provide distributed locking, high availability, transactions, or secret encryption.

RHBK controls renewable credential lifetime. If RHBK rejects a refresh, ACQUIRE fails closed. The extension does not proactively renew credentials or reauthenticate users. Define a workflow restart or reauthorization path for expired renewable credentials.

## Request Errors and Integration Tests

Malformed lifecycle context returns 400. Missing or invalid API keys return 401. Session and principal-policy denials return 403. Workload API, RHBK, and storage failures return 503.

The lifecycle tests use a fake authorization server and in-memory stores. The PPE authentication test runs the chart's API-key policy through the real Praxis filter chain. The live Workload API test for downstream JWT-SVID issuance is ignored unless explicitly enabled. Refer to the [OpenShift demo guide](../../demo/openshift/README.md) for its environment requirements.
