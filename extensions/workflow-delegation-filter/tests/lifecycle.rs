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
    AcquireRequest, AuthorizationError, AuthorizationServer, CredentialStore, DelegationError, DelegationManager,
    DelegationSession, DelegationSessionId, DelegationStatus, DelegationStore, EstablishDelegationRequest,
    ExecutionCredential, InMemoryCredentialStore, InMemoryDelegationStore, PrincipalId, PrincipalPolicy,
    PrincipalPolicyError, RecoverRequest, RefreshRequest, RenewableAuthorization, RenewedAuthorization, RevokeRequest,
    Secret, SecretRef, StoreError, TargetCredentialRequest, TargetPolicy,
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
        subject_inspection_calls: AtomicUsize,
        refresh_calls: AtomicUsize,
        target_exchange_calls: AtomicUsize,
        refresh_failure: AtomicBool,
        excessive_lifetime: AtomicBool,
        rotate_refresh_token: AtomicBool,
        changed_subject: AtomicBool,
    }

    impl WorkflowAuthorizationServer {
        /// Create an adapter with no prior exchanges.
        fn new() -> Self {
            Self {
                initiate_calls: AtomicUsize::new(0),
                subject_inspection_calls: AtomicUsize::new(0),
                refresh_calls: AtomicUsize::new(0),
                target_exchange_calls: AtomicUsize::new(0),
                refresh_failure: AtomicBool::new(false),
                excessive_lifetime: AtomicBool::new(false),
                rotate_refresh_token: AtomicBool::new(false),
                changed_subject: AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl AuthorizationServer for WorkflowAuthorizationServer {
        async fn inspect_subject(
            &self,
            _client: &SubRequestClient,
            initiating_access_token: SecretString,
        ) -> Result<String, AuthorizationError> {
            self.subject_inspection_calls.fetch_add(1, Ordering::SeqCst);
            if initiating_access_token.expose_secret() == "ExpiredToken" {
                return Err(AuthorizationError::InvalidResponse);
            }
            Ok(if self.changed_subject.load(Ordering::SeqCst) {
                "different-root-user".to_owned()
            } else {
                "root-user-123".to_owned()
            })
        }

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
        test_manager_with_principal_policy(authorization_server, None)
    }

    /// Build a manager with an optional principal policy and one authorized target.
    fn test_manager_with_principal_policy(
        authorization_server: Arc<WorkflowAuthorizationServer>,
        principal_policy: Option<PrincipalPolicy>,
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
        let principal_policy = principal_policy.unwrap_or_else(default_test_principal_policy);
        let manager = DelegationManager::new_with_principal_policy(
            session_store,
            credential_store,
            authorization_server,
            targets,
            300,
            principal_policy,
        );
        (manager, sessions, credentials)
    }

    /// Build a request client for manager tests without sending network traffic.
    fn request_client() -> SubRequestClient {
        praxis_tls::provider::install();
        SubRequestClient::new(SubRequestConnector::new(1, None))
    }

    /// Construct a test principal in the MAS service namespace.
    fn principal(subject: &str) -> PrincipalId {
        PrincipalId::new("mas", subject)
    }

    /// Construct a principal in the test MAS service namespace.
    fn mas_principal(subject: &str) -> PrincipalId {
        PrincipalId::new("mas", subject)
    }

    /// Construct the one-principal policy used by manager lifecycle fixtures.
    fn default_test_principal_policy() -> PrincipalPolicy {
        let api = principal("mas-api");
        PrincipalPolicy::new([api.clone()], [api.clone()], [api])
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

    /// Credential store that fails the first deletion to exercise retryable REVOKE.
    #[derive(Default)]
    struct FailFirstCredentialDelete {
        /// In-memory credential backend used after the injected failure.
        inner: InMemoryCredentialStore,
        /// Number of delete attempts received.
        delete_calls: AtomicUsize,
    }

    #[async_trait]
    impl CredentialStore for FailFirstCredentialDelete {
        async fn put(&self, credential: Secret) -> Result<SecretRef, StoreError> {
            self.inner.put(credential).await
        }

        async fn get(&self, reference: &SecretRef) -> Result<Secret, StoreError> {
            self.inner.get(reference).await
        }

        async fn delete(&self, reference: &SecretRef) -> Result<(), StoreError> {
            if self.delete_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(StoreError::Operation);
            }
            self.inner.delete(reference).await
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

        async fn get_by_workflow_id(&self, _workflow_id: &str) -> Result<Option<DelegationSession>, StoreError> {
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
                    authenticated_principal: principal("mas-api"),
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
        assert_eq!(session.initiator_principal, principal("mas-api"));
        assert_eq!(session.executor_principals, vec![principal("mas-api")]);
        assert_eq!(session.revoker_principals, vec![principal("mas-api")]);
        assert_eq!(
            credentials
                .get(&session.renewable_credential_ref)
                .await
                .expect("credential store should read")
                .expose_secret(),
            "renewable-session-secret"
        );

        // The initiating OAuth token is dropped; a later request supplies a
        // fresh authenticated principal independently of the stored session.
        let execution = manager
            .acquire(
                &client,
                AcquireRequest {
                    delegation_session_id: session_id.clone(),
                    workflow_id: "W123".to_owned(),
                    target: "agent-c".to_owned(),
                    requested_scopes: vec!["agent.invoke".to_owned()],
                    authenticated_principal: principal("mas-api"),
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
                authenticated_principal: principal("mas-api"),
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
                        authenticated_principal: principal("mas-api"),
                    },
                )
                .await,
            Err(DelegationError::Denied)
        ));
        assert_eq!(auth.refresh_calls.load(Ordering::SeqCst), 1);
    }

    /// Equivalent INITIATE retries reuse the execution's reference and renewable grant.
    #[tokio::test]
    async fn initiate_reuses_equivalent_execution_without_another_grant() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _, _) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let initiate = |allowed_targets: Vec<String>, requested_scopes: Vec<String>| {
            praxis_workflow_delegation_filter::InitiateRequest {
                workflow_id: "retryable-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
                initiating_access_token: SecretString::new("Token_A".into()),
                allowed_targets,
                requested_scopes,
            }
        };

        let first = manager
            .initiate(
                &client,
                initiate(
                    vec!["agent-c".to_owned(), "agent-b".to_owned()],
                    vec!["diagnostics.read".to_owned(), "agent.invoke".to_owned()],
                ),
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("first INITIATE should establish the execution");
        let retry = manager
            .initiate(
                &client,
                initiate(
                    vec!["agent-b".to_owned(), "agent-c".to_owned()],
                    vec!["agent.invoke".to_owned(), "diagnostics.read".to_owned()],
                ),
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("an equivalent retry should return the original reference");

        assert_eq!(first.delegation_session_id, retry.delegation_session_id);
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            1,
            "retry must not create another grant"
        );
        assert_eq!(
            auth.subject_inspection_calls.load(Ordering::SeqCst),
            1,
            "retry verifies the OAuth subject"
        );
    }

    /// Recovery returns the existing reference without OAuth calls or session mutation.
    #[tokio::test]
    async fn recover_returns_existing_reference_without_authorization_server_calls() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, sessions, _) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let initiated = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "recoverable-workflow".to_owned(),
                    authenticated_principal: principal("mas-api"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("initial INITIATE should establish the session");
        let original = sessions
            .get_by_workflow_id("recoverable-workflow")
            .await
            .expect("session lookup should succeed")
            .expect("INITIATE should store the session");

        let recovered = manager
            .recover(RecoverRequest {
                workflow_id: "recoverable-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
                allowed_targets: vec!["agent-c".to_owned()],
                requested_scopes: vec!["agent.invoke".to_owned()],
            })
            .await
            .expect("matching API principal should recover the reference");
        let after = sessions
            .get_by_workflow_id("recoverable-workflow")
            .await
            .expect("session lookup should succeed")
            .expect("recovery must leave the session stored");

        assert_eq!(initiated.delegation_session_id, recovered.delegation_session_id);
        assert_eq!(original.id, after.id);
        assert_eq!(original.root_subject, after.root_subject);
        assert_eq!(original.created_at, after.created_at);
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            1,
            "recovery must not create another grant"
        );
        assert_eq!(
            auth.subject_inspection_calls.load(Ordering::SeqCst),
            0,
            "recovery must not inspect or replace the original OAuth subject"
        );
        assert_eq!(
            auth.refresh_calls.load(Ordering::SeqCst),
            0,
            "recovery must not refresh"
        );

        let denied_requests = [
            RecoverRequest {
                workflow_id: "recoverable-workflow".to_owned(),
                authenticated_principal: principal("other-api"),
                allowed_targets: vec!["agent-c".to_owned()],
                requested_scopes: vec!["agent.invoke".to_owned()],
            },
            RecoverRequest {
                workflow_id: "recoverable-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
                allowed_targets: vec!["agent-b".to_owned()],
                requested_scopes: vec!["diagnostics.read".to_owned()],
            },
            RecoverRequest {
                workflow_id: "recoverable-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
                allowed_targets: vec!["agent-c".to_owned()],
                requested_scopes: vec!["diagnostics.read".to_owned()],
            },
            RecoverRequest {
                workflow_id: "unknown-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
                allowed_targets: vec!["agent-c".to_owned()],
                requested_scopes: vec!["agent.invoke".to_owned()],
            },
        ];
        for request in denied_requests {
            assert!(matches!(manager.recover(request).await, Err(DelegationError::Denied)));
        }

        manager
            .revoke(RevokeRequest {
                delegation_session_id: initiated.delegation_session_id,
                workflow_id: "recoverable-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
            })
            .await
            .expect("the API principal should revoke the original session");
        assert!(matches!(
            manager
                .recover(RecoverRequest {
                    workflow_id: "recoverable-workflow".to_owned(),
                    authenticated_principal: principal("mas-api"),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                })
                .await,
            Err(DelegationError::Denied)
        ));
    }

    /// INITIATE rejects changed immutable bindings and inactive retry credentials.
    #[tokio::test]
    async fn initiate_rejects_changed_or_inactive_retry_bindings() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _, _) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let initiate = |access_token: &str, allowed_targets: Vec<String>, requested_scopes: Vec<String>| {
            praxis_workflow_delegation_filter::InitiateRequest {
                workflow_id: "bound-workflow".to_owned(),
                authenticated_principal: principal("mas-api"),
                initiating_access_token: SecretString::new(access_token.to_owned().into()),
                allowed_targets,
                requested_scopes,
            }
        };
        manager
            .initiate(
                &client,
                initiate("Token_A", vec!["agent-c".to_owned()], vec!["agent.invoke".to_owned()]),
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("initial INITIATE should succeed");

        auth.changed_subject.store(true, Ordering::SeqCst);
        assert!(matches!(
            manager
                .initiate(
                    &client,
                    initiate("Token_A", vec!["agent-c".to_owned()], vec!["agent.invoke".to_owned()]),
                    "workflow-runtime".to_owned(),
                )
                .await,
            Err(DelegationError::Denied)
        ));
        auth.changed_subject.store(false, Ordering::SeqCst);
        let mut changed_initiator = initiate("Token_A", vec!["agent-c".to_owned()], vec!["agent.invoke".to_owned()]);
        changed_initiator.authenticated_principal = principal("other-api");
        assert!(matches!(
            manager
                .initiate(&client, changed_initiator, "workflow-runtime".to_owned())
                .await,
            Err(DelegationError::Denied)
        ));
        for (token, targets, scopes) in [
            (
                "Token_A",
                vec!["agent-b".to_owned()],
                vec!["diagnostics.read".to_owned()],
            ),
            (
                "Token_A",
                vec!["agent-c".to_owned()],
                vec!["diagnostics.read".to_owned()],
            ),
            (
                "ExpiredToken",
                vec!["agent-c".to_owned()],
                vec!["agent.invoke".to_owned()],
            ),
        ] {
            assert!(matches!(
                manager
                    .initiate(&client, initiate(token, targets, scopes), "workflow-runtime".to_owned())
                    .await,
                Err(DelegationError::Denied)
            ));
        }
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            1,
            "rejected retries must not establish grants"
        );
    }

    /// Concurrent identical INITIATE requests serialize before renewable grant creation.
    #[tokio::test]
    async fn concurrent_identical_initiates_establish_once() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _, _) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let initiate = || praxis_workflow_delegation_filter::InitiateRequest {
            workflow_id: "concurrent-workflow".to_owned(),
            authenticated_principal: principal("mas-api"),
            initiating_access_token: SecretString::new("Token_A".into()),
            allowed_targets: vec!["agent-c".to_owned()],
            requested_scopes: vec!["agent.invoke".to_owned()],
        };

        let (first, second) = tokio::join!(
            manager.initiate(&client, initiate(), "workflow-runtime".to_owned()),
            manager.initiate(&client, initiate(), "workflow-runtime".to_owned())
        );
        let first = first.expect("one concurrent INITIATE should create the session");
        let second = second.expect("the matching concurrent INITIATE should reuse the session");
        assert_eq!(first.delegation_session_id, second.delegation_session_id);
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            1,
            "concurrent retry must establish once"
        );
        assert_eq!(
            auth.subject_inspection_calls.load(Ordering::SeqCst),
            1,
            "duplicate should introspect only"
        );
    }

    /// A new Workflow ID creates a distinct session and renewable grant.
    #[tokio::test]
    async fn separate_workflow_ids_create_separate_sessions() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _, _) = test_manager(Arc::clone(&auth));
        let client = request_client();
        let initiate = |workflow_id: &str| praxis_workflow_delegation_filter::InitiateRequest {
            workflow_id: workflow_id.to_owned(),
            authenticated_principal: principal("mas-api"),
            initiating_access_token: SecretString::new("Token_A".into()),
            allowed_targets: vec!["agent-c".to_owned()],
            requested_scopes: vec!["agent.invoke".to_owned()],
        };
        let first = manager
            .initiate(&client, initiate("workflow-one"), "workflow-runtime".to_owned())
            .await
            .expect("first execution should initialize");
        let second = manager
            .initiate(&client, initiate("workflow-two"), "workflow-runtime".to_owned())
            .await
            .expect("second execution should initialize independently");
        assert_ne!(first.delegation_session_id, second.delegation_session_id);
        assert_eq!(auth.initiate_calls.load(Ordering::SeqCst), 2);
    }

    /// API, Worker, and unrelated principals have separate session permissions.
    #[tokio::test]
    async fn configured_principal_policy_separates_lifecycle_operations() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let api = mas_principal("mas-api");
        let worker = mas_principal("mas-worker");
        let outsider = mas_principal("other-service");
        let policy = PrincipalPolicy::new([api.clone()], [worker.clone()], [api.clone(), worker.clone()]);
        let (manager, sessions, _) = test_manager_with_principal_policy(Arc::clone(&auth), Some(policy));
        let client = request_client();

        let denied_outsider_initiation = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W122".to_owned(),
                    authenticated_principal: outsider.clone(),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await;
        assert!(matches!(denied_outsider_initiation, Err(DelegationError::Denied)));
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            0,
            "an unconfigured principal must not contact the authorization server"
        );

        let denied_worker_initiation = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_principal: worker.clone(),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await;
        assert!(matches!(denied_worker_initiation, Err(DelegationError::Denied)));
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            0,
            "unauthorized INITIATE must not contact the authorization server"
        );

        let initiated = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_principal: api.clone(),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("configured API principal should initiate");
        let session_id = initiated.delegation_session_id;
        let session = sessions
            .get(&session_id)
            .await
            .expect("session store should read")
            .expect("session should be stored");
        assert_eq!(session.initiator_principal, api);
        assert_eq!(session.executor_principals, vec![worker.clone()]);
        assert_eq!(
            session.revoker_principals,
            vec![mas_principal("mas-api"), worker.clone()]
        );

        let acquire_request = |authenticated_principal| AcquireRequest {
            delegation_session_id: session_id.clone(),
            workflow_id: "W123".to_owned(),
            target: "agent-c".to_owned(),
            requested_scopes: vec!["agent.invoke".to_owned()],
            authenticated_principal,
        };
        assert!(matches!(
            manager
                .acquire(&client, acquire_request(mas_principal("mas-api")))
                .await,
            Err(DelegationError::Denied)
        ));
        assert_eq!(
            auth.refresh_calls.load(Ordering::SeqCst),
            0,
            "a non-executor must not consume renewable authorization"
        );
        assert!(matches!(
            manager
                .revoke(RevokeRequest {
                    delegation_session_id: session_id.clone(),
                    workflow_id: "W123".to_owned(),
                    authenticated_principal: outsider,
                })
                .await,
            Err(DelegationError::Denied)
        ));

        manager
            .acquire(&client, acquire_request(worker.clone()))
            .await
            .expect("configured Worker principal should acquire");
        manager
            .revoke(RevokeRequest {
                delegation_session_id: session_id.clone(),
                workflow_id: "W123".to_owned(),
                authenticated_principal: worker,
            })
            .await
            .expect("configured Worker principal should revoke");

        let api_session = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W124".to_owned(),
                    authenticated_principal: mas_principal("mas-api"),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("configured API principal should initiate a second session");
        manager
            .revoke(RevokeRequest {
                delegation_session_id: api_session.delegation_session_id,
                workflow_id: "W124".to_owned(),
                authenticated_principal: mas_principal("mas-api"),
            })
            .await
            .expect("configured API principal should perform compensating revoke");

        let unconfigured_principal = principal("unconfigured-api");
        let denied_unconfigured_initiation = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W125".to_owned(),
                    authenticated_principal: unconfigured_principal,
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await;
        assert!(matches!(denied_unconfigured_initiation, Err(DelegationError::Denied)));
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            2,
            "only configured PPE principals may initiate"
        );

        assert_eq!(
            PrincipalPolicy::new([], [], []).validate(),
            Err(PrincipalPolicyError::NoInitiators)
        );
        assert_eq!(
            PrincipalPolicy::new([mas_principal("mas-api")], [], [mas_principal("mas-api")]).validate(),
            Err(PrincipalPolicyError::NoExecutors)
        );
        assert_eq!(
            PrincipalPolicy::new([mas_principal("mas-api")], [mas_principal("mas-worker")], []).validate(),
            Err(PrincipalPolicyError::NoRevokers)
        );
        assert_eq!(
            PrincipalPolicy::new(
                [mas_principal("mas-api")],
                [PrincipalId::new("mas", "")],
                [mas_principal("mas-api")],
            )
            .validate(),
            Err(PrincipalPolicyError::InvalidPrincipal)
        );
    }

    /// REVOKE remains closed after deletion failure and authorized retries finish cleanup.
    #[tokio::test]
    async fn revoke_retries_credential_deletion_without_reactivating_session() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let sessions = Arc::new(InMemoryDelegationStore::new());
        let credentials = Arc::new(FailFirstCredentialDelete::default());
        let manager = DelegationManager::new_with_principal_policy(
            Arc::<InMemoryDelegationStore>::clone(&sessions),
            Arc::<FailFirstCredentialDelete>::clone(&credentials),
            Arc::<WorkflowAuthorizationServer>::clone(&auth),
            HashMap::from([(
                "agent-c".to_owned(),
                TargetPolicy {
                    audience: "agent-c".to_owned(),
                    default_scopes: vec!["agent.invoke".to_owned()],
                    allowed_scopes: vec!["agent.invoke".to_owned()],
                },
            )]),
            300,
            default_test_principal_policy(),
        );
        let client = request_client();
        let owner = principal("mas-api");
        let initiated = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "revoke-retry-workflow".to_owned(),
                    authenticated_principal: owner.clone(),
                    initiating_access_token: SecretString::new("Token_A".into()),
                    allowed_targets: vec!["agent-c".to_owned()],
                    requested_scopes: vec!["agent.invoke".to_owned()],
                },
                "workflow-runtime".to_owned(),
            )
            .await
            .expect("INITIATE should succeed");
        let revoke = |authenticated_principal| RevokeRequest {
            delegation_session_id: initiated.delegation_session_id.clone(),
            workflow_id: "revoke-retry-workflow".to_owned(),
            authenticated_principal,
        };

        assert!(matches!(
            manager.revoke(revoke(principal("outsider"))).await,
            Err(DelegationError::Denied)
        ));
        assert!(matches!(
            manager.revoke(revoke(owner.clone())).await,
            Err(DelegationError::Unavailable)
        ));
        assert!(matches!(
            manager.revoke(revoke(principal("outsider"))).await,
            Err(DelegationError::Denied)
        ));
        assert_eq!(
            credentials.delete_calls.load(Ordering::SeqCst),
            1,
            "unauthorized retries cannot delete secrets"
        );
        let revoked = sessions
            .get(&initiated.delegation_session_id)
            .await
            .expect("session store should read")
            .expect("session should remain recorded");
        assert_eq!(revoked.status, DelegationStatus::Revoked);
        assert!(matches!(
            manager
                .acquire(
                    &client,
                    AcquireRequest {
                        delegation_session_id: initiated.delegation_session_id.clone(),
                        workflow_id: "revoke-retry-workflow".to_owned(),
                        target: "agent-c".to_owned(),
                        requested_scopes: vec!["agent.invoke".to_owned()],
                        authenticated_principal: owner.clone(),
                    },
                )
                .await,
            Err(DelegationError::Denied)
        ));
        assert!(matches!(
            manager
                .initiate(
                    &client,
                    praxis_workflow_delegation_filter::InitiateRequest {
                        workflow_id: "revoke-retry-workflow".to_owned(),
                        authenticated_principal: owner.clone(),
                        initiating_access_token: SecretString::new("Token_A".into()),
                        allowed_targets: vec!["agent-c".to_owned()],
                        requested_scopes: vec!["agent.invoke".to_owned()],
                    },
                    "workflow-runtime".to_owned(),
                )
                .await,
            Err(DelegationError::Denied)
        ));
        manager
            .revoke(revoke(owner.clone()))
            .await
            .expect("authorized retry should remove the renewable credential");
        manager
            .revoke(revoke(owner))
            .await
            .expect("repeated authorized cleanup should be idempotent");
        assert_eq!(credentials.delete_calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            auth.refresh_calls.load(Ordering::SeqCst),
            0,
            "revoked session must not refresh"
        );
        assert_eq!(
            auth.initiate_calls.load(Ordering::SeqCst),
            1,
            "revoked INITIATE retry must not create a grant"
        );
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
                    authenticated_principal: principal("mas-api"),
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
            authenticated_principal: principal("mas-api"),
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
    async fn acquire_denies_unknown_mismatched_principal_target_and_scope() {
        let auth = Arc::new(WorkflowAuthorizationServer::new());
        let (manager, _sessions, _credentials) = test_manager(auth);
        let client = request_client();
        let denied_initiation = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_principal: principal("mas-api"),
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
                    authenticated_principal: principal("mas-api"),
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
            authenticated_principal: principal("mas-api"),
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
        let mut principal_mismatch = base_for_unknown(&base);
        principal_mismatch.authenticated_principal = principal("other-agent");
        assert!(matches!(
            manager.acquire(&client, principal_mismatch).await,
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
        let manager = DelegationManager::new_with_principal_policy(
            Arc::new(InMemoryDelegationStore::new()),
            Arc::new(InMemoryCredentialStore::new()),
            Arc::<WorkflowAuthorizationServer>::clone(&auth),
            targets,
            300,
            default_test_principal_policy(),
        );
        let client = request_client();
        let session_id = manager
            .initiate(
                &client,
                praxis_workflow_delegation_filter::InitiateRequest {
                    workflow_id: "W123".to_owned(),
                    authenticated_principal: principal("mas-api"),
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
                        authenticated_principal: principal("mas-api"),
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
                    authenticated_principal: principal("mas-api"),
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
            authenticated_principal: principal("mas-api"),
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
            authenticated_principal: principal("mas-api"),
            initiating_access_token: SecretString::new("Token_A".into()),
            allowed_targets: vec!["agent-c".to_owned()],
            requested_scopes: vec!["agent.invoke".to_owned()],
        };
        let auth_server: Arc<dyn AuthorizationServer> = Arc::<WorkflowAuthorizationServer>::clone(&auth);
        let credential_failure = DelegationManager::new_with_principal_policy(
            Arc::new(InMemoryDelegationStore::new()),
            Arc::new(FailingCredentialStore),
            Arc::clone(&auth_server),
            targets.clone(),
            300,
            default_test_principal_policy(),
        );
        assert!(matches!(
            credential_failure
                .initiate(&client, request(), "workflow-runtime".to_owned())
                .await,
            Err(DelegationError::Unavailable)
        ));
        let session_failure = DelegationManager::new_with_principal_policy(
            Arc::new(FailingDelegationStore),
            Arc::new(InMemoryCredentialStore::new()),
            auth_server,
            targets,
            300,
            default_test_principal_policy(),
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
            authenticated_principal: request.authenticated_principal.clone(),
        }
    }
}
