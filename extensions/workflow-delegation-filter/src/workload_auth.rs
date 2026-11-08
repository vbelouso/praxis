// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! SPIFFE JWT-SVID authentication for lifecycle requests.

use std::sync::Arc;

use async_trait::async_trait;
use secrecy::{ExposeSecret as _, SecretString};
use spiffe::{SpiffeId, WorkloadApiClient, WorkloadApiError};
use thiserror::Error;
use tokio::sync::OnceCell;

/// A workload identity validated for the configured Praxis audience.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedWorkload {
    /// SPIFFE identity extracted from a JWT-SVID accepted by Workload API validation.
    spiffe_id: SpiffeId,
}

impl AuthenticatedWorkload {
    /// Construct an authenticated workload result from a parsed SPIFFE ID.
    ///
    /// Implementations of [`WorkloadAuthenticator`] should only construct this
    /// value after validating the presented workload credential.
    #[must_use]
    pub const fn new(spiffe_id: SpiffeId) -> Self {
        Self { spiffe_id }
    }

    /// Return the stable SPIFFE workload principal.
    #[must_use]
    pub const fn spiffe_id(&self) -> &SpiffeId {
        &self.spiffe_id
    }
}

/// Workload authentication failure with no credential material in its display.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum WorkloadAuthError {
    /// The supplied credential is not a valid JWT-SVID for the configured audience.
    #[error("invalid workload credential")]
    InvalidCredential,
    /// The local SPIFFE Workload API is unavailable or misconfigured.
    #[error("workload authentication service unavailable")]
    Unavailable,
}

/// Validates the request's workload credential and returns its SPIFFE identity.
#[async_trait]
pub trait WorkloadAuthenticator: Send + Sync {
    /// Authenticate one short-lived workload credential.
    async fn authenticate(&self, credential: SecretString) -> Result<AuthenticatedWorkload, WorkloadAuthError>;
}

/// Obtains a short-lived JWT-SVID for an outbound workload request.
#[async_trait]
pub trait WorkloadTokenProvider: Send + Sync {
    /// Fetch a JWT-SVID for one exact audience from the local Workload API.
    async fn fetch_jwt_svid(&self, audience: &str) -> Result<SecretString, WorkloadAuthError>;
}

/// SPIFFE Workload API implementation for outbound JWT-SVID acquisition.
pub struct SpiffeWorkloadApiTokenProvider {
    /// Lazily connected client using the standard SPIFFE endpoint environment.
    client: OnceCell<WorkloadApiClient>,
}

impl SpiffeWorkloadApiTokenProvider {
    /// Create a provider that connects lazily to the local Workload API.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            client: OnceCell::const_new(),
        }
    }
}

impl Default for SpiffeWorkloadApiTokenProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl WorkloadTokenProvider for SpiffeWorkloadApiTokenProvider {
    async fn fetch_jwt_svid(&self, audience: &str) -> Result<SecretString, WorkloadAuthError> {
        let client = self
            .client
            .get_or_try_init(WorkloadApiClient::connect_env)
            .await
            .map_err(|_error| WorkloadAuthError::Unavailable)?;
        let token = client
            .fetch_jwt_token([audience], None)
            .await
            .map_err(|_error| WorkloadAuthError::Unavailable)?;
        Ok(SecretString::new(token.into()))
    }
}

/// SPIFFE Workload API implementation using the configured local endpoint.
///
/// The client connects lazily through `SPIFFE_ENDPOINT_SOCKET`, so filter
/// construction remains synchronous while the first authenticated request
/// establishes the gRPC connection.
pub struct SpiffeWorkloadApiAuthenticator {
    /// Exact configured JWT-SVID audience.
    audience: Arc<str>,
    /// Lazily connected client using the standard SPIFFE endpoint environment.
    client: OnceCell<WorkloadApiClient>,
}

impl SpiffeWorkloadApiAuthenticator {
    /// Create an authenticator for one exact JWT-SVID audience.
    #[must_use]
    pub fn new<A>(audience: A) -> Self
    where
        A: Into<Arc<str>>,
    {
        Self {
            audience: audience.into(),
            client: OnceCell::new(),
        }
    }
}

#[async_trait]
impl WorkloadAuthenticator for SpiffeWorkloadApiAuthenticator {
    #[expect(
        clippy::large_stack_frames,
        reason = "the SDK validation method constructs a large asynchronous gRPC future"
    )]
    async fn authenticate(&self, credential: SecretString) -> Result<AuthenticatedWorkload, WorkloadAuthError> {
        let client = self
            .client
            .get_or_try_init(WorkloadApiClient::connect_env)
            .await
            .map_err(|_error| WorkloadAuthError::Unavailable)?;
        let jwt_svid = client
            .validate_jwt_token(&self.audience, credential.expose_secret())
            .await
            .map_err(|error| map_workload_api_error(&error))?;
        Ok(AuthenticatedWorkload::new(jwt_svid.spiffe_id().clone()))
    }
}

/// Map SDK validation failures without exposing token contents or remote details.
fn map_workload_api_error(error: &WorkloadApiError) -> WorkloadAuthError {
    if error.is_invalid_argument()
        || matches!(
            error,
            WorkloadApiError::PermissionDenied(_) | WorkloadApiError::JwtSvid(_)
        )
    {
        WorkloadAuthError::InvalidCredential
    } else {
        WorkloadAuthError::Unavailable
    }
}

#[cfg(test)]
#[expect(clippy::allow_attributes, reason = "test-only lint relaxations")]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]
mod tests {
    use super::*;

    #[test]
    fn parsed_identity_is_retained_as_workload_principal() {
        let id = SpiffeId::new("spiffe://cluster.local/ns/unifai/sa/orchestrator-sa").expect("test SPIFFE ID is valid");
        let workload = AuthenticatedWorkload::new(id.clone());

        assert_eq!(workload.spiffe_id(), &id);
    }

    #[test]
    fn permission_denied_is_a_credential_rejection() {
        assert_eq!(
            map_workload_api_error(&WorkloadApiError::PermissionDenied("invalid JWT-SVID".to_owned())),
            WorkloadAuthError::InvalidCredential
        );
    }

    #[test]
    fn transport_failures_are_service_unavailable() {
        assert_eq!(
            map_workload_api_error(&WorkloadApiError::NoIdentityIssued),
            WorkloadAuthError::Unavailable
        );
    }
}
