# Policy Engine Delegation and Workflow Sessions

Praxis Policy Engine (PPE) provides policy-controlled downstream token acquisition. Workflow Delegation adds renewable authorization state that survives the initiating access token. These capabilities address different parts of a request's authorization lifecycle.

This comparison covers the [PPE 0.4.0 delegation guide](https://praxis.fast/policy/v0.4.0/apl/delegation/) and its [pinned OAuth delegator implementation](https://github.com/praxis-proxy/policy/blob/fb94b2b81e5909b72949323921625de7ba7ce328/crates/builtins/src/plugins/delegator_oauth/delegator.rs). It does not establish compatibility with the PPE version bundled in another Praxis release.

## Capability Comparison

| Capability | PPE OAuth Delegator | Workflow Delegation |
| --- | --- | --- |
| Policy before credential acquisition | APL authorization gates | Session owner, workflow, target, and scope checks |
| Target token acquisition | Token exchange; client credentials for the enforcement point's own identity | Refresh renewable authorization, then exchange for the target audience |
| Outbound credentials | Plugin records a downstream credential for forwarding | Filter injects the target Bearer token |
| Scope handling | Sends requested permissions as OAuth scopes and exposes granted permissions | Enforces a local scope ceiling; the RHBK adapter does not send those values as OAuth scopes |
| Token reuse | Caches issued access tokens with identity and target separation | Refreshes and exchanges on each ACQUIRE |
| Renewable workflow session | Not implemented by the inspected OAuth delegator | INITIATE, server-side renewable-secret reference, ACQUIRE, and REVOKE |
| Initiating-token independence | Token exchange alone does not establish a renewable workflow lifecycle | Later ACQUIRE uses the session's renewable credential |

## Applicable Policy Concepts

PPE can authorize an operation before requesting a credential and check the permissions actually granted afterward. That is useful for a future policy integration around session operations and target acquisition. A deployment must explicitly map local workflow permissions to authorization-server scopes before treating them as equivalent.

PPE distinguishes the token subject from an optional acting workload and records delegation attribution. Its documentation warns that Keycloak Standard Token Exchange v2 does not produce actor lineage from `actor_token`. Sending an actor parameter therefore does not demonstrate that the issued token contains an authenticated actor chain. The current workflow extension does not claim actor propagation.

## Renewable Authorization Boundary

The inspected plugin implements token exchange and client credentials, with caching of issued access tokens. It does not implement the refresh-token grant or persist a renewable credential as a Workflow Delegation Session. A configurable subject-token type does not by itself provide that lifecycle.

Using the enforcement point's client credentials represents that application's authority. It does not preserve the original user's renewable authorization and cannot substitute for the root-subject invariant of this extension.

The suitable integration boundary is policy evaluation before a manager operation, with optional validation of granted target permissions. `DelegationManager` continues to own session state, renewable secrets, refresh rotation, and revocation. Each outbound operation should have one credential-acquisition path to avoid competing exchanges and Authorization headers.

PPE is not a required dependency of the extension. A direct integration requires a separate design and tests for policy inputs, identity binding, scope mapping, error handling, and credential ownership.
