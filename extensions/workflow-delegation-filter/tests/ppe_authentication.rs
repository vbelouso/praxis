// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Verify PPE API-key authentication and delegation authorization in one proxy pipeline.

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use async_trait::async_trait;
    use praxis_core::{config::Config, subrequest::SubRequestClient};
    use praxis_filter::FilterFactory;
    use praxis_test_utils::{free_port, http_send, parse_status, start_header_echo_backend, start_proxy_with_registry};
    use praxis_workflow_delegation_filter::{
        AuthenticatedWorkload, AuthorizationError, AuthorizationServer, DelegationManager, EstablishDelegationRequest,
        ExecutionCredential, InMemoryCredentialStore, InMemoryDelegationStore, PrincipalId, PrincipalPolicy,
        RefreshRequest, RenewableAuthorization, RenewedAuthorization, TargetCredentialRequest, TargetPolicy,
        WorkflowDelegationFilter, WorkloadAuthError, WorkloadAuthenticator, WorkloadTokenError, WorkloadTokenProvider,
    };
    use secrecy::{ExposeSecret as _, SecretString};
    use spiffe::SpiffeId;
    use tempfile::tempdir;

    const API_KEY: &str = "mas_api_test_key";
    const WORKER_KEY: &str = "mas_worker_test_key";
    const OUTSIDER_KEY: &str = "mas_outsider_test_key";

    /// Test-only replacement for Praxis's downstream Workload API token provider.
    struct TestWorkloadTokenProvider;

    #[async_trait]
    impl WorkloadTokenProvider for TestWorkloadTokenProvider {
        async fn fetch_jwt_svid(&self, _audience: &str) -> Result<SecretString, WorkloadTokenError> {
            Ok(SecretString::new(
                "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJwcmF4aXMifQ.c2lnbmF0dXJl".into(),
            ))
        }
    }

    /// Test-only inbound authenticator for the optional MAS proxy profile.
    struct TestWorkloadAuthenticator;

    #[async_trait]
    impl WorkloadAuthenticator for TestWorkloadAuthenticator {
        async fn authenticate(&self, credential: SecretString) -> Result<AuthenticatedWorkload, WorkloadAuthError> {
            if credential.expose_secret() == "invalid" {
                return Err(WorkloadAuthError::InvalidCredential);
            }
            let spiffe_id = SpiffeId::new("spiffe://cluster.local/ns/unifai/sa/mas-worker")
                .map_err(|_error| WorkloadAuthError::Unavailable)?;
            Ok(AuthenticatedWorkload::new(spiffe_id))
        }
    }

    /// Fake RHBK adapter that counts grant creation and renewal operations.
    #[derive(Default)]
    struct TestAuthorizationServer {
        /// Count renewable grants to verify INITIATE retry behavior.
        establishes: AtomicUsize,
        /// Count refreshes to verify operation-specific authorization.
        refreshes: AtomicUsize,
    }

    #[async_trait]
    impl AuthorizationServer for TestAuthorizationServer {
        async fn inspect_subject(
            &self,
            _client: &SubRequestClient,
            _initiating_access_token: SecretString,
        ) -> Result<String, AuthorizationError> {
            Ok("root-user".to_owned())
        }

        async fn establish_delegation(
            &self,
            _client: &SubRequestClient,
            request: EstablishDelegationRequest,
        ) -> Result<RenewableAuthorization, AuthorizationError> {
            assert_eq!(request.initiating_access_token.expose_secret(), "initial-token");
            self.establishes.fetch_add(1, Ordering::SeqCst);
            Ok(RenewableAuthorization {
                root_subject: "root-user".to_owned(),
                renewable_credential: SecretString::new("renewable-secret".into()),
            })
        }

        async fn refresh(
            &self,
            _client: &SubRequestClient,
            request: RefreshRequest,
        ) -> Result<RenewedAuthorization, AuthorizationError> {
            assert_eq!(request.renewable_credential.expose_secret(), "renewable-secret");
            self.refreshes.fetch_add(1, Ordering::SeqCst);
            Ok(RenewedAuthorization {
                access_token: SecretString::new("refreshed-token".into()),
                renewable_credential: None,
            })
        }

        async fn acquire_for_target(
            &self,
            _client: &SubRequestClient,
            request: TargetCredentialRequest,
        ) -> Result<ExecutionCredential, AuthorizationError> {
            assert_eq!(request.base_access_token.expose_secret(), "refreshed-token");
            assert_eq!(request.audience, "agent");
            Ok(ExecutionCredential {
                access_token: SecretString::new("target-token".into()),
                expires_in_seconds: 30,
            })
        }
    }

    /// Configure three API-key records without embedding raw key values in the policy file.
    fn write_api_key_policy(directory: &std::path::Path) -> Result<String, std::io::Error> {
        let keys_path = directory.join("keys.yaml");
        fs::write(
            &keys_path,
            "keys:\n  - hash: \"sha256:afa573ca39c07500285e302c0645d25a554136d5c8bc6fa3b482aef467db50e6\"\n    user: mas-api\n  - hash: \"sha256:40b5445c5f816878a7d6202e36ea259b34fbd8df3b6246ea976d595d04469e50\"\n    user: mas-worker\n  - hash: \"sha256:9f37a1e97b737f3d518b0803eb3f8986302c2127d0b7506491eb1548cc1ea7a2\"\n    user: outsider\n",
        )?;
        let policy_path = directory.join("ppe-policy.yaml");
        let policy = include_str!("../../../charts/workflow-delegation/files/ppe-api-key-policy.yaml")
            .replace("/etc/praxis/identity/keys.yaml", &keys_path.display().to_string());
        fs::write(&policy_path, policy)?;
        Ok(policy_path.display().to_string())
    }

    /// Run PPE API-key resolution before the real delegation HTTP filter.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one proxy scenario verifies key resolution, operation permissions, retry, and cleanup"
    )]
    fn api_keys_resolve_principals_before_delegation_authorization()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let files = tempdir()?;
        let policy_path = write_api_key_policy(files.path())?;
        let backend = start_header_echo_backend();
        let proxy_port = free_port();
        let mut yaml = format!(
            include_str!("fixtures/unauthenticated.yaml"),
            backend_port = backend.port(),
            proxy_port = proxy_port
        );
        yaml = yaml.replace(
            "      - filter: router",
            &format!("      - filter: policy\n        config_path: \"{policy_path}\"\n      - filter: router"),
        );
        yaml = yaml.replace("filter: workflow_delegation", "filter: test_workflow_delegation");
        let config = Config::from_yaml(&yaml)?;
        let mut registry = praxis::build_full_registry();
        let auth = Arc::new(TestAuthorizationServer::default());
        let factory_auth = Arc::clone(&auth);
        registry.register(
            "test_workflow_delegation",
            FilterFactory::Http(Arc::new(move |_config| {
                let api = PrincipalId::new("mas", "mas-api");
                let worker = PrincipalId::new("mas", "mas-worker");
                let targets = HashMap::from([(
                    "agent".to_owned(),
                    TargetPolicy {
                        audience: "agent".to_owned(),
                        default_scopes: vec!["agent.invoke".to_owned()],
                        allowed_scopes: vec!["agent.invoke".to_owned()],
                    },
                )]);
                let authorization_server: Arc<dyn AuthorizationServer> =
                    Arc::<TestAuthorizationServer>::clone(&factory_auth);
                let manager = DelegationManager::new_with_principal_policy(
                    Arc::new(InMemoryDelegationStore::new()),
                    Arc::new(InMemoryCredentialStore::new()),
                    authorization_server,
                    targets.clone(),
                    300,
                    PrincipalPolicy::new([api.clone()], [worker.clone()], [api, worker]),
                );
                let filter = WorkflowDelegationFilter::with_manager(manager, targets, "test-client".to_owned())
                    .with_authenticated_identity_namespace("mas")?
                    .with_workload_token_provider(Arc::new(TestWorkloadTokenProvider));
                Ok(Box::new(filter))
            })),
        )?;
        let proxy = start_proxy_with_registry(&config, &registry);
        let initiate = |key: &str| {
            format!(
                "POST /_praxis/delegations/initiate HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer {key}\r\nx-workflow-id: W123\r\nx-workflow-subject-token: initial-token\r\nx-workflow-targets: agent\r\nx-workflow-scope: agent.invoke\r\n\r\n"
            )
        };
        let initiated = http_send(proxy.addr(), &initiate(API_KEY));
        assert_eq!(
            parse_status(&initiated),
            201,
            "the configured API principal can initiate"
        );
        let (_, body) = initiated.split_once("\r\n\r\n").ok_or("missing INITIATE body")?;
        let response: serde_json::Value = serde_json::from_str(body)?;
        let session = response
            .get("delegation_session_id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing delegation reference")?;
        let retry = http_send(proxy.addr(), &initiate(API_KEY));
        assert_eq!(parse_status(&retry), 201, "the API principal can retry INITIATE");
        let (_, retry_body) = retry.split_once("\r\n\r\n").ok_or("missing retry body")?;
        let retry_response: serde_json::Value = serde_json::from_str(retry_body)?;
        assert_eq!(
            retry_response
                .get("delegation_session_id")
                .and_then(serde_json::Value::as_str),
            Some(session),
            "INITIATE retry must return the original execution reference"
        );
        assert_eq!(
            auth.establishes.load(Ordering::SeqCst),
            1,
            "retry must not create another grant"
        );

        let recover = |key: &str, target: &str, scope: &str| {
            format!(
                "POST /_praxis/delegations/recover HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer {key}\r\nx-workflow-id: W123\r\nx-workflow-targets: {target}\r\nx-workflow-scope: {scope}\r\n\r\n"
            )
        };
        let recovered = http_send(proxy.addr(), &recover(API_KEY, "agent", "agent.invoke"));
        assert_eq!(
            parse_status(&recovered),
            200,
            "the API principal can recover its reference"
        );
        let (_, recovered_body) = recovered.split_once("\r\n\r\n").ok_or("missing recovery body")?;
        let recovered_response: serde_json::Value = serde_json::from_str(recovered_body)?;
        assert_eq!(
            recovered_response
                .get("delegation_session_id")
                .and_then(serde_json::Value::as_str),
            Some(session),
            "recovery must return the existing reference"
        );
        assert!(recovered.to_ascii_lowercase().contains("cache-control: no-store"));
        assert_eq!(
            auth.establishes.load(Ordering::SeqCst),
            1,
            "recovery cannot create a grant"
        );
        assert_eq!(
            auth.refreshes.load(Ordering::SeqCst),
            0,
            "recovery cannot refresh or acquire"
        );

        let worker_recovery = http_send(proxy.addr(), &recover(WORKER_KEY, "agent", "agent.invoke"));
        assert_eq!(
            parse_status(&worker_recovery),
            403,
            "the Worker cannot recover references"
        );
        let outsider_recovery = http_send(proxy.addr(), &recover(OUTSIDER_KEY, "agent", "agent.invoke"));
        assert_eq!(
            parse_status(&outsider_recovery),
            403,
            "an outsider cannot recover references"
        );
        let changed_binding = http_send(proxy.addr(), &recover(API_KEY, "agent", "diagnostics.read"));
        assert_eq!(parse_status(&changed_binding), 403, "recovery rejects changed scopes");

        let worker_initiate = http_send(proxy.addr(), &initiate(WORKER_KEY));
        assert_eq!(
            parse_status(&worker_initiate),
            403,
            "the Worker principal cannot initiate"
        );
        let outsider_initiate = http_send(proxy.addr(), &initiate(OUTSIDER_KEY));
        assert_eq!(
            parse_status(&outsider_initiate),
            403,
            "an authenticated outsider cannot initiate"
        );
        let unknown_key = http_send(proxy.addr(), &initiate("mas_unknown_key"));
        assert_eq!(parse_status(&unknown_key), 401, "an unknown key is rejected by PPE");
        let missing_key = http_send(
            proxy.addr(),
            "POST /_praxis/delegations/initiate HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nx-workflow-id: W123\r\n\r\n",
        );
        assert_eq!(parse_status(&missing_key), 401, "a missing key is rejected by PPE");

        let worker_headers = format!(
            "Host: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer {WORKER_KEY}\r\nx-workflow-id: W123\r\nx-workflow-delegation-session: {session}\r\n"
        );
        let acquired = http_send(
            proxy.addr(),
            &format!("GET /agents/ols/run HTTP/1.1\r\n{worker_headers}\r\n"),
        );
        assert_eq!(
            parse_status(&acquired),
            200,
            "the configured Worker principal can acquire"
        );
        assert!(
            acquired
                .to_ascii_lowercase()
                .contains("authorization: bearer target-token")
        );
        let api_acquire = http_send(
            proxy.addr(),
            &format!(
                "GET /agents/ols/run HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer {API_KEY}\r\nx-workflow-id: W123\r\nx-workflow-delegation-session: {session}\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&api_acquire), 403, "the API principal cannot acquire");
        assert_eq!(
            auth.refreshes.load(Ordering::SeqCst),
            1,
            "denied acquisition does not refresh"
        );

        let revoked = http_send(
            proxy.addr(),
            &format!(
                "POST /_praxis/delegations/revoke HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer {WORKER_KEY}\r\nx-workflow-id: W123\r\nx-workflow-delegation-session: {session}\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&revoked), 204, "the Worker principal can revoke");
        let repeated_revoke = http_send(
            proxy.addr(),
            &format!(
                "POST /_praxis/delegations/revoke HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer {WORKER_KEY}\r\nx-workflow-id: W123\r\nx-workflow-delegation-session: {session}\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&repeated_revoke), 204, "authorized cleanup can be retried");
        let post_revoke = http_send(
            proxy.addr(),
            &format!("GET /agents/ols/run HTTP/1.1\r\n{worker_headers}\r\n"),
        );
        assert_eq!(parse_status(&post_revoke), 403, "ACQUIRE after REVOKE is denied");
        assert_eq!(
            auth.refreshes.load(Ordering::SeqCst),
            1,
            "revoked acquisition does not refresh"
        );
        Ok(())
    }

    /// The optional proxy authentication profile validates caller SVIDs without granting lifecycle access.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one proxy scenario verifies SVID authentication and operation-level denial"
    )]
    fn workload_svid_authentication_does_not_authorize_delegation_lifecycle()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let backend = start_header_echo_backend();
        let proxy_port = free_port();
        let yaml = format!(
            include_str!("fixtures/unauthenticated.yaml"),
            backend_port = backend.port(),
            proxy_port = proxy_port,
        );
        let mut registry = praxis::build_full_registry();
        let targets = HashMap::from([(
            "agent".to_owned(),
            TargetPolicy {
                audience: "agent".to_owned(),
                default_scopes: vec!["agent.invoke".to_owned()],
                allowed_scopes: vec!["agent.invoke".to_owned()],
            },
        )]);
        registry.register(
            "test_workflow_delegation",
            FilterFactory::Http(Arc::new(move |_config| {
                let api = PrincipalId::new("mas", "mas-api");
                let worker = PrincipalId::new("mas", "mas-worker");
                let authorization_server: Arc<dyn AuthorizationServer> = Arc::new(TestAuthorizationServer::default());
                let manager = DelegationManager::new_with_principal_policy(
                    Arc::new(InMemoryDelegationStore::new()),
                    Arc::new(InMemoryCredentialStore::new()),
                    authorization_server,
                    targets.clone(),
                    300,
                    PrincipalPolicy::new([api.clone()], [worker.clone()], [api, worker]),
                );
                let filter = WorkflowDelegationFilter::with_manager(manager, targets.clone(), "test-client".to_owned())
                    .with_authenticated_identity_namespace("mas")?
                    .with_workload_authenticator(Arc::new(TestWorkloadAuthenticator));
                Ok(Box::new(filter))
            })),
        )?;
        let yaml = yaml.replace("filter: workflow_delegation", "filter: test_workflow_delegation");
        let config = Config::from_yaml(&yaml)?;
        let proxy = start_proxy_with_registry(&config, &registry);

        let missing_context = http_send(
            proxy.addr(),
            "GET /agents/ols/run HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer valid-svid\r\n\r\n",
        );
        assert_eq!(
            parse_status(&missing_context),
            400,
            "valid SVID reaches context validation"
        );

        let complete_context = http_send(
            proxy.addr(),
            "GET /agents/ols/run HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer valid-svid\r\nx-workflow-id: W123\r\nx-workflow-delegation-session: opaque-reference\r\n\r\n",
        );
        assert_eq!(
            parse_status(&complete_context),
            403,
            "SVID identity alone cannot acquire"
        );

        let invalid_svid = http_send(
            proxy.addr(),
            "GET /agents/ols/run HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer invalid\r\n\r\n",
        );
        assert_eq!(parse_status(&invalid_svid), 401, "invalid SVID is rejected");

        let initiate = http_send(
            proxy.addr(),
            "POST /_praxis/delegations/initiate HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer valid-svid\r\n\r\n",
        );
        assert_eq!(parse_status(&initiate), 403, "SVID identity cannot initiate");

        let revoke = http_send(
            proxy.addr(),
            "POST /_praxis/delegations/revoke HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer valid-svid\r\nx-workflow-id: W123\r\nx-workflow-delegation-session: opaque-reference\r\n\r\n",
        );
        assert_eq!(parse_status(&revoke), 403, "SVID identity cannot revoke");

        let recover = http_send(
            proxy.addr(),
            "POST /_praxis/delegations/recover HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\nAuthorization: Bearer valid-svid\r\nx-workflow-id: W123\r\nx-workflow-targets: agent\r\nx-workflow-scope: agent.invoke\r\n\r\n",
        );
        assert_eq!(parse_status(&recover), 403, "SVID identity cannot recover references");
        Ok(())
    }
}
