// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! End-to-end manager lifecycle coverage with a replaceable authorization server.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use praxis_core::subrequest::{SubRequestClient, SubRequestConnector};
use praxis_workflow_delegation_filter::{
    AcquireRequest, AuthenticatedWorkload, AuthorizationError, AuthorizationServer, CredentialStore, DelegationError,
    DelegationManager, DelegationSession, DelegationSessionId, DelegationStatus, DelegationStore,
    EstablishDelegationRequest, ExecutionCredential, InMemoryCredentialStore, InMemoryDelegationStore, RefreshRequest,
    RenewableAuthorization, RenewedAuthorization, RevokeRequest, Secret, SecretRef, StoreError,
    TargetCredentialRequest, TargetPolicy,
};
use secrecy::{ExposeSecret as _, SecretString};

#[expect(clippy::allow_attributes, reason = "integration-test lint relaxations")]
#[allow(
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    reason = "integration tests assert multi-step lifecycle behavior"
)]
#[cfg(test)]
mod tests {
    use super::*;

    /// Test OAuth adapter that accepts `Token_A` only during INITIATE.
    struct WorkflowAuthorizationServer {
        initiate_calls: AtomicUsize,
        refresh_calls: AtomicUsize,
        target_exchange_calls: AtomicUsize,
        refresh_failure: AtomicBool,
        excessive_lifetime: AtomicBool,
        rotate_refresh_token: AtomicBool,
    }

    impl WorkflowAuthorizationServer {
        /// Create an adapter with no prior exchanges.
        fn new() -> Self {
            Self {
                initiate_calls: AtomicUsize::new(0),
                refresh_calls: AtomicUsize::new(0),
                target_exchange_calls: AtomicUsize::new(0),
                refresh_failure: AtomicBool::new(false),
                excessive_lifetime: AtomicBool::new(false),
                rotate_refresh_token: AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl AuthorizationServer for WorkflowAuthorizationServer {
        async fn establish_delegation(
            &self,
            _client: &SubRequestClient,
            request: EstablishDelegationRequest,
        ) -> Result<RenewableAuthorization, AuthorizationError> {
            assert_eq!(
                request.initiating_access_token.expose_secret(),
                "Token_A",
                "INITIATE must receive Token_A"
            );
            assert_eq!(
                request.continuation_audience, "workflow-runtime",
                "INITIATE must use the configured continuation audience"
            );
            self.initiate_calls.fetch_add(1, Ordering::SeqCst);
            Ok(RenewableAuthorization {
                root_subject: "root-user-123".to_owned(),
                renewable_credential: SecretString::new("renewable-session-secret".into()),
            })
        }

        async fn refresh(
            &self,
            _client: &SubRequestClient,
            request: RefreshRequest,
        ) -> Result<RenewedAuthorization, AuthorizationError> {
            let refresh_number = self.refresh_calls.fetch_add(1, Ordering::SeqCst);
            let expected_credential = if self.rotate_refresh_token.load(Ordering::SeqCst) && refresh_number > 0 {
                "rotated-renewable-secret-2"
            } else {
                "renewable-session-secret"
            };
            assert_eq!(request.renewable_credential.expose_secret(), expected_credential);
            if self.refresh_failure.load(Ordering::SeqCst) {
                return Err(AuthorizationError::Operation);
            }
            Ok(RenewedAuthorization {
                access_token: SecretString::new("fresh-base-access-token".into()),
                renewable_credential: (self.rotate_refresh_token.load(Ordering::SeqCst) && refresh_number == 0)
                    .then(|| SecretString::new("rotated-renewable-secret-2".into()))
                    .or_else(|| {
                        (self.rotate_refresh_token.load(Ordering::SeqCst) && refresh_number == 1)
                            .then(|| SecretString::new("rotated-renewable-secret-3".into()))
                    }),
            })
        }

        async fn acquire_for_target(
            &self,
            _client: &SubRequestClient,
            request: TargetCredentialRequest,
        ) -> Result<ExecutionCredential, AuthorizationError> {
            self.target_exchange_calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                request.base_access_token.expose_secret(),
                "fresh-base-access-token",
                "target exchange must use the refreshed access token"
            );
            assert_eq!(
                request.audience, "agent-c",
                "target exchange must use the target audience"
            );
            Ok(ExecutionCredential {
                access_token: SecretString::new("short-lived-agent-credential".into()),
                expires_in_seconds: if self.excessive_lifetime.load(Ordering::SeqCst) {
                    301
                } else {
                    45
                },
            })
        }
    }

    /// Build a manager with the test-only stores and one authorized target.
    fn test_manager(
        authorization_server: Arc<WorkflowAuthorizationServer>,
    ) -> (
        DelegationManager,
        Arc<InMemoryDelegationStore>,
        Arc<InMemoryCredentialStore>,
    ) {
        let sessions = Arc::new(InMemoryDelegationStore::new());
        let credentials = Arc::new(InMemoryCredentialStore::new());
        let session_store: Arc<dyn DelegationStore> = Arc::<InMemoryDelegationStore>::clone(&sessions);
        let credential_store: Arc<dyn CredentialStore> = Arc::<InMemoryCredentialStore>::clone(&credentials);
        let targets = HashMap::from([
            (
                "agent-c".to_owned(),
                TargetPolicy {
                    audience: "agent-c".to_owned(),
                    default_scopes: vec!["agent.invoke".to_owned()],
                    allowed_scopes: vec!["agent.invoke".to_owned(), "diagnostics.read".to_owned()],
                },
            ),
            (
                "agent-b".to_owned(),
                TargetPolicy {
                    audience: "agent-b".to_owned(),
                    default_scopes: vec!["diagnostics.read".to_owned()],
                    allowed_scopes: vec!["diagnostics.read".to_owned()],
                },
            ),
        ]);
        let manager = DelegationManager::new(session_store, credential_store, authorization_server, targets, 300);
        (manager, sessions, credentials)
    }

    /// Build a request client for manager tests without sending network traffic.
    fn request_client() -> SubRequestClient {
        praxis_tls::provider::install();
        SubRequestClient::new(SubRequestConnector::new(1, None))
    }

    /// Construct a test identity that stands for a Workload API-validated JWT-SVID.
    fn workload(spiffe_id: &str) -> AuthenticatedWorkload {
        let spiffe_id = spiffe::SpiffeId::new(spiffe_id).expect("test SPIFFE ID is valid");
        AuthenticatedWorkload::new(spiffe_id)
    }

    /// Credential store that fails writes for error-path coverage.
    struct FailingCredentialStore;

    #[async_trait]
    impl CredentialStore for FailingCredentialStore {
        async fn put(&self, _credential: Secret) -> Result<SecretRef, StoreError> {
            Err(StoreError::Operation)
        }

        async fn get(&self, _reference: &SecretRef) -> Result<Secret, StoreError> {
            Err(StoreError::Operation)
        }

        async fn delete(&self, _reference: &SecretRef) -> Result<(), StoreError> {
            Ok(())
        }
    }

    /// Session store that fails writes for error-path coverage.
    struct FailingDelegationStore;

    #[async_trait]
    impl DelegationStore for FailingDelegationStore {
        async fn create(&self, _session: &DelegationSession) -> Result<(), StoreError> {
            Err(StoreError::Operation)
        }

        async fn get(&self, _id: &DelegationSessionId) -> Result<Option<DelegationSession>, StoreError> {
            Ok(None)
        }

        async fn update(&self, _session: &DelegationSession) -> Result<(), StoreError> {
            Err(StoreError::Operation)
        }

        async fn delete(&self, _id: &DelegationSessionId) -> Result<(), StoreError> {
            Ok(())
        }
    }

    /// Prove a workflow continues after its initiating access token is discarded.
    #[tokio::test]
    async fn long_running_workflow_uses_renewable_session_then_revokes() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, sessions, credentials) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let initiated = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("valid initiation should create a session");
        let session_id = initiated.delegation_session_id;
        let session = sessions
            .get(&session_id)
            .await
            .expect("session store should read")
            .expect("session should be stored");
        assert_eq!(session.status, DelegationStatus::Active);
        assert_eq!(session.root_subject, "root-user-123");
        assert_eq!(session.bound_spiffe_id, "spiffe://example.org/orchestrator");
        assert_eq!(
            credentials
                .get(&session.renewable_credential_ref)
                .await
                .expect("credential store should read")
                .expose_secret(),
            "renewable-session-secret"
        );

        // Token_A and the initiating JWT-SVID are dropped. A newly validated
        // JWT-SVID for the same SPIFFE ID is represented by a fresh workload value.
        let execution = manager
            .acquire(
                &client,
                AcquireRequest {
                    delegation_session_id: session_id.clone(),
                    workflow_id: "W123".to_owned(),
                    target: "agent-c".to_owned(),
                    requested_scopes: vec!["agent.invoke".to_owned()],
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                },
            )
            .await
            .expect("renewable session should continue the workflow");
        assert_eq!(execution.expires_in_seconds, 45);
        let authorization = execution
            .authorization_header()
            .expect("execution token should form an Authorization header");
        assert!(authorization.is_sensitive());
        assert_eq!(
            authorization.to_str().expect("header should be valid"),
            "Bearer short-lived-agent-credential"
        );
        assert_eq!(auth.initiate_calls.load(Ordering::SeqCst), 1);
        assert_eq!(auth.refresh_calls.load(Ordering::SeqCst), 1);
        assert_eq!(auth.target_exchange_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            sessions
                .get(&session_id)
                .await
                .expect("session store should read")
                .expect("session should remain stored")
                .root_subject,
            "root-user-123"
        );

        manager
            .revoke(RevokeRequest {
                delegation_session_id: session_id.clone(),
                workflow_id: "W123".to_owned(),
                authenticated_workload: workload("spiffe://example.org/orchestrator"),
            })
            .await
            .expect("session should be revoked");
        let revoked = sessions
            .get(&session_id)
            .await
            .expect("session store should read")
            .expect("revoked session remains as a denial tombstone");
        assert_eq!(revoked.status, DelegationStatus::Revoked);
        assert!(matches!(
            credentials.get(&revoked.renewable_credential_ref).await,
            Err(StoreError::Operation)
        ));
        assert!(matches!(
            manager
                .acquire(
                    &client,
                    AcquireRequest {
                        delegation_session_id: session_id,
                        workflow_id: "W123".to_owned(),
                        target: "agent-c".to_owned(),
                        requested_scopes: vec!["agent.invoke".to_owned()],
                        authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    },
                )
                .await,
            Err(DelegationError::Denied)
        ));
        assert_eq!(auth.refresh_calls.load(Ordering::SeqCst), 1);
    }

    /// Refresh-token rotation remains ordered when multiple ACQUIRE calls race.
    #[tokio::test]
    async fn concurrent_acquire_serializes_refresh_token_rotation() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        auth.rotate_refresh_token.store(true, Ordering::SeqCst);
        let (manager, sessions, credentials) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let session_id = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("valid initiation should create a session")
            .delegation_session_id;
        let initial_ref = sessions
            .get(&session_id)
            .await
            .expect("session store should read")
            .expect("session should be stored")
            .renewable_credential_ref;
        let request = || AcquireRequest {
            delegation_session_id: session_id.clone(),
            workflow_id: "W123".to_owned(),
            target: "agent-c".to_owned(),
            requested_scopes: vec!["agent.invoke".to_owned()],
            authenticated_workload: workload("spiffe://example.org/orchestrator"),
        };

        let (first, second) = tokio::join!(manager.acquire(&client, request()), manager.acquire(&client, request()));
        first.expect("first acquire should complete after refresh rotation");
        second.expect("second acquire should use the rotated refresh token");
        assert_eq!(auth.refresh_calls.load(Ordering::SeqCst), 2);
        assert_eq!(auth.target_exchange_calls.load(Ordering::SeqCst), 2);
        credentials
            .get(&initial_ref)
            .await
            .expect_err("previous refresh credential should be deleted after rotation");

        let stored_session = sessions
            .get(&session_id)
            .await
            .expect("session store should read")
            .expect("session should remain stored");
        assert_eq!(stored_session.root_subject, "root-user-123");
        assert_eq!(
            credentials
                .get(&stored_session.renewable_credential_ref)
                .await
                .expect("current rotated credential should remain stored")
                .expose_secret(),
            "rotated-renewable-secret-3"
        );
    }

    /// Reject unknown, mismatched, caller-bound, target, and scope violations.
    #[tokio::test]
    async fn acquire_denies_unknown_mismatched_spiffe_target_and_scope() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _sessions, _credentials) = test_manager(auth);
        let client = request_client();
        let denied_initiation = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.admin".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await;
        assert!(matches!(denied_initiation, Err(DelegationError::Denied)));
        let session_id = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("valid initiation should create a session")
            .delegation_session_id;
        let base = AcquireRequest {
            delegation_session_id: session_id.clone(),
            workflow_id: "W123".to_owned(),
            target: "agent-c".to_owned(),
            requested_scopes: vec!["agent.invoke".to_owned()],
            authenticated_workload: workload("spiffe://example.org/orchestrator"),
        };
        let mut unknown = base_for_unknown(&base);
        unknown.delegation_session_id = DelegationSessionId::new("unknown-session".to_owned());
        assert!(matches!(
            manager.acquire(&client, unknown).await,
            Err(DelegationError::Denied)
        ));
        let mut workflow_mismatch = base_for_unknown(&base);
        workflow_mismatch.workflow_id = "W999".to_owned();
        assert!(matches!(
            manager.acquire(&client, workflow_mismatch).await,
            Err(DelegationError::Denied)
        ));
        let mut spiffe_mismatch = base_for_unknown(&base);
        spiffe_mismatch.authenticated_workload = workload("spiffe://example.org/other-agent");
        assert!(matches!(
            manager.acquire(&client, spiffe_mismatch).await,
            Err(DelegationError::Denied)
        ));
        let mut target_mismatch = base_for_unknown(&base);
        target_mismatch.target = "agent-admin".to_owned();
        assert!(matches!(
            manager.acquire(&client, target_mismatch).await,
            Err(DelegationError::Denied)
        ));
        let mut scope_mismatch = base;
        // This scope is allowed for the target but was not included in this
        // session's INITIATE authorization ceiling.
        scope_mismatch.requested_scopes = vec!["diagnostics.read".to_owned()];
        assert!(matches!(
            manager.acquire(&client, scope_mismatch).await,
            Err(DelegationError::Denied)
        ));
        assert_eq!(session_id.as_str().len(), 64);
    }

    /// A session ceiling may include another target's scopes, not this target's.
    #[tokio::test]
    async fn acquire_denies_scope_outside_selected_target_policy() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let targets = HashMap::from([
            (
                "agent-c".to_owned(),
                TargetPolicy {
                    audience: "agent-c".to_owned(),
                    default_scopes: vec!["agent.invoke".to_owned()],
                    allowed_scopes: vec!["agent.invoke".to_owned()],
                },
            ),
            (
                "agent-b".to_owned(),
                TargetPolicy {
                    audience: "agent-b".to_owned(),
                    default_scopes: vec!["diagnostics.read".to_owned()],
                    allowed_scopes: vec!["diagnostics.read".to_owned()],
                },
            ),
        ]);
        let manager = DelegationManager::new(
            Arc::new(InMemoryDelegationStore::new()),
            Arc::new(InMemoryCredentialStore::new()),
            Arc::<WorkflowAuthorizationServer>::clone(&auth),
            targets,
            300,
        );
        let client = request_client();
        let session_id = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned(), "agent-b".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned(), "diagnostics.read".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("requested scopes fit the union of both target policies")
            .delegation_session_id;

        assert!(matches!(
            manager
                .acquire(
                    &client,
                    AcquireRequest {
                        delegation_session_id: session_id,
                        workflow_id: "W123".to_owned(),
                        target: "agent-c".to_owned(),
                        requested_scopes: vec!["diagnostics.read".to_owned()],
                        authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    }
                )
                .await,
            Err(DelegationError::Denied)
        ));
        assert_eq!(auth.refresh_calls.load(Ordering::SeqCst), 0);
    }

    /// Fail closed when refresh fails or a target token exceeds the lifetime cap.
    #[tokio::test]
    async fn acquire_rejects_refresh_failure_and_excessive_execution_lifetime() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _sessions, _credentials) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let session_id = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_workload: workload("spiffe://example.org/orchestrator"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("valid initiation should create a session")
            .delegation_session_id;
        let request = || AcquireRequest {
            delegation_session_id: session_id.clone(),
            workflow_id: "W123".to_owned(),
            target: "agent-c".to_owned(),
            requested_scopes: vec!["agent.invoke".to_owned()],
            authenticated_workload: workload("spiffe://example.org/orchestrator"),
        };

        auth.refresh_failure.store(true, Ordering::SeqCst);
        assert!(matches!(
            manager.acquire(&client, request()).await,
            Err(DelegationError::Unavailable)
        ));
        auth.refresh_failure.store(false, Ordering::SeqCst);
        auth.excessive_lifetime.store(true, Ordering::SeqCst);
        assert!(matches!(
            manager.acquire(&client, request()).await,
            Err(DelegationError::Unavailable)
        ));
        assert_eq!(auth.initiate_calls.load(Ordering::SeqCst), 1);
    }

    /// Fail closed when either server-side store cannot persist session state.
    #[tokio::test]
    async fn initiate_fails_closed_on_credential_or_session_store_failure() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let targets = HashMap::from([(
            "agent-c".to_owned(),
            TargetPolicy {
                audience: "agent-c".to_owned(),
                default_scopes: vec!["agent.invoke".to_owned()],
                allowed_scopes: vec!["agent.invoke".to_owned()],
            },
        )]);
        let client = request_client();
        let request = || praxis_workflow_delegation_filter::InitiateRequest {
            workflow_id: "W123".to_owned(),
            authenticated_workload: workload("spiffe://example.org/orchestrator"),
            initiating_access_token: SecretString::new("Token_A".into()),
            allowed_targets: vec!["agent-c".to_owned()],
            requested_scopes: vec!["agent.invoke".to_owned()],
        };
        let auth_server: Arc<dyn AuthorizationServer> = Arc::<WorkflowAuthorizationServer>::clone(&auth);
        let credential_failure = DelegationManager::new(
            Arc::new(InMemoryDelegationStore::new()),
            Arc::new(FailingCredentialStore),
            Arc::clone(&auth_server),
            targets.clone(),
            300,
        );
        assert!(matches!(
            credential_failure
                .initiate(&client, request(), "workflow-runtime".to_owned())
                .await,
            Err(DelegationError::Unavailable)
        ));
        let session_failure = DelegationManager::new(
            Arc::new(FailingDelegationStore),
            Arc::new(InMemoryCredentialStore::new()),
            auth_server,
            targets,
            300,
        );
        assert!(matches!(
            session_failure
                .initiate(&client, request(), "workflow-runtime".to_owned())
                .await,
            Err(DelegationError::Unavailable)
        ));
    }

    /// Clone a valid request template for a negative authorization case.
    fn base_for_unknown(request: &AcquireRequest) -> AcquireRequest {
        AcquireRequest {
            delegation_session_id: request.delegation_session_id.clone(),
            workflow_id: request.workflow_id.clone(),
            target: request.target.clone(),
            requested_scopes: request.requested_scopes.clone(),
            authenticated_workload: request.authenticated_workload.clone(),
        }
    }
}
