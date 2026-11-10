// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! HTTP lifecycle endpoints and downstream credential injection.

use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
    time::Duration,
};

use async_trait::async_trait;
use http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use praxis_core::subrequest::{SubRequestClient, SubRequestConnector};
use praxis_filter::{
    AuthenticatedIdentity, FilterAction, FilterError, HttpFilter, HttpFilterContext, Rejection, TerminalResponse,
    parse_filter_config,
};
use secrecy::SecretString;
use serde::Deserialize;

use crate::{
    authorization_server::AuthorizationServer,
    manager::{
        AcquireRequest, DelegationError, DelegationManager, InitiateRequest, PrincipalPolicy, RecoverRequest,
        RevokeRequest, TargetPolicy,
    },
    rhbk::RhbkAuthorizationServer,
    session::{DelegationSessionId, PrincipalId},
    store::in_memory_stores,
    workload_auth::{
        SpiffeWorkloadApiAuthenticator, SpiffeWorkloadApiTokenProvider, WorkloadTokenError, WorkloadTokenProvider,
    },
};

/// Maximum accepted workflow and session identifier length.
const MAX_CONTEXT_VALUE_BYTES: usize = 256;
/// Maximum accepted initiating OAuth subject-token length.
const MAX_SUBJECT_TOKEN_BYTES: usize = 16 * 1024;
/// Default maximum execution token lifetime.
const DEFAULT_MAX_TOKEN_LIFETIME_SECONDS: u64 = 300;
/// Upper bound for outbound authorization requests.
const DEFAULT_TIMEOUT_MS: u64 = 2_000;
/// Header used for Praxis's caller JWT-SVID at downstream Agents.
const SPIFFE_JWT_SVID_HEADER: &str = "x-spiffe-jwt-svid";
/// Deserialized workflow delegation configuration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegationConfig {
    /// HTTPS OAuth token endpoint.
    token_url: String,
    /// HTTPS OAuth token introspection endpoint.
    introspection_url: String,
    /// Praxis confidential OAuth client used by the extension.
    requester_client_id: String,
    /// Environment variable containing that client's OAuth secret.
    requester_client_secret_env: Option<String>,
    /// JWT-SVID audience used for Federated Client Authentication.
    requester_client_assertion_audience: Option<String>,
    /// Audience for the renewable workflow authorization.
    continuation_audience: String,
    /// Explicit acknowledgement that the in-memory `PoC` stores lose state on restart.
    test_only_in_memory_storage: bool,
    /// Trusted namespace paired with PPE's subject-only identity projection.
    #[serde(default)]
    authenticated_identity_namespace: Option<String>,
    /// Operation-specific principals authorized to use the delegation API.
    #[serde(default)]
    principal_policy: PrincipalPolicyConfig,
    /// Optional inbound JWT-SVID authentication for the MAS proxy compatibility profile.
    #[serde(default)]
    workload_auth: Option<WorkloadAuthConfig>,
    /// Target cluster policy with OAuth audiences and Praxis-local scopes.
    targets: Vec<TargetConfig>,
    /// Request header carrying the opaque session reference.
    #[serde(default = "default_session_header")]
    session_header: String,
    /// Request header carrying the workflow correlation identifier.
    #[serde(default = "default_workflow_header")]
    workflow_id_header: String,
    /// Request header carrying INITIATE target names.
    #[serde(default = "default_targets_header")]
    targets_header: String,
    /// Request header carrying requested Praxis-local authorization scopes.
    #[serde(default = "default_scope_header")]
    scope_header: String,
    /// Header carrying the separate initiating OAuth subject token.
    #[serde(default = "default_subject_token_header")]
    subject_token_header: String,
    /// Path that accepts INITIATE requests.
    #[serde(default = "default_initiate_path")]
    initiate_path: String,
    /// Path that recovers an existing INITIATE reference.
    #[serde(default = "default_recover_path")]
    recover_path: String,
    /// Path that accepts REVOKE requests.
    #[serde(default = "default_revoke_path")]
    revoke_path: String,
    /// Outbound authorization-server request timeout.
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,
    /// Maximum accepted downstream execution-token lifetime.
    #[serde(default = "default_max_token_lifetime_seconds")]
    max_token_lifetime_seconds: u64,
}

/// Optional inbound workload-authentication settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadAuthConfig {
    /// Exact audience accepted for caller JWT-SVIDs.
    jwt_svid_audience: String,
}

/// Authentication principals assigned to each delegation operation.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalPolicyConfig {
    /// PPE subjects permitted to initiate a delegation.
    #[serde(default)]
    initiators: Vec<String>,
    /// PPE subjects permitted to acquire target tokens.
    #[serde(default)]
    executors: Vec<String>,
    /// PPE subjects permitted to revoke a delegation.
    #[serde(default)]
    revokers: Vec<String>,
}

/// Build the operation policy from a trusted PPE identity namespace.
fn build_principal_policy(
    namespace: Option<&str>,
    config: PrincipalPolicyConfig,
) -> Result<PrincipalPolicy, FilterError> {
    if config.initiators.is_empty() || config.executors.is_empty() || config.revokers.is_empty() {
        return Err("workflow_delegation: principal_policy requires initiators, executors, and revokers".into());
    }
    let Some(namespace) = namespace else {
        return Err("workflow_delegation: authenticated_identity_namespace is required for principal_policy".into());
    };
    let policy = PrincipalPolicy::new(
        principal_ids(namespace, "initiators", config.initiators)?,
        principal_ids(namespace, "executors", config.executors)?,
        principal_ids(namespace, "revokers", config.revokers)?,
    );
    policy.validate().map_err(|_error| -> FilterError {
        "workflow_delegation: principal_policy contains invalid operation principals".into()
    })?;
    Ok(policy)
}

/// Validate and namespace the configured subject IDs for one operation.
fn principal_ids(namespace: &str, field: &str, subjects: Vec<String>) -> Result<Vec<PrincipalId>, FilterError> {
    let distinct: HashSet<&str> = subjects.iter().map(String::as_str).collect();
    if subjects.len() != distinct.len()
        || subjects.iter().any(|subject| {
            subject.is_empty()
                || subject.trim() != subject
                || subject.len() > MAX_CONTEXT_VALUE_BYTES
                || subject.bytes().any(|byte| byte.is_ascii_whitespace())
        })
    {
        return Err(
            format!("workflow_delegation: principal_policy.{field} contains an invalid or duplicate subject").into(),
        );
    }
    Ok(subjects
        .into_iter()
        .map(|subject| PrincipalId::new(namespace.to_owned(), subject))
        .collect())
}

/// Per-target OAuth policy.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetConfig {
    /// Praxis cluster selected by the router.
    cluster: String,
    /// OAuth audience requested for that cluster.
    audience: String,
    /// JWT-SVID audience accepted by the target workload.
    #[serde(default)]
    workload_jwt_svid_audience: Option<String>,
    /// Least-privilege scopes used when ACQUIRE omits a requested scope list.
    #[serde(default)]
    default_scopes: Vec<String>,
    /// Praxis-local scopes permitted for the target.
    allowed_scopes: Vec<String>,
}

/// In-process Workflow Delegation Session runtime.
///
/// Session lifecycle state is accessed through storage traits and renewable
/// secrets are held separately from session metadata. The factory's supplied
/// stores are test-only and restart-destructive; durable storage backends can
/// be installed through the `DelegationManager` constructor.
pub struct WorkflowDelegationFilter {
    /// Extension-owned pooled OAuth transport, initialized on first authorized use.
    client: OnceLock<SubRequestClient>,
    /// Manager that implements the lifecycle and storage policy.
    manager: DelegationManager,
    /// Namespace for identities published by PPE.
    authenticated_identity_namespace: Option<String>,
    /// Optional caller JWT-SVID validator. It authenticates the caller but grants no lifecycle permission.
    workload_authenticator: Option<std::sync::Arc<dyn crate::workload_auth::WorkloadAuthenticator>>,
    /// Mints a target-audience SPIFFE JWT-SVID for the downstream Agent.
    workload_token_provider: std::sync::Arc<dyn WorkloadTokenProvider>,
    /// Target audiences and scope ceilings.
    targets: HashMap<String, TargetPolicy>,
    /// JWT-SVID audiences requested for each downstream workload.
    target_workload_svid_audiences: HashMap<String, String>,
    /// Audience used for the renewable workflow authorization.
    continuation_audience: String,
    /// Header used to read the session identifier.
    session_header: HeaderName,
    /// Header used to read the workflow identifier.
    workflow_id_header: HeaderName,
    /// Header used to read requested INITIATE targets.
    targets_header: HeaderName,
    /// Header used to read requested Praxis-local scopes.
    scope_header: HeaderName,
    /// Header carrying INITIATE's separate OAuth subject token.
    subject_token_header: HeaderName,
    /// Path reserved for session initialization.
    initiate_path: String,
    /// Path reserved for reference recovery.
    recover_path: String,
    /// Path reserved for session revocation.
    revoke_path: String,
}

/// Default header carrying the opaque delegation-session reference.
fn default_session_header() -> String {
    "x-workflow-delegation-session".to_owned()
}

/// Default header carrying the workflow correlation identifier.
fn default_workflow_header() -> String {
    "x-workflow-id".to_owned()
}

/// Default header carrying the target list requested at INITIATE.
fn default_targets_header() -> String {
    "x-workflow-targets".to_owned()
}

/// Default header carrying the requested Praxis-local scope set.
fn default_scope_header() -> String {
    "x-workflow-scope".to_owned()
}

/// Default header carrying the initiating OAuth subject token separately from
/// the caller's JWT-SVID Authorization header.
fn default_subject_token_header() -> String {
    "x-workflow-subject-token".to_owned()
}

/// Default path for creating a workflow delegation session.
fn default_initiate_path() -> String {
    "/_praxis/delegations/initiate".to_owned()
}

/// Default path for recovering an existing workflow delegation reference.
fn default_recover_path() -> String {
    "/_praxis/delegations/recover".to_owned()
}

/// Default path for revoking a workflow delegation session.
fn default_revoke_path() -> String {
    "/_praxis/delegations/revoke".to_owned()
}

/// Default authorization-server request timeout.
fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

/// Default maximum execution-token lifetime.
fn default_max_token_lifetime_seconds() -> u64 {
    DEFAULT_MAX_TOKEN_LIFETIME_SECONDS
}

/// Validate the trusted namespace paired with PPE's subject-only projection.
fn validate_authenticated_identity_namespace(namespace: Option<String>) -> Result<Option<String>, FilterError> {
    if namespace.as_deref().is_some_and(|value| {
        value.is_empty()
            || value.trim() != value
            || value.len() > MAX_CONTEXT_VALUE_BYTES
            || value.bytes().any(|byte| byte.is_ascii_whitespace())
    }) {
        return Err("workflow_delegation: authenticated_identity_namespace must be a non-empty token".into());
    }
    Ok(namespace)
}

impl WorkflowDelegationFilter {
    /// Reuse a bounded connection pool without requiring host pipeline extensions.
    fn authorization_client(&self) -> &SubRequestClient {
        self.client.get_or_init(|| {
            praxis_tls::provider::install();
            SubRequestClient::with_max_response_bytes(SubRequestConnector::new(16, Some(32)), 16_384)
        })
    }

    /// Build a filter around a manager with caller-supplied storage backends.
    ///
    /// This constructor uses the default context headers and control paths.
    /// Applications that register a custom filter factory can use it with
    /// durable stores without changing the lifecycle handler.
    pub fn with_manager(
        manager: DelegationManager,
        targets: HashMap<String, TargetPolicy>,
        continuation_audience: String,
    ) -> Self {
        let target_workload_svid_audiences = targets.keys().map(|target| (target.clone(), target.clone())).collect();
        Self {
            client: OnceLock::new(),
            manager,
            authenticated_identity_namespace: None,
            workload_authenticator: None,
            workload_token_provider: std::sync::Arc::new(SpiffeWorkloadApiTokenProvider::new()),
            targets,
            target_workload_svid_audiences,
            continuation_audience,
            session_header: HeaderName::from_static("x-workflow-delegation-session"),
            workflow_id_header: HeaderName::from_static("x-workflow-id"),
            targets_header: HeaderName::from_static("x-workflow-targets"),
            scope_header: HeaderName::from_static("x-workflow-scope"),
            subject_token_header: HeaderName::from_static("x-workflow-subject-token"),
            initiate_path: default_initiate_path(),
            recover_path: default_recover_path(),
            revoke_path: default_revoke_path(),
        }
    }

    /// Set the trusted namespace paired with identities published by PPE.
    ///
    /// # Errors
    ///
    /// Returns an error when the namespace is empty, too long, or contains whitespace.
    pub fn with_authenticated_identity_namespace<Namespace>(mut self, namespace: Namespace) -> Result<Self, FilterError>
    where
        Namespace: Into<String>,
    {
        self.authenticated_identity_namespace = validate_authenticated_identity_namespace(Some(namespace.into()))?;
        Ok(self)
    }

    /// Enable optional inbound JWT-SVID authentication for the MAS proxy compatibility profile.
    #[must_use]
    pub fn with_workload_authenticator(
        mut self,
        authenticator: std::sync::Arc<dyn crate::workload_auth::WorkloadAuthenticator>,
    ) -> Self {
        self.workload_authenticator = Some(authenticator);
        self
    }

    /// Replace the outbound Workload API provider, for example in an embedded host or a test.
    #[must_use]
    pub fn with_workload_token_provider(mut self, provider: std::sync::Arc<dyn WorkloadTokenProvider>) -> Self {
        self.workload_token_provider = provider;
        self
    }

    /// Build the extension from YAML and create the explicitly test-only stores.
    ///
    /// # Errors
    ///
    /// Returns an error when configuration is invalid or the RHBK client
    /// settings cannot be constructed.
    #[expect(
        clippy::too_many_lines,
        reason = "factory validates and assembles one cohesive extension configuration"
    )]
    pub fn from_config(config: &serde_yaml::Value) -> Result<Box<dyn HttpFilter>, FilterError> {
        let config: DelegationConfig = parse_filter_config("workflow_delegation", config)?;
        if !config.test_only_in_memory_storage {
            return Err("workflow_delegation: this PoC build requires test_only_in_memory_storage: true".into());
        }
        validate_limits(config.timeout_ms, config.max_token_lifetime_seconds)?;
        validate_control_paths(&config.initiate_path, &config.recover_path, &config.revoke_path)?;
        let session_header = validate_context_header("session_header", &config.session_header)?;
        let workflow_id_header = validate_context_header("workflow_id_header", &config.workflow_id_header)?;
        let targets_header = validate_context_header("targets_header", &config.targets_header)?;
        let scope_header = validate_context_header("scope_header", &config.scope_header)?;
        let subject_token_header = validate_context_header("subject_token_header", &config.subject_token_header)?;
        let context_headers = [
            &session_header,
            &workflow_id_header,
            &targets_header,
            &scope_header,
            &subject_token_header,
        ];
        if context_headers.iter().enumerate().any(|(index, header)| {
            context_headers
                .iter()
                .skip(index.saturating_add(1))
                .any(|remaining| remaining == header)
        }) {
            return Err("workflow_delegation: context headers must be distinct".into());
        }
        let authenticated_identity_namespace =
            validate_authenticated_identity_namespace(config.authenticated_identity_namespace)?;
        if authenticated_identity_namespace.is_none() {
            return Err("workflow_delegation: authenticated_identity_namespace is required".into());
        }
        let principal_policy =
            build_principal_policy(authenticated_identity_namespace.as_deref(), config.principal_policy)?;
        let workload_authenticator = match config.workload_auth {
            Some(workload_auth) => {
                let audience = workload_auth.jwt_svid_audience;
                if audience.is_empty()
                    || audience.trim() != audience
                    || audience.bytes().any(|byte| byte.is_ascii_whitespace())
                {
                    return Err(
                        "workflow_delegation: workload_auth.jwt_svid_audience must be a non-empty audience".into(),
                    );
                }
                let authenticator: std::sync::Arc<dyn crate::workload_auth::WorkloadAuthenticator> =
                    std::sync::Arc::new(SpiffeWorkloadApiAuthenticator::new(audience));
                Some(authenticator)
            },
            None => None,
        };
        let (targets, target_workload_svid_audiences) = validate_targets(config.targets)?;
        let secret_env = config
            .requester_client_secret_env
            .as_deref()
            .filter(|value| !value.trim().is_empty());
        let assertion_audience = config
            .requester_client_assertion_audience
            .as_deref()
            .filter(|value| !value.trim().is_empty());
        if config.continuation_audience != config.requester_client_id
            || config.requester_client_id.trim() != config.requester_client_id
            || config
                .requester_client_id
                .bytes()
                .any(|byte| byte.is_ascii_whitespace())
            || secret_env.is_some() == assertion_audience.is_some()
            || assertion_audience.is_some_and(|audience| !audience.starts_with("https://"))
        {
            return Err(
                "workflow_delegation: continuation_audience must equal requester_client_id and exactly one valid client authentication method is required"
                    .into(),
            );
        }
        let client_authentication = match (secret_env, assertion_audience) {
            (Some(env_name), None) => {
                let client_secret = std::env::var(env_name).unwrap_or_default();
                if client_secret.is_empty() {
                    tracing::warn!(
                        "workflow_delegation client secret is unavailable; RHBK operations will fail closed"
                    );
                }
                crate::rhbk::RhbkClientAuthentication::ClientSecret(SecretString::new(client_secret.into()))
            },
            (None, Some(audience)) => crate::rhbk::RhbkClientAuthentication::FederatedJwt {
                audience: audience.to_owned(),
            },
            _ => return Err("workflow_delegation: configure exactly one client authentication method".into()),
        };
        let authorization_server: std::sync::Arc<dyn AuthorizationServer> = std::sync::Arc::new(
            RhbkAuthorizationServer::new(
                config.token_url,
                config.introspection_url,
                config.requester_client_id,
                client_authentication,
                Duration::from_millis(config.timeout_ms),
            )
            .map_err(|_error| -> FilterError {
                "workflow_delegation: invalid authorization-server configuration".into()
            })?,
        );
        let (session_store, credential_store) = in_memory_stores();
        let manager = DelegationManager::new_with_principal_policy(
            session_store,
            credential_store,
            std::sync::Arc::clone(&authorization_server),
            targets.clone(),
            config.max_token_lifetime_seconds,
            principal_policy,
        );
        tracing::warn!(
            "workflow_delegation is using test-only in-memory stores; restart or pipeline reload loses sessions"
        );
        Ok(Box::new(Self {
            client: OnceLock::new(),
            manager,
            authenticated_identity_namespace,
            workload_authenticator,
            workload_token_provider: std::sync::Arc::new(SpiffeWorkloadApiTokenProvider::new()),
            targets,
            target_workload_svid_audiences,
            continuation_audience: config.continuation_audience,
            session_header,
            workflow_id_header,
            targets_header,
            scope_header,
            subject_token_header,
            initiate_path: config.initiate_path,
            recover_path: config.recover_path,
            revoke_path: config.revoke_path,
        }))
    }

    /// Process the INITIATE control path and return only the opaque session ID.
    #[expect(
        clippy::too_many_lines,
        reason = "INITIATE validates request context and maps one lifecycle result"
    )]
    async fn initiate(&self, ctx: &HttpFilterContext<'_>, authenticated_principal: PrincipalId) -> FilterAction {
        let Some(workflow_id) = request_context_value(ctx, &self.workflow_id_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let Some(allowed_targets) = requested_targets(ctx, &self.targets_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let Some(requested_scopes) = requested_scopes(ctx, &self.scope_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let Some(initiating_access_token) = secret_request_header(ctx, &self.subject_token_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let client = self.authorization_client();
        let request = InitiateRequest {
            workflow_id,
            authenticated_principal,
            initiating_access_token,
            allowed_targets,
            requested_scopes,
        };
        match self
            .manager
            .initiate(client, request, self.continuation_audience.clone())
            .await
        {
            Ok(result) => {
                let body = serde_json::json!({
                    "delegation_session_id": result.delegation_session_id.as_str(),
                })
                .to_string();
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                FilterAction::TerminalResponse(Box::new(
                    TerminalResponse::new(201).with_headers(headers).with_body(body),
                ))
            },
            Err(error) => reject_delegation_error(error),
        }
    }

    /// Recover an existing reference without accepting an OAuth subject token.
    #[expect(
        clippy::too_many_lines,
        reason = "RECOVER validates context and maps one read-only lifecycle result"
    )]
    async fn recover(&self, ctx: &HttpFilterContext<'_>, authenticated_principal: PrincipalId) -> FilterAction {
        let Some(workflow_id) = request_context_value(ctx, &self.workflow_id_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let Some(allowed_targets) = requested_targets(ctx, &self.targets_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let Some(requested_scopes) = requested_scopes(ctx, &self.scope_header) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let request = RecoverRequest {
            workflow_id,
            authenticated_principal,
            allowed_targets,
            requested_scopes,
        };
        match self.manager.recover(request).await {
            Ok(result) => {
                let body = serde_json::json!({
                    "delegation_session_id": result.delegation_session_id.as_str(),
                })
                .to_string();
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                FilterAction::TerminalResponse(Box::new(
                    TerminalResponse::new(200).with_headers(headers).with_body(body),
                ))
            },
            Err(error) => reject_delegation_error(error),
        }
    }

    /// Process the REVOKE control path.
    async fn revoke(&self, ctx: &HttpFilterContext<'_>, authenticated_principal: PrincipalId) -> FilterAction {
        let (Some(session_id), Some(workflow_id)) = (
            request_context_value(ctx, &self.session_header),
            request_context_value(ctx, &self.workflow_id_header),
        ) else {
            return FilterAction::Reject(Rejection::status(400));
        };
        let request = RevokeRequest {
            delegation_session_id: DelegationSessionId::new(session_id),
            workflow_id,
            authenticated_principal,
        };
        match self.manager.revoke(request).await {
            Ok(()) => {
                let mut headers = HeaderMap::new();
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                FilterAction::TerminalResponse(Box::new(TerminalResponse::new(204).with_headers(headers)))
            },
            Err(error) => reject_delegation_error(error),
        }
    }

    /// Acquire and inject the routed target's short-lived token.
    #[expect(
        clippy::too_many_lines,
        reason = "ACQUIRE performs ordered policy checks and request injection"
    )]
    async fn acquire(
        &self,
        ctx: &mut HttpFilterContext<'_>,
        authenticated_principal: PrincipalId,
        ppe_authenticated: bool,
    ) -> Result<FilterAction, FilterError> {
        let Some(target) = ctx.cluster.as_deref().map(str::to_owned) else {
            return Ok(FilterAction::Reject(Rejection::status(403)));
        };
        if !self.targets.contains_key(&target) {
            return Ok(FilterAction::Reject(Rejection::status(403)));
        }
        let (Some(session_id), Some(workflow_id)) = (
            request_context_value(ctx, &self.session_header),
            request_context_value(ctx, &self.workflow_id_header),
        ) else {
            return Ok(FilterAction::Reject(Rejection::status(400)));
        };
        if !ppe_authenticated {
            return Ok(FilterAction::Reject(Rejection::status(403)));
        }
        let client = self.authorization_client();
        let scope_header_present = ctx.request.headers.contains_key(&self.scope_header);
        let supplied_scopes = scope_header_present
            .then(|| requested_scopes(ctx, &self.scope_header))
            .flatten();
        let Some(requested_scopes) =
            resolve_acquire_scopes(self.targets.get(&target), scope_header_present, supplied_scopes)
        else {
            return Ok(FilterAction::Reject(Rejection::status(400)));
        };
        let request = AcquireRequest {
            delegation_session_id: DelegationSessionId::new(session_id),
            workflow_id: workflow_id.clone(),
            target: target.clone(),
            requested_scopes,
            authenticated_principal,
        };
        let credential = match self.manager.acquire(client, request).await {
            Ok(credential) => credential,
            Err(error) => return Ok(reject_delegation_error(error)),
        };
        let authorization = credential.authorization_header()?;
        let Some(workload_svid_audience) = self.target_workload_svid_audiences.get(&target) else {
            return Ok(FilterAction::Reject(Rejection::status(403)));
        };
        let workload_svid = match self
            .workload_token_provider
            .fetch_jwt_svid(workload_svid_audience)
            .await
        {
            Ok(token) if is_valid_jwt_svid(secrecy::ExposeSecret::expose_secret(&token)) => token,
            Ok(_) | Err(WorkloadTokenError::Unavailable) => {
                return Ok(FilterAction::Reject(Rejection::status(503)));
            },
        };
        let mut workload_svid_header = HeaderValue::from_str(secrecy::ExposeSecret::expose_secret(&workload_svid))
            .map_err(|_error| -> FilterError { "workflow_delegation: invalid outbound SPIFFE JWT-SVID".into() })?;
        workload_svid_header.set_sensitive(true);
        ctx.request_headers_to_remove.push(self.session_header.clone());
        ctx.request_headers_to_remove.push(self.workflow_id_header.clone());
        ctx.request_headers_to_remove.push(self.targets_header.clone());
        ctx.request_headers_to_remove.push(self.scope_header.clone());
        ctx.request_headers_to_remove.push(self.subject_token_header.clone());
        ctx.request_headers_to_remove
            .push(HeaderName::from_static(SPIFFE_JWT_SVID_HEADER));
        ctx.request_headers_to_remove.push(header::AUTHORIZATION);
        ctx.request_headers_to_set.push((header::AUTHORIZATION, authorization));
        ctx.request_headers_to_set
            .push((HeaderName::from_static(SPIFFE_JWT_SVID_HEADER), workload_svid_header));
        ctx.set_metadata("workflow_delegation.applied", "true");
        ctx.set_metadata("workflow_delegation.workflow_id", workflow_id);
        ctx.set_metadata("workflow_delegation.target", target);
        Ok(FilterAction::Continue)
    }

    /// Resolve the caller identity and distinguish lifecycle authorization from compatibility authentication.
    async fn authenticate_request(&self, ctx: &HttpFilterContext<'_>) -> Result<(PrincipalId, bool), FilterAction> {
        if let Some(identity) = ctx.extensions.get::<AuthenticatedIdentity>() {
            let Some(namespace) = self.authenticated_identity_namespace.as_deref() else {
                return Err(FilterAction::Reject(Rejection::status(401)));
            };
            return Ok((
                PrincipalId::new(namespace.to_owned(), identity.subject_id().to_owned()),
                true,
            ));
        }
        let Some(authenticator) = &self.workload_authenticator else {
            return Err(FilterAction::Reject(Rejection::status(401)));
        };
        let Some(credential) = workload_bearer(ctx) else {
            return Err(FilterAction::Reject(Rejection::status(401)));
        };
        let workload = match authenticator.authenticate(credential).await {
            Ok(workload) => workload,
            Err(crate::workload_auth::WorkloadAuthError::InvalidCredential) => {
                return Err(FilterAction::Reject(Rejection::status(401)));
            },
            Err(crate::workload_auth::WorkloadAuthError::Unavailable) => {
                return Err(FilterAction::Reject(Rejection::status(503)));
            },
        };
        Ok((PrincipalId::new("spiffe", workload.spiffe_id().to_string()), false))
    }
}

#[async_trait]
impl HttpFilter for WorkflowDelegationFilter {
    fn name(&self) -> &'static str {
        "workflow_delegation"
    }

    #[expect(
        clippy::too_many_lines,
        reason = "request routing dispatches three operation-specific control paths"
    )]
    async fn on_request(&self, ctx: &mut HttpFilterContext<'_>) -> Result<FilterAction, FilterError> {
        let (authenticated_principal, ppe_authenticated) = match self.authenticate_request(ctx).await {
            Ok(identity) => identity,
            Err(rejection) => return Ok(rejection),
        };
        let path = ctx.request.uri.path();
        if path == self.initiate_path {
            if !ppe_authenticated {
                return Ok(FilterAction::Reject(Rejection::status(403)));
            }
            return Ok(if ctx.request.method == Method::POST {
                self.initiate(ctx, authenticated_principal).await
            } else {
                FilterAction::Reject(Rejection::status(405))
            });
        }
        if path == self.recover_path {
            if !ppe_authenticated {
                return Ok(FilterAction::Reject(Rejection::status(403)));
            }
            return Ok(if ctx.request.method == Method::POST {
                self.recover(ctx, authenticated_principal).await
            } else {
                FilterAction::Reject(Rejection::status(405))
            });
        }
        if path == self.revoke_path {
            if !ppe_authenticated {
                return Ok(FilterAction::Reject(Rejection::status(403)));
            }
            return Ok(if ctx.request.method == Method::POST {
                self.revoke(ctx, authenticated_principal).await
            } else {
                FilterAction::Reject(Rejection::status(405))
            });
        }
        self.acquire(ctx, authenticated_principal, ppe_authenticated).await
    }

    async fn on_response(&self, ctx: &mut HttpFilterContext<'_>) -> Result<FilterAction, FilterError> {
        if ctx.get_metadata("workflow_delegation.applied") == Some("true") {
            let removed = ctx.response_header.as_mut().is_some_and(|response| {
                let authorization_removed = response.headers.remove(header::AUTHORIZATION).is_some();
                let workload_svid_removed = response
                    .headers
                    .remove(HeaderName::from_static(SPIFFE_JWT_SVID_HEADER))
                    .is_some();
                authorization_removed || workload_svid_removed
            });
            ctx.response_headers_modified |= removed;
        }
        Ok(FilterAction::Continue)
    }
}

/// Validate header names used for trusted session context.
fn validate_context_header(field: &str, value: &str) -> Result<HeaderName, FilterError> {
    let header = HeaderName::from_bytes(value.as_bytes())
        .map_err(|error| -> FilterError { format!("workflow_delegation: invalid {field}: {error}").into() })?;
    if praxis_core::reserved_headers::is_reserved(header.as_str())
        || header == header::AUTHORIZATION
        || header.as_str() == SPIFFE_JWT_SVID_HEADER
        || header.as_str().len() > 128
    {
        return Err(format!("workflow_delegation: {field} must be a non-reserved context header").into());
    }
    Ok(header)
}

/// Ensure control paths are distinct absolute paths without query or fragment.
fn validate_control_paths(initiate: &str, recover: &str, revoke: &str) -> Result<(), FilterError> {
    let valid = |path: &str| {
        path.starts_with('/') && path.len() <= 512 && !path.contains('?') && !path.contains('#') && path != "/"
    };
    let paths = [initiate, recover, revoke];
    if paths.iter().any(|path| !valid(path))
        || paths
            .iter()
            .enumerate()
            .any(|(index, path)| paths.iter().skip(index.saturating_add(1)).any(|other| path == other))
    {
        return Err(
            "workflow_delegation: initiate_path, recover_path, and revoke_path must be distinct absolute paths".into(),
        );
    }
    Ok(())
}

/// Validate configured request and credential lifetime bounds.
fn validate_limits(timeout_ms: u64, max_lifetime_seconds: u64) -> Result<(), FilterError> {
    if timeout_ms == 0 || timeout_ms > 30_000 {
        return Err("workflow_delegation: timeout_ms must be between 1 and 30000".into());
    }
    if max_lifetime_seconds == 0 || max_lifetime_seconds > 86_400 {
        return Err("workflow_delegation: max_token_lifetime_seconds must be between 1 and 86400".into());
    }
    Ok(())
}

/// Validate target audiences and normalize Praxis-local target scope policy.
#[expect(
    clippy::too_many_lines,
    reason = "target validation builds one normalized policy map"
)]
#[expect(
    clippy::type_complexity,
    reason = "target validation returns policy and workload audience maps together"
)]
fn validate_targets(
    configs: Vec<TargetConfig>,
) -> Result<(HashMap<String, TargetPolicy>, HashMap<String, String>), FilterError> {
    if configs.is_empty() {
        return Err("workflow_delegation: targets must not be empty".into());
    }
    let mut targets = HashMap::with_capacity(configs.len());
    let mut workload_svid_audiences = HashMap::with_capacity(configs.len());
    for config in configs {
        let default_scopes = validate_configured_scopes(config.default_scopes)?;
        let allowed_scopes = validate_configured_scopes(config.allowed_scopes)?;
        let workload_svid_audience = config
            .workload_jwt_svid_audience
            .unwrap_or_else(|| config.cluster.clone());
        if config.cluster.trim().is_empty()
            || config.cluster.trim() != config.cluster
            || config.audience.trim().is_empty()
            || config.audience.bytes().any(|byte| byte.is_ascii_whitespace())
            || workload_svid_audience.trim().is_empty()
            || workload_svid_audience.trim() != workload_svid_audience
            || workload_svid_audience.bytes().any(|byte| byte.is_ascii_whitespace())
            || allowed_scopes.is_empty()
            || default_scopes.iter().any(|scope| !allowed_scopes.contains(scope))
        {
            return Err(
                "workflow_delegation: target requires an audience and defaults contained in allowed_scopes".into(),
            );
        }
        if targets
            .insert(
                config.cluster.clone(),
                TargetPolicy {
                    audience: config.audience,
                    default_scopes,
                    allowed_scopes,
                },
            )
            .is_some()
        {
            return Err(format!("workflow_delegation: duplicate target cluster '{}'", config.cluster).into());
        }
        workload_svid_audiences.insert(config.cluster.clone(), workload_svid_audience);
    }
    Ok((targets, workload_svid_audiences))
}

/// Validate a configured target scope list as unique, non-empty tokens.
fn validate_configured_scopes(scopes: Vec<String>) -> Result<Vec<String>, FilterError> {
    if scopes.iter().any(|scope| !valid_oauth_scope(scope)) {
        return Err("workflow_delegation: target scope lists must contain valid scope tokens".into());
    }
    let unique_scopes: HashSet<&str> = scopes.iter().map(String::as_str).collect();
    if unique_scopes.len() != scopes.len() {
        return Err("workflow_delegation: target scope values must be unique".into());
    }
    Ok(scopes)
}

/// Resolve an omitted ACQUIRE scope header to the target's minimal defaults.
fn resolve_acquire_scopes(
    policy: Option<&TargetPolicy>,
    scope_header_present: bool,
    supplied: Option<Vec<String>>,
) -> Option<Vec<String>> {
    let policy = policy?;
    match (scope_header_present, supplied) {
        (true, Some(scopes)) => Some(scopes),
        (false, None) if !policy.default_scopes.is_empty() => Some(policy.default_scopes.clone()),
        _ => None,
    }
}

/// Validate one RFC 6749 scope-token value.
fn valid_oauth_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope
            .bytes()
            .all(|byte| byte == 0x21 || (0x23..=0x5B).contains(&byte) || (0x5D..=0x7E).contains(&byte))
}

/// Read a bounded, non-empty workflow or session reference.
fn request_context_value(ctx: &HttpFilterContext<'_>, name: &HeaderName) -> Option<String> {
    let mut values = ctx.request.headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
        .filter(|value| !value.trim().is_empty() && value.len() <= MAX_CONTEXT_VALUE_BYTES)
        .map(str::to_owned)
}

/// Parse a comma-separated list of target cluster names from INITIATE.
fn requested_targets(ctx: &HttpFilterContext<'_>, name: &HeaderName) -> Option<Vec<String>> {
    let value = request_context_value(ctx, name)?;
    let values: Vec<String> = value.split(',').map(str::trim).map(str::to_owned).collect();
    valid_context_list(&values).then_some(values)
}

/// Parse a space-separated Praxis-local scope list.
fn requested_scopes(ctx: &HttpFilterContext<'_>, name: &HeaderName) -> Option<Vec<String>> {
    let value = request_context_value(ctx, name)?;
    let values: Vec<String> = value.split_ascii_whitespace().map(str::to_owned).collect();
    valid_context_list(&values).then_some(values)
}

/// Bound a context list and reject empty values and duplicates.
fn valid_context_list(values: &[String]) -> bool {
    let distinct: HashSet<&str> = values.iter().map(String::as_str).collect();
    !values.is_empty()
        && values.len() <= 32
        && values.len() == distinct.len()
        && values
            .iter()
            .all(|value| !value.is_empty() && value.len() <= MAX_CONTEXT_VALUE_BYTES)
}

/// Read exactly one syntactically valid inbound JWT-SVID Bearer credential.
fn workload_bearer(ctx: &HttpFilterContext<'_>) -> Option<SecretString> {
    bearer_header(&ctx.request.headers)
}

/// Read exactly one syntactically valid Bearer value from a header map.
fn bearer_header(headers: &HeaderMap) -> Option<SecretString> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && is_valid_bearer_token(token))
        .then(|| SecretString::new(token.to_owned().into()))
}

/// Validate the RFC 6750 bearer-token character set and non-empty token body.
fn is_valid_bearer_token(token: &str) -> bool {
    let token_body = token.trim_end_matches('=');
    !token_body.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'='))
}

/// Read one non-empty sensitive header without including its value in errors.
fn secret_request_header(ctx: &HttpFilterContext<'_>, name: &HeaderName) -> Option<SecretString> {
    let mut values = ctx.request.headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some()
        || value.is_empty()
        || value.len() > MAX_SUBJECT_TOKEN_BYTES
        || value.bytes().any(|byte| byte.is_ascii_whitespace() || !byte.is_ascii())
    {
        return None;
    }
    Some(SecretString::new(value.to_owned().into()))
}

/// Map internal lifecycle failures to fail-closed HTTP responses.
fn reject_delegation_error(error: DelegationError) -> FilterAction {
    match error {
        DelegationError::Denied => FilterAction::Reject(Rejection::status(403)),
        DelegationError::Unavailable => FilterAction::Reject(Rejection::status(503)),
    }
}

/// Validate the compact JWT shape returned by the SPIFFE Workload API.
fn is_valid_jwt_svid(token: &str) -> bool {
    let mut segments = token.split('.');
    let Some(header) = segments.next() else {
        return false;
    };
    let Some(claims) = segments.next() else {
        return false;
    };
    let Some(signature) = segments.next() else {
        return false;
    };
    segments.next().is_none()
        && [header, claims, signature].iter().all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
}

#[cfg(test)]
#[expect(clippy::allow_attributes, reason = "test-only lint relaxations")]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;
    use secrecy::ExposeSecret as _;

    #[test]
    fn omitted_scope_uses_only_target_default_scopes() {
        let policy = TargetPolicy {
            audience: "agent-c".to_owned(),
            default_scopes: vec!["agent.invoke".to_owned()],
            allowed_scopes: vec!["agent.invoke".to_owned(), "diagnostics.read".to_owned()],
        };
        assert_eq!(
            resolve_acquire_scopes(Some(&policy), false, None),
            Some(vec!["agent.invoke".to_owned()])
        );
        assert_eq!(
            resolve_acquire_scopes(Some(&policy), true, Some(vec!["diagnostics.read".to_owned()])),
            Some(vec!["diagnostics.read".to_owned()])
        );
        let no_default = TargetPolicy {
            default_scopes: Vec::new(),
            ..policy
        };
        assert_eq!(resolve_acquire_scopes(Some(&no_default), false, None), None);
        assert_eq!(
            resolve_acquire_scopes(Some(&no_default), true, Some(vec!["agent.invoke".to_owned()])),
            Some(vec!["agent.invoke".to_owned()])
        );
    }

    #[test]
    fn control_paths_are_distinct_absolute_paths() {
        validate_control_paths(
            "/_praxis/delegations/initiate",
            "/_praxis/delegations/recover",
            "/_praxis/delegations/revoke",
        )
        .expect("default lifecycle paths should be valid");
        assert!(
            validate_control_paths("/initiate", "/initiate", "/revoke").is_err(),
            "recovery must not overlap another control path"
        );
        assert!(
            validate_control_paths("/initiate", "/recover?query=true", "/revoke").is_err(),
            "control paths cannot include queries"
        );
    }

    #[test]
    fn target_defaults_must_be_within_non_empty_allowlist() {
        let target_without_default: TargetConfig =
            serde_yaml::from_str("cluster: agent-c\naudience: agent-c\nallowed_scopes:\n  - agent.invoke\n")
                .expect("default_scopes may be omitted to require an explicit request scope");
        assert!(target_without_default.default_scopes.is_empty());

        let valid_without_default = validate_targets(vec![TargetConfig {
            cluster: "agent-c".to_owned(),
            audience: "agent-c".to_owned(),
            workload_jwt_svid_audience: None,
            default_scopes: Vec::new(),
            allowed_scopes: vec!["agent.invoke".to_owned()],
        }]);
        valid_without_default.expect("empty defaults are valid when callers provide scopes explicitly");

        let default_outside_allowlist = validate_targets(vec![TargetConfig {
            cluster: "agent-c".to_owned(),
            audience: "agent-c".to_owned(),
            workload_jwt_svid_audience: None,
            default_scopes: vec!["diagnostics.read".to_owned()],
            allowed_scopes: vec!["agent.invoke".to_owned()],
        }]);
        default_outside_allowlist.expect_err("a configured default must be in the target allowlist");
    }

    #[test]
    fn workload_bearer_requires_exactly_one_well_formed_bearer_value() {
        let mut headers = HeaderMap::new();
        assert!(bearer_header(&headers).is_none());

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer jwt-svid"));
        assert_eq!(
            bearer_header(&headers).expect("one valid Bearer value").expose_secret(),
            "jwt-svid"
        );

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic credential"));
        assert!(bearer_header(&headers).is_none());

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer token with-space"),
        );
        assert!(bearer_header(&headers).is_none());

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer first"));
        headers.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer second"));
        assert!(bearer_header(&headers).is_none());
    }
}
