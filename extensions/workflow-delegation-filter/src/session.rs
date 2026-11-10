// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Workflow delegation session and credential data models.

use std::time::SystemTime;

use http::{HeaderValue, header::InvalidHeaderValue};
use secrecy::{ExposeSecret as _, SecretString};
use zeroize::Zeroizing;

/// Stable, authentication-provider-neutral identity for a caller.
///
/// The namespace identifies the trusted authentication domain. The subject
/// identifies the principal within that domain.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PrincipalId {
    /// Trusted authentication domain attached by the configured adapter.
    namespace: String,
    /// Stable subject within the namespace.
    subject: String,
}

impl PrincipalId {
    /// Create a principal from its trusted authentication namespace and subject.
    #[must_use]
    pub fn new<Namespace, Subject>(namespace: Namespace, subject: Subject) -> Self
    where
        Namespace: Into<String>,
        Subject: Into<String>,
    {
        Self {
            namespace: namespace.into(),
            subject: subject.into(),
        }
    }

    /// Return the trusted authentication namespace.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Return the stable subject identifier.
    #[must_use]
    pub fn subject(&self) -> &str {
        &self.subject
    }
}

/// Opaque reference to a workflow delegation session.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DelegationSessionId(String);

impl DelegationSessionId {
    /// Create a session identifier from its opaque representation.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Return the identifier representation for request and response handling.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Reference to a renewable credential held by a credential store.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SecretRef(String);

impl SecretRef {
    /// Create a credential reference from its opaque representation.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Return the opaque credential reference.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Workflow session status used to gate future acquisitions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelegationStatus {
    /// Session can acquire target credentials.
    Active,
    /// Session has been revoked and cannot acquire credentials.
    Revoked,
}

/// Metadata for a long-running workflow delegation session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DelegationSession {
    /// Opaque session reference returned to the initiating service.
    pub id: DelegationSessionId,
    /// Workflow correlation identifier bound at initialization.
    pub workflow_id: String,
    /// Immutable subject returned by authorization-server introspection.
    pub root_subject: String,
    /// Principal that established the delegation.
    pub initiator_principal: PrincipalId,
    /// Principals permitted to acquire target credentials.
    pub executor_principals: Vec<PrincipalId>,
    /// Principals permitted to revoke the delegation.
    pub revoker_principals: Vec<PrincipalId>,
    /// Lifecycle status.
    pub status: DelegationStatus,
    /// Praxis-local authorization ceiling established at INITIATE.
    pub authorization_scope: Vec<String>,
    /// Target clusters permitted to acquire credentials.
    pub allowed_targets: Vec<String>,
    /// Session creation time.
    pub created_at: SystemTime,
    /// Optional upstream session expiry, unused in `PoC` v1.
    pub expires_at: Option<SystemTime>,
    /// Reference to renewable state held separately by a credential store.
    pub renewable_credential_ref: SecretRef,
}

/// Secret material accepted by and returned from credential stores.
pub type Secret = SecretString;

/// Newly issued short-lived target credential.
pub struct ExecutionCredential {
    /// Bearer token value, kept in a redacting secret container.
    pub access_token: SecretString,
    /// Issuer-reported token lifetime in seconds.
    pub expires_in_seconds: u64,
}

impl ExecutionCredential {
    /// Create a sensitive Bearer Authorization header for downstream injection.
    ///
    /// # Errors
    ///
    /// Returns an error when the access token cannot form a valid HTTP header.
    pub fn authorization_header(&self) -> Result<HeaderValue, InvalidHeaderValue> {
        let value = Zeroizing::new(format!("Bearer {}", self.access_token.expose_secret()));
        let mut header = HeaderValue::from_str(&value)?;
        header.set_sensitive(true);
        Ok(header)
    }
}
