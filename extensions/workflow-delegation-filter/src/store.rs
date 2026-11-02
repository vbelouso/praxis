// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Storage interfaces and restart-destructive `PoC` implementations.

use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use secrecy::SecretString;
use thiserror::Error;
use tokio::sync::RwLock;

use crate::session::{DelegationSession, DelegationSessionId, Secret, SecretRef};

/// Failure returned by a delegation or credential store.
#[derive(Debug, Error)]
pub enum StoreError {
    /// A session or credential could not be read or written.
    #[error("delegation storage operation failed")]
    Operation,
    /// A session identifier already exists.
    #[error("delegation session already exists")]
    SessionExists,
}

/// Persistent session metadata storage boundary.
#[async_trait]
pub trait DelegationStore: Send + Sync {
    /// Create a session and reject duplicate identifiers.
    async fn create(&self, session: &DelegationSession) -> Result<(), StoreError>;
    /// Load a session by its opaque identifier.
    async fn get(&self, id: &DelegationSessionId) -> Result<Option<DelegationSession>, StoreError>;
    /// Replace a stored session.
    async fn update(&self, session: &DelegationSession) -> Result<(), StoreError>;
    /// Delete a stored session.
    async fn delete(&self, id: &DelegationSessionId) -> Result<(), StoreError>;
}

/// Separate storage boundary for renewable secrets.
#[async_trait]
pub trait CredentialStore: Send + Sync {
    /// Store a renewable credential and return its opaque reference.
    async fn put(&self, credential: Secret) -> Result<SecretRef, StoreError>;
    /// Read a short-lived working copy of a stored credential.
    async fn get(&self, reference: &SecretRef) -> Result<Secret, StoreError>;
    /// Delete a renewable credential.
    async fn delete(&self, reference: &SecretRef) -> Result<(), StoreError>;
}

/// Test-only in-memory session store; all contents are lost on restart.
#[derive(Default)]
pub struct InMemoryDelegationStore {
    /// Session metadata indexed by opaque session identifier.
    sessions: RwLock<HashMap<DelegationSessionId, DelegationSession>>,
}

impl InMemoryDelegationStore {
    /// Create an empty test-only store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl DelegationStore for InMemoryDelegationStore {
    async fn create(&self, session: &DelegationSession) -> Result<(), StoreError> {
        let mut sessions = self.sessions.write().await;
        if sessions.contains_key(&session.id) {
            return Err(StoreError::SessionExists);
        }
        sessions.insert(session.id.clone(), session.clone());
        drop(sessions);
        Ok(())
    }

    async fn get(&self, id: &DelegationSessionId) -> Result<Option<DelegationSession>, StoreError> {
        Ok(self.sessions.read().await.get(id).cloned())
    }

    async fn update(&self, session: &DelegationSession) -> Result<(), StoreError> {
        let mut sessions = self.sessions.write().await;
        if !sessions.contains_key(&session.id) {
            return Err(StoreError::Operation);
        }
        sessions.insert(session.id.clone(), session.clone());
        drop(sessions);
        Ok(())
    }

    async fn delete(&self, id: &DelegationSessionId) -> Result<(), StoreError> {
        self.sessions.write().await.remove(id);
        Ok(())
    }
}

/// Test-only in-memory renewable-secret store; all contents are lost on restart.
#[derive(Default)]
pub struct InMemoryCredentialStore {
    /// Renewable secrets indexed by opaque credential reference.
    credentials: RwLock<HashMap<SecretRef, SecretString>>,
}

impl InMemoryCredentialStore {
    /// Create an empty test-only store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl CredentialStore for InMemoryCredentialStore {
    async fn put(&self, credential: Secret) -> Result<SecretRef, StoreError> {
        let mut credentials = self.credentials.write().await;
        let reference = loop {
            let candidate = SecretRef::new(random_reference());
            if !credentials.contains_key(&candidate) {
                break candidate;
            }
        };
        credentials.insert(reference.clone(), credential);
        drop(credentials);
        Ok(reference)
    }

    async fn get(&self, reference: &SecretRef) -> Result<Secret, StoreError> {
        self.credentials
            .read()
            .await
            .get(reference)
            .cloned()
            .ok_or(StoreError::Operation)
    }

    async fn delete(&self, reference: &SecretRef) -> Result<(), StoreError> {
        self.credentials.write().await.remove(reference);
        Ok(())
    }
}

/// Create a random opaque reference without exposing its bytes.
pub(crate) fn random_reference() -> String {
    let random = rand::random::<[u8; 32]>();
    let mut value = String::with_capacity(64);
    for byte in random {
        value.push(hex_digit(byte >> 4));
        value.push(hex_digit(byte & 0x0F));
    }
    value
}

/// Convert a four-bit value to its lowercase hexadecimal character.
fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0'.saturating_add(nibble)),
        _ => char::from(b'a'.saturating_add(nibble).saturating_sub(10)),
    }
}

/// Share an in-memory store behind its trait object for `PoC` wiring.
pub(crate) fn in_memory_stores() -> (Arc<dyn DelegationStore>, Arc<dyn CredentialStore>) {
    (
        Arc::new(InMemoryDelegationStore::new()),
        Arc::new(InMemoryCredentialStore::new()),
    )
}
