// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Exercise the standard HTTP pipeline without a transport extension hook.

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
        AuthorizationError, AuthorizationServer, DelegationManager, EstablishDelegationRequest, ExecutionCredential,
        InMemoryCredentialStore, InMemoryDelegationStore, PrincipalId, PrincipalPolicy, RefreshRequest,
        RenewableAuthorization, RenewedAuthorization, TargetCredentialRequest, TargetPolicy, WorkflowDelegationFilter,
        WorkloadTokenError, WorkloadTokenProvider,
    };
    use secrecy::{ExposeSecret as _, SecretString};

    /// Test-only replacement for Workload API JWT-SVID issuance.
    struct TestWorkloadTokenProvider;

    #[async_trait]
    impl WorkloadTokenProvider for TestWorkloadTokenProvider {
        async fn fetch_jwt_svid(&self, audience: &str) -> Result<SecretString, WorkloadTokenError> {
            if audience != "agent" {
                return Err(WorkloadTokenError::Unavailable);
            }
            Ok(SecretString::new(
                "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJwcmF4aXMifQ.c2lnbmF0dXJl".into(),
            ))
        }
    }

    /// Test OAuth adapter: the initial token is accepted only by INITIATE.
    #[derive(Default)]
    struct TestAuthorizationServer {
        /// Count refreshes to prove revoked sessions cannot mint credentials.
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
                access_token: SecretString::new("refreshed-base-token".into()),
                renewable_credential: None,
            })
        }

        async fn acquire_for_target(
            &self,
            _client: &SubRequestClient,
            request: TargetCredentialRequest,
        ) -> Result<ExecutionCredential, AuthorizationError> {
            assert_eq!(request.base_access_token.expose_secret(), "refreshed-base-token");
            assert_eq!(request.audience, "agent");
            Ok(ExecutionCredential {
                access_token: SecretString::new("target-token".into()),
                expires_in_seconds: 30,
            })
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one HTTP scenario exercises all lifecycle operations"
    )]
    fn lifecycle_injects_credentials_without_pipeline_extensions()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let backend = start_header_echo_backend();
        let proxy_port = free_port();
        let files = tempfile::tempdir()?;
        let keys_path = files.path().join("keys.yaml");
        fs::write(
            &keys_path,
            "keys:\n  - hash: \"sha256:afa573ca39c07500285e302c0645d25a554136d5c8bc6fa3b482aef467db50e6\"\n    user: mas-api\n  - hash: \"sha256:40b5445c5f816878a7d6202e36ea259b34fbd8df3b6246ea976d595d04469e50\"\n    user: mas-worker\n",
        )?;
        let policy_path = files.path().join("ppe-policy.yaml");
        let policy = include_str!("../../../charts/workflow-delegation/files/ppe-api-key-policy.yaml")
            .replace("/etc/praxis/identity/keys.yaml", &keys_path.display().to_string());
        fs::write(&policy_path, policy)?;
        let yaml = format!(
            include_str!("fixtures/unauthenticated.yaml"),
            backend_port = backend.port(),
            proxy_port = proxy_port
        )
        .replace(
            "      - filter: router",
            &format!(
                "      - filter: policy\n        config_path: \"{}\"\n      - filter: router",
                policy_path.display()
            ),
        )
        .replace("filter: workflow_delegation", "filter: test_workflow_delegation");
        let config = Config::from_yaml(&yaml)?;
        let mut registry = praxis::build_full_registry();
        let auth = Arc::new(TestAuthorizationServer::default());
        let factory_auth = Arc::clone(&auth);
        registry.register(
            "test_workflow_delegation",
            FilterFactory::Http(Arc::new(move |_config| {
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
                let api = PrincipalId::new("mas", "mas-api");
                let worker = PrincipalId::new("mas", "mas-worker");
                let manager = DelegationManager::new_with_principal_policy(
                    Arc::new(InMemoryDelegationStore::new()),
                    Arc::new(InMemoryCredentialStore::new()),
                    authorization_server,
                    targets.clone(),
                    300,
                    PrincipalPolicy::new([api.clone()], [worker.clone()], [api, worker]),
                );
                Ok(Box::new(
                    WorkflowDelegationFilter::with_manager(manager, targets, "test-client".to_owned())
                        .with_authenticated_identity_namespace("mas")?
                        .with_workload_token_provider(Arc::new(TestWorkloadTokenProvider)),
                ))
            })),
        )?;
        let proxy = start_proxy_with_registry(&config, &registry);
        let common = "Host: localhost\r\nConnection: close\r\nContent-Length: 0\r\nx-workflow-id: W123\r\n";
        let initiated = http_send(
            proxy.addr(),
            &format!(
                "POST /_praxis/delegations/initiate HTTP/1.1\r\nAuthorization: Bearer mas_api_test_key\r\n{common}x-workflow-subject-token: initial-token\r\nx-workflow-targets: agent\r\nx-workflow-scope: agent.invoke\r\n\r\n"
            ),
        );
        assert_eq!(
            parse_status(&initiated),
            201,
            "INITIATE must succeed without a pipeline transport hook"
        );
        let (_, body) = initiated.split_once("\r\n\r\n").ok_or("missing response body")?;
        let json: serde_json::Value = serde_json::from_str(body)?;
        let session = json
            .get("delegation_session_id")
            .and_then(serde_json::Value::as_str)
            .ok_or("missing session ID")?;
        let recovered = http_send(
            proxy.addr(),
            &format!(
                "POST /_praxis/delegations/recover HTTP/1.1\r\nAuthorization: Bearer mas_api_test_key\r\n{common}x-workflow-targets: agent\r\nx-workflow-scope: agent.invoke\r\n\r\n"
            ),
        );
        assert_eq!(
            parse_status(&recovered),
            200,
            "the API principal should recover the reference"
        );
        let (_, recovered_body) = recovered.split_once("\r\n\r\n").ok_or("missing recovery body")?;
        let recovered_json: serde_json::Value = serde_json::from_str(recovered_body)?;
        assert_eq!(
            recovered_json
                .get("delegation_session_id")
                .and_then(serde_json::Value::as_str),
            Some(session),
            "recovery must return the existing reference"
        );
        assert!(recovered.to_ascii_lowercase().contains("cache-control: no-store"));

        let worker_recovery = http_send(
            proxy.addr(),
            &format!(
                "POST /_praxis/delegations/recover HTTP/1.1\r\nAuthorization: Bearer mas_worker_test_key\r\n{common}x-workflow-targets: agent\r\nx-workflow-scope: agent.invoke\r\n\r\n"
            ),
        );
        assert_eq!(
            parse_status(&worker_recovery),
            403,
            "the Worker principal cannot recover references"
        );

        let wrong_method = http_send(
            proxy.addr(),
            &format!(
                "GET /_praxis/delegations/recover HTTP/1.1\r\nAuthorization: Bearer mas_api_test_key\r\n{common}x-workflow-targets: agent\r\nx-workflow-scope: agent.invoke\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&wrong_method), 405, "reference recovery accepts POST only");

        let acquired = http_send(
            proxy.addr(),
            &format!(
                "GET /agents/ols/run HTTP/1.1\r\nAuthorization: Bearer mas_worker_test_key\r\n{common}x-workflow-delegation-session: {session}\r\nx-workflow-scope: agent.invoke\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&acquired), 200, "ACQUIRE must reach the Agent");
        let downstream = acquired.to_ascii_lowercase();
        assert!(
            downstream.contains("authorization: bearer target-token"),
            "Agent must receive the target credential"
        );
        assert!(
            downstream.contains(
                &"x-spiffe-jwt-svid: eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJwcmF4aXMifQ.c2lnbmF0dXJl".to_ascii_lowercase()
            ),
            "Agent must receive Praxis's SPIFFE JWT-SVID separately from the target credential"
        );
        for internal in [
            "x-workflow-",
            "initial-token",
            "renewable-secret",
            "mas_api_test_key",
            "mas_worker_test_key",
        ] {
            assert!(
                !downstream.contains(internal),
                "internal workflow state must stay inside Praxis"
            );
        }
        let revoked = http_send(
            proxy.addr(),
            &format!(
                "POST /_praxis/delegations/revoke HTTP/1.1\r\nAuthorization: Bearer mas_worker_test_key\r\n{common}x-workflow-delegation-session: {session}\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&revoked), 204, "REVOKE must succeed");
        let denied = http_send(
            proxy.addr(),
            &format!(
                "GET /agents/ols/run HTTP/1.1\r\nAuthorization: Bearer mas_worker_test_key\r\n{common}x-workflow-delegation-session: {session}\r\n\r\n"
            ),
        );
        assert_eq!(parse_status(&denied), 403, "revoked sessions must fail closed");
        assert_eq!(
            auth.refreshes.load(Ordering::SeqCst),
            1,
            "denied requests must not refresh"
        );
        Ok(())
    }
}
