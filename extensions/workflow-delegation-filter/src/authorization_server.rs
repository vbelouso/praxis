// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Authorization-server-independent delegation operations.

use async_trait::async_trait;
use praxis_core::subrequest::SubRequestClient;
use secrecy::SecretString;
use thiserror::Error;

use crate::session::ExecutionCredential;

/// Authorization-server failure with secret-safe display text.
#[derive(Debug, Error)]
pub enum AuthorizationError {
    /// The server rejected or could not process the OAuth operation.
    #[error("authorization server operation failed")]
    Operation,
    /// The OAuth response was malformed or violated token policy.
    #[error("authorization server returned an invalid credential response")]
    InvalidResponse,
}

/// Request to create renewable authorization from an initiating access token.
pub struct EstablishDelegationRequest {
    /// Short-lived initiating Bearer token; used only during INITIATE.
    pub initiating_access_token: SecretString,
    /// OAuth audience for the renewable workflow authorization.
    pub continuation_audience: String,
}

/// Result of establishing renewable authorization.
pub struct RenewableAuthorization {
    /// Immutable subject obtained from token introspection.
    pub root_subject: String,
    /// Renewable OAuth credential retained only in the credential store.
    pub renewable_credential: SecretString,
}

/// Request to refresh renewable workflow authorization.
pub struct RefreshRequest {
    /// Current renewable credential.
    pub renewable_credential: SecretString,
}

/// Refreshed base access token and an optional rotated renewable credential.
pub struct RenewedAuthorization {
    /// Short-lived access token used as the subject token for target exchange.
    pub access_token: SecretString,
    /// Replacement renewable credential when the server rotates it.
    pub renewable_credential: Option<SecretString>,
}

/// Request for a target-specific short-lived execution credential.
pub struct TargetCredentialRequest {
    /// Fresh base access token obtained from refresh.
    pub base_access_token: SecretString,
    /// OAuth audience configured for the routed target.
    pub audience: String,
}

/// Standard OAuth operations required by a workflow delegation manager.
#[async_trait]
pub trait AuthorizationServer: Send + Sync {
    /// Introspect an active initiating token without creating renewable authorization.
    async fn inspect_subject(
        &self,
        client: &SubRequestClient,
        initiating_access_token: SecretString,
    ) -> Result<String, AuthorizationError>;

    /// Introspect and exchange the initiating token for renewable authorization.
    async fn establish_delegation(
        &self,
        client: &SubRequestClient,
        request: EstablishDelegationRequest,
    ) -> Result<RenewableAuthorization, AuthorizationError>;

    /// Use a renewable credential to obtain a fresh base access token.
    async fn refresh(
        &self,
        client: &SubRequestClient,
        request: RefreshRequest,
    ) -> Result<RenewedAuthorization, AuthorizationError>;

    /// Exchange a base access token for a target-specific short-lived token.
    async fn acquire_for_target(
        &self,
        client: &SubRequestClient,
        request: TargetCredentialRequest,
    ) -> Result<ExecutionCredential, AuthorizationError>;
}
