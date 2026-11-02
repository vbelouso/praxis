// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Workflow session lifecycle orchestration.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::SystemTime,
};

use praxis_core::subrequest::SubRequestClient;
use secrecy::SecretString;
use thiserror::Error;
use tokio::sync::Mutex;

use crate::{
    authorization_server::{AuthorizationServer, EstablishDelegationRequest, RefreshRequest, TargetCredentialRequest},
    session::{DelegationSession, DelegationSessionId, DelegationStatus, ExecutionCredential},
    store::{CredentialStore, DelegationStore, random_reference},
    workload_auth::AuthenticatedWorkload,
};

/// Policy for one configured downstream target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetPolicy {
    /// OAuth audience requested for the target.
    pub audience: String,
    /// Least-privilege scopes used when ACQUIRE omits an explicit scope list.
    pub default_scopes: Vec<String>,
    /// Praxis-local authorization scopes permitted for this target.
    pub allowed_scopes: Vec<String>,
}

/// Request to initiate a new workflow delegation session.
pub struct InitiateRequest {
    /// Workflow correlation identifier.
    pub workflow_id: String,
    /// Workload identity validated by the configured authenticator.
    pub authenticated_workload: AuthenticatedWorkload,
    /// Short-lived token accepted only for this initialization.
    pub initiating_access_token: SecretString,
    /// Targets authorized by the static extension policy.
    pub allowed_targets: Vec<String>,
    /// Praxis-local workflow authorization ceiling requested at INITIATE.
    pub requested_scopes: Vec<String>,
}

/// Opaque result returned from INITIATE.
pub struct InitiateResult {
    /// Session lookup reference; it is not a bearer credential.
    pub delegation_session_id: DelegationSessionId,
}

/// Request to acquire one target-specific credential.
pub struct AcquireRequest {
    /// Opaque session reference.
    pub delegation_session_id: DelegationSessionId,
    /// Workflow identifier that must match the session.
    pub workflow_id: String,
    /// Routed target cluster.
    pub target: String,
    /// Praxis-local scopes requested for this execution.
    pub requested_scopes: Vec<String>,
    /// Workload identity validated by the configured authenticator.
    pub authenticated_workload: AuthenticatedWorkload,
}

/// Request to revoke a workflow delegation session.
pub struct RevokeRequest {
    /// Opaque session reference.
    pub delegation_session_id: DelegationSessionId,
    /// Workflow identifier that must match the session.
    pub workflow_id: String,
    /// Workload identity validated by the configured authenticator.
    pub authenticated_workload: AuthenticatedWorkload,
}

/// Lifecycle failure that does not contain credential material.
#[derive(Clone, Copy, Debug, Error)]
pub enum DelegationError {
    /// Session is unknown, inactive, or caller policy did not match.
    #[error("delegation request denied")]
    Denied,
    /// Authorization server or storage operation failed.
    #[error("delegation service unavailable")]
    Unavailable,
}

/// Owner of workflow session state, policy, and authorization-server calls.
pub struct DelegationManager {
    /// Session metadata backend.
    session_store: Arc<dyn DelegationStore>,
    /// Renewable-secret backend.
    credential_store: Arc<dyn CredentialStore>,
    /// Provider-neutral OAuth authorization operations.
    authorization_server: Arc<dyn AuthorizationServer>,
    /// Per-target audience and scope policy.
    targets: HashMap<String, TargetPolicy>,
    /// Maximum accepted downstream credential lifetime.
    max_token_lifetime_seconds: u64,
    /// Serializes lifecycle operations globally so refresh-token rotation cannot
    /// be consumed concurrently by two ACQUIRE calls.
    lifecycle_lock: Mutex<()>,
}

impl DelegationManager {
    /// Build a manager with explicit stores and authorization-server adapter.
    pub fn new(
        session_store: Arc<dyn DelegationStore>,
        credential_store: Arc<dyn CredentialStore>,
        authorization_server: Arc<dyn AuthorizationServer>,
        targets: HashMap<String, TargetPolicy>,
        max_token_lifetime_seconds: u64,
    ) -> Self {
        Self {
            session_store,
            credential_store,
            authorization_server,
            targets,
            max_token_lifetime_seconds,
            lifecycle_lock: Mutex::new(()),
        }
    }

    /// Establish and store a new workflow delegation session.
    ///
    /// # Errors
    ///
    /// Returns `Denied` for invalid workflow, target, or scope requests and
    /// `Unavailable` when authorization or storage operations fail.
    #[expect(
        clippy::too_many_lines,
        reason = "INITIATE coordinates one transaction across authorization and storage"
    )]
    pub async fn initiate(
        &self,
        client: &SubRequestClient,
        request: InitiateRequest,
        continuation_audience: String,
    ) -> Result<InitiateResult, DelegationError> {
        validate_workflow_id(&request.workflow_id)?;
        validate_targets(&request.allowed_targets, &self.targets)?;
        let scope_ceiling = scopes_for_targets(&request.allowed_targets, &self.targets)?;
        let scopes = validate_requested_scopes(&request.requested_scopes, &scope_ceiling)?;
        let renewable = self
            .authorization_server
            .establish_delegation(
                client,
                EstablishDelegationRequest {
                    initiating_access_token: request.initiating_access_token,
                    continuation_audience,
                },
            )
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        if renewable.root_subject.trim().is_empty() {
            return Err(DelegationError::Unavailable);
        }
        let credential_ref = self
            .credential_store
            .put(renewable.renewable_credential)
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        let id = DelegationSessionId::new(random_reference());
        let session = DelegationSession {
            id: id.clone(),
            workflow_id: request.workflow_id,
            root_subject: renewable.root_subject,
            bound_spiffe_id: request.authenticated_workload.spiffe_id().to_string(),
            status: DelegationStatus::Active,
            authorization_scope: scopes,
            allowed_targets: request.allowed_targets,
            created_at: SystemTime::now(),
            expires_at: None,
            renewable_credential_ref: credential_ref.clone(),
        };
        if self.session_store.create(&session).await.is_err() {
            if self.credential_store.delete(&credential_ref).await.is_err() {
                tracing::warn!("failed to remove renewable credential after session creation failure");
            }
            return Err(DelegationError::Unavailable);
        }
        Ok(InitiateResult {
            delegation_session_id: id,
        })
    }

    /// Refresh authorization internally and acquire a short-lived target token.
    ///
    /// # Errors
    ///
    /// Returns `Denied` when the session or request violates policy and
    /// `Unavailable` when refresh, exchange, storage, or lifetime validation fails.
    #[expect(
        clippy::too_many_lines,
        reason = "ACQUIRE applies ordered lifecycle, policy, rotation, and token checks"
    )]
    pub async fn acquire(
        &self,
        client: &SubRequestClient,
        request: AcquireRequest,
    ) -> Result<ExecutionCredential, DelegationError> {
        let _guard = self.lifecycle_lock.lock().await;
        let mut session = self.load_active_session(&request.delegation_session_id).await?;
        validate_session_caller(
            &session,
            &request.workflow_id,
            request.authenticated_workload.spiffe_id(),
        )?;
        let policy = self
            .targets
            .get(&request.target)
            .filter(|_| session.allowed_targets.iter().any(|target| target == &request.target))
            .ok_or(DelegationError::Denied)?;
        if request.requested_scopes.is_empty()
            || request
                .requested_scopes
                .iter()
                .any(|scope| !policy.allowed_scopes.contains(scope) || !session.authorization_scope.contains(scope))
        {
            return Err(DelegationError::Denied);
        }
        let unique_scopes: HashSet<&str> = request.requested_scopes.iter().map(String::as_str).collect();
        if unique_scopes.len() != request.requested_scopes.len() {
            return Err(DelegationError::Denied);
        }
        let renewable = self
            .credential_store
            .get(&session.renewable_credential_ref)
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        let renewed = self
            .authorization_server
            .refresh(
                client,
                RefreshRequest {
                    renewable_credential: renewable,
                },
            )
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        self.persist_rotated_credential(&mut session, renewed.renewable_credential)
            .await?;
        let credential = self
            .authorization_server
            .acquire_for_target(
                client,
                TargetCredentialRequest {
                    base_access_token: renewed.access_token,
                    audience: policy.audience.clone(),
                },
            )
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        if credential.expires_in_seconds == 0 || credential.expires_in_seconds > self.max_token_lifetime_seconds {
            return Err(DelegationError::Unavailable);
        }
        Ok(credential)
    }

    /// Revoke a session before removing its renewable credential.
    ///
    /// # Errors
    ///
    /// Returns `Denied` for unknown, inactive, or caller-mismatched sessions
    /// and `Unavailable` when storage operations fail.
    pub async fn revoke(&self, request: RevokeRequest) -> Result<(), DelegationError> {
        let _guard = self.lifecycle_lock.lock().await;
        let mut session = self.load_active_session(&request.delegation_session_id).await?;
        validate_session_caller(
            &session,
            &request.workflow_id,
            request.authenticated_workload.spiffe_id(),
        )?;
        session.status = DelegationStatus::Revoked;
        self.session_store
            .update(&session)
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        self.credential_store
            .delete(&session.renewable_credential_ref)
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        Ok(())
    }

    /// Load a present, active, non-expired session.
    async fn load_active_session(&self, id: &DelegationSessionId) -> Result<DelegationSession, DelegationError> {
        let session = self
            .session_store
            .get(id)
            .await
            .map_err(|_error| DelegationError::Unavailable)?
            .ok_or(DelegationError::Denied)?;
        let active = session.status == DelegationStatus::Active
            && session.expires_at.is_none_or(|expires| expires > SystemTime::now());
        active.then_some(session).ok_or(DelegationError::Denied)
    }

    /// Store refresh-token rotation before attempting the target exchange.
    async fn persist_rotated_credential(
        &self,
        session: &mut DelegationSession,
        replacement: Option<SecretString>,
    ) -> Result<(), DelegationError> {
        let Some(replacement) = replacement else {
            return Ok(());
        };
        let old_reference = session.renewable_credential_ref.clone();
        let new_reference = self
            .credential_store
            .put(replacement)
            .await
            .map_err(|_error| DelegationError::Unavailable)?;
        session.renewable_credential_ref = new_reference.clone();
        if self.session_store.update(session).await.is_err() {
            if self.credential_store.delete(&new_reference).await.is_err() {
                tracing::warn!("failed to remove replacement renewable credential after session update failure");
            }
            return Err(DelegationError::Unavailable);
        }
        self.credential_store
            .delete(&old_reference)
            .await
            .map_err(|_error| DelegationError::Unavailable)
    }
}

/// Validate workflow identifiers without interpreting them as authority.
fn validate_workflow_id(workflow_id: &str) -> Result<(), DelegationError> {
    if workflow_id.trim().is_empty() || workflow_id.len() > 256 {
        return Err(DelegationError::Denied);
    }
    Ok(())
}

/// Ensure requested targets are configured, unique, and non-empty.
fn validate_targets(requested: &[String], configured: &HashMap<String, TargetPolicy>) -> Result<(), DelegationError> {
    let distinct: HashSet<&str> = requested.iter().map(String::as_str).collect();
    if requested.is_empty()
        || requested.len() != distinct.len()
        || requested.iter().any(|target| !configured.contains_key(target))
    {
        return Err(DelegationError::Denied);
    }
    Ok(())
}

/// Compute the scope ceiling from the configured targets requested at INITIATE.
fn scopes_for_targets(
    targets: &[String],
    policies: &HashMap<String, TargetPolicy>,
) -> Result<Vec<String>, DelegationError> {
    let scopes: BTreeSet<String> = targets
        .iter()
        .flat_map(|target| {
            policies
                .get(target)
                .into_iter()
                .flat_map(|policy| policy.allowed_scopes.iter().cloned())
        })
        .collect();
    if scopes.is_empty() {
        return Err(DelegationError::Denied);
    }
    Ok(scopes.into_iter().collect())
}

/// Validate a requested scope set against the workflow's configured ceiling.
fn validate_requested_scopes(requested: &[String], ceiling: &[String]) -> Result<Vec<String>, DelegationError> {
    let unique: HashSet<&str> = requested.iter().map(String::as_str).collect();
    if requested.is_empty() || unique.len() != requested.len() || requested.iter().any(|scope| !ceiling.contains(scope))
    {
        return Err(DelegationError::Denied);
    }
    let mut scopes = requested.to_vec();
    scopes.sort_unstable();
    Ok(scopes)
}

/// Verify workflow and authenticated workload ownership.
fn validate_session_caller(
    session: &DelegationSession,
    workflow_id: &str,
    authenticated_spiffe_id: &spiffe::SpiffeId,
) -> Result<(), DelegationError> {
    if session.workflow_id != workflow_id || session.bound_spiffe_id != authenticated_spiffe_id.to_string() {
        return Err(DelegationError::Denied);
    }
    Ok(())
}
