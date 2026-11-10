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
    authorization_server::{
        AuthorizationError, AuthorizationServer, EstablishDelegationRequest, RefreshRequest, TargetCredentialRequest,
    },
    session::{DelegationSession, DelegationSessionId, DelegationStatus, ExecutionCredential, PrincipalId},
    store::{CredentialStore, DelegationStore, random_reference},
};

/// Maximum accepted length for an authenticated principal component.
const MAX_PRINCIPAL_COMPONENT_BYTES: usize = 256;

/// Operation-specific principal policy for newly initiated sessions.
#[derive(Clone, Debug, Default)]
pub struct PrincipalPolicy {
    /// Principals permitted to establish new sessions.
    initiators: HashSet<PrincipalId>,
    /// Principals assigned acquisition permission on initiated sessions.
    executors: Vec<PrincipalId>,
    /// Principals assigned revocation permission on initiated sessions.
    revokers: Vec<PrincipalId>,
}

impl PrincipalPolicy {
    /// Create a policy that assigns configured executor and revoker principals
    /// to sessions initiated by one of the configured initiators.
    #[must_use]
    pub fn new<Initiators, Executors, Revokers>(
        initiators: Initiators,
        executors: Executors,
        revokers: Revokers,
    ) -> Self
    where
        Initiators: IntoIterator<Item = PrincipalId>,
        Executors: IntoIterator<Item = PrincipalId>,
        Revokers: IntoIterator<Item = PrincipalId>,
    {
        Self {
            initiators: initiators.into_iter().collect(),
            executors: sorted_unique_principals(executors),
            revokers: sorted_unique_principals(revokers),
        }
    }

    /// Validate that explicit operation roles contain usable principals.
    ///
    /// # Errors
    ///
    /// Returns an error when a configured role is empty or contains an invalid
    /// principal.
    pub fn validate(&self) -> Result<(), PrincipalPolicyError> {
        if self.initiators.is_empty() {
            return Err(PrincipalPolicyError::NoInitiators);
        }
        if self.executors.is_empty() {
            return Err(PrincipalPolicyError::NoExecutors);
        }
        if self.revokers.is_empty() {
            return Err(PrincipalPolicyError::NoRevokers);
        }
        if self
            .initiators
            .iter()
            .chain(self.executors.iter())
            .chain(self.revokers.iter())
            .any(|principal| validate_principal(principal).is_err())
        {
            return Err(PrincipalPolicyError::InvalidPrincipal);
        }
        Ok(())
    }

    /// Return the executor and revoker bindings for one initiating principal.
    fn bindings_for(&self, initiator: &PrincipalId) -> Result<(Vec<PrincipalId>, Vec<PrincipalId>), DelegationError> {
        validate_principal(initiator)?;
        self.validate().map_err(|_error| DelegationError::Denied)?;
        if !self.initiators.contains(initiator) || self.executors.is_empty() || self.revokers.is_empty() {
            return Err(DelegationError::Denied);
        }
        Ok((self.executors.clone(), self.revokers.clone()))
    }
}

/// Invalid operation-specific principal policy.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum PrincipalPolicyError {
    /// At least one configured initiator is required.
    #[error("principal policy must configure at least one initiator")]
    NoInitiators,
    /// At least one configured executor is required.
    #[error("principal policy must configure at least one executor")]
    NoExecutors,
    /// At least one configured revoker is required.
    #[error("principal policy must configure at least one revoker")]
    NoRevokers,
    /// A principal namespace or subject is empty, too long, or contains controls.
    #[error("principal policy contains an invalid principal")]
    InvalidPrincipal,
}

/// Sort and deduplicate configured principals for stable session metadata.
fn sorted_unique_principals(principals: impl IntoIterator<Item = PrincipalId>) -> Vec<PrincipalId> {
    let mut principals: Vec<_> = principals.into_iter().collect();
    principals.sort_unstable();
    principals.dedup();
    principals
}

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
    /// Principal established by the configured authentication adapter.
    pub authenticated_principal: PrincipalId,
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

/// Request to recover an existing workflow delegation reference.
pub struct RecoverRequest {
    /// Workflow correlation identifier used by the original INITIATE.
    pub workflow_id: String,
    /// Principal established by the configured authentication adapter.
    pub authenticated_principal: PrincipalId,
    /// Targets that must match the original INITIATE request.
    pub allowed_targets: Vec<String>,
    /// Praxis-local scopes that must match the original INITIATE request.
    pub requested_scopes: Vec<String>,
}

/// Opaque reference recovered from an existing session.
pub struct RecoverResult {
    /// Existing session lookup reference; it is not a bearer credential.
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
    /// Principal established by the configured authentication adapter.
    pub authenticated_principal: PrincipalId,
}

/// Request to revoke a workflow delegation session.
pub struct RevokeRequest {
    /// Opaque session reference.
    pub delegation_session_id: DelegationSessionId,
    /// Workflow identifier that must match the session.
    pub workflow_id: String,
    /// Principal established by the configured authentication adapter.
    pub authenticated_principal: PrincipalId,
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
    /// Caller policy used to assign operation-specific session principals.
    principal_policy: PrincipalPolicy,
    /// Maximum accepted downstream credential lifetime.
    max_token_lifetime_seconds: u64,
    /// Serializes lifecycle operations globally so refresh-token rotation cannot
    /// be consumed concurrently by two ACQUIRE calls.
    lifecycle_lock: Mutex<()>,
}

impl DelegationManager {
    /// Build a manager with an explicit operation-specific principal policy.
    #[expect(
        clippy::too_many_arguments,
        reason = "this constructor wires the manager's six independent dependencies and policies"
    )]
    pub fn new_with_principal_policy(
        session_store: Arc<dyn DelegationStore>,
        credential_store: Arc<dyn CredentialStore>,
        authorization_server: Arc<dyn AuthorizationServer>,
        targets: HashMap<String, TargetPolicy>,
        max_token_lifetime_seconds: u64,
        principal_policy: PrincipalPolicy,
    ) -> Self {
        Self {
            session_store,
            credential_store,
            authorization_server,
            targets,
            principal_policy,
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
        let (executor_principals, revoker_principals) =
            self.principal_policy.bindings_for(&request.authenticated_principal)?;
        validate_targets(&request.allowed_targets, &self.targets)?;
        let scope_ceiling = scopes_for_targets(&request.allowed_targets, &self.targets)?;
        let scopes = validate_requested_scopes(&request.requested_scopes, &scope_ceiling)?;
        let _guard = self.lifecycle_lock.lock().await;
        if let Some(session) = self
            .session_store
            .get_by_workflow_id(&request.workflow_id)
            .await
            .map_err(|_error| DelegationError::Unavailable)?
        {
            let active = session.status == DelegationStatus::Active
                && session.expires_at.is_none_or(|expires| expires > SystemTime::now());
            let mut allowed_targets = request.allowed_targets.clone();
            allowed_targets.sort_unstable();
            if !active
                || session.workflow_id != request.workflow_id
                || session.initiator_principal != request.authenticated_principal
                || session.executor_principals != executor_principals
                || session.revoker_principals != revoker_principals
                || session.allowed_targets != allowed_targets
                || session.authorization_scope != scopes
            {
                return Err(DelegationError::Denied);
            }
            let retry_subject = self
                .authorization_server
                .inspect_subject(client, request.initiating_access_token)
                .await
                .map_err(|error| match error {
                    AuthorizationError::InvalidResponse => DelegationError::Denied,
                    AuthorizationError::Operation => DelegationError::Unavailable,
                })?;
            if retry_subject != session.root_subject {
                return Err(DelegationError::Denied);
            }
            return Ok(InitiateResult {
                delegation_session_id: session.id,
            });
        }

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
        let mut allowed_targets = request.allowed_targets;
        allowed_targets.sort_unstable();
        let session = DelegationSession {
            id: id.clone(),
            workflow_id: request.workflow_id,
            root_subject: renewable.root_subject,
            initiator_principal: request.authenticated_principal,
            executor_principals,
            revoker_principals,
            status: DelegationStatus::Active,
            authorization_scope: scopes,
            allowed_targets,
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

    /// Recover an existing reference without creating or refreshing a grant.
    ///
    /// The stored OAuth subject remains unchanged. The authenticated initiator
    /// can recover only a session whose immutable workflow, target, and scope
    /// bindings match the original request.
    ///
    /// # Errors
    ///
    /// Returns `Denied` when no active matching session exists and `Unavailable`
    /// when session storage fails.
    #[expect(
        clippy::too_many_lines,
        reason = "RECOVER validates every immutable binding before returning an existing reference"
    )]
    pub async fn recover(&self, request: RecoverRequest) -> Result<RecoverResult, DelegationError> {
        validate_workflow_id(&request.workflow_id)?;
        let (executor_principals, revoker_principals) =
            self.principal_policy.bindings_for(&request.authenticated_principal)?;
        validate_targets(&request.allowed_targets, &self.targets)?;
        let scope_ceiling = scopes_for_targets(&request.allowed_targets, &self.targets)?;
        let scopes = validate_requested_scopes(&request.requested_scopes, &scope_ceiling)?;
        let mut allowed_targets = request.allowed_targets;
        allowed_targets.sort_unstable();

        let _guard = self.lifecycle_lock.lock().await;
        let session = self
            .session_store
            .get_by_workflow_id(&request.workflow_id)
            .await
            .map_err(|_error| DelegationError::Unavailable)?
            .ok_or(DelegationError::Denied)?;
        let active = session.status == DelegationStatus::Active
            && session.expires_at.is_none_or(|expires| expires > SystemTime::now());
        if !active
            || session.workflow_id != request.workflow_id
            || session.initiator_principal != request.authenticated_principal
            || session.executor_principals != executor_principals
            || session.revoker_principals != revoker_principals
            || session.allowed_targets != allowed_targets
            || session.authorization_scope != scopes
        {
            return Err(DelegationError::Denied);
        }

        Ok(RecoverResult {
            delegation_session_id: session.id,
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
        validate_session_executor(&session, &request.workflow_id, &request.authenticated_principal)?;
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
        let mut session = self
            .session_store
            .get(&request.delegation_session_id)
            .await
            .map_err(|_error| DelegationError::Unavailable)?
            .ok_or(DelegationError::Denied)?;
        validate_session_revoker(&session, &request.workflow_id, &request.authenticated_principal)?;
        if session.status == DelegationStatus::Active {
            session.status = DelegationStatus::Revoked;
            self.session_store
                .update(&session)
                .await
                .map_err(|_error| DelegationError::Unavailable)?;
        }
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

/// Verify workflow correlation and executor authorization.
fn validate_session_executor(
    session: &DelegationSession,
    workflow_id: &str,
    authenticated_principal: &PrincipalId,
) -> Result<(), DelegationError> {
    validate_principal(authenticated_principal)?;
    if session.workflow_id != workflow_id || !session.executor_principals.contains(authenticated_principal) {
        return Err(DelegationError::Denied);
    }
    Ok(())
}

/// Verify workflow correlation and revocation authority.
fn validate_session_revoker(
    session: &DelegationSession,
    workflow_id: &str,
    authenticated_principal: &PrincipalId,
) -> Result<(), DelegationError> {
    validate_principal(authenticated_principal)?;
    if session.workflow_id != workflow_id || !session.revoker_principals.contains(authenticated_principal) {
        return Err(DelegationError::Denied);
    }
    Ok(())
}

/// Reject malformed principal components before comparing them with session policy.
fn validate_principal(principal: &PrincipalId) -> Result<(), DelegationError> {
    for component in [principal.namespace(), principal.subject()] {
        if component.trim().is_empty()
            || component.trim() != component
            || component.len() > MAX_PRINCIPAL_COMPONENT_BYTES
            || component.chars().any(char::is_control)
            || component.bytes().any(|byte| byte.is_ascii_whitespace())
        {
            return Err(DelegationError::Denied);
        }
    }
    Ok(())
}
