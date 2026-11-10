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
    /// Create a session and reject duplicate identifiers or workflow IDs.
    async fn create(&self, session: &DelegationSession) -> Result<(), StoreError>;
    /// Load a session by its opaque identifier.
    async fn get(&self, id: &DelegationSessionId) -> Result<Option<DelegationSession>, StoreError>;
    /// Load a session by its execution-scoped workflow identifier.
    async fn get_by_workflow_id(&self, workflow_id: &str) -> Result<Option<DelegationSession>, StoreError>;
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
    /// Delete a renewable credential; deleting an absent reference succeeds.
    async fn delete(&self, reference: &SecretRef) -> Result<(), StoreError>;
}

/// Test-only in-memory session store; all contents are lost on restart.
#[derive(Default)]
pub struct InMemoryDelegationStore {
    /// Session metadata and execution index protected by one lock.
    sessions: RwLock<InMemorySessionState>,
}

/// Session maps that are updated atomically for execution-scoped lookup.
#[derive(Default)]
struct InMemorySessionState {
    /// Session metadata indexed by opaque session identifier.
    sessions: HashMap<DelegationSessionId, DelegationSession>,
    /// Opaque session IDs indexed by workflow identifier.
    workflow_index: HashMap<String, DelegationSessionId>,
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
        if sessions.sessions.contains_key(&session.id) || sessions.workflow_index.contains_key(&session.workflow_id) {
            return Err(StoreError::SessionExists);
        }
        sessions
            .workflow_index
            .insert(session.workflow_id.clone(), session.id.clone());
        sessions.sessions.insert(session.id.clone(), session.clone());
        drop(sessions);
        Ok(())
    }

    async fn get(&self, id: &DelegationSessionId) -> Result<Option<DelegationSession>, StoreError> {
        Ok(self.sessions.read().await.sessions.get(id).cloned())
    }

    async fn get_by_workflow_id(&self, workflow_id: &str) -> Result<Option<DelegationSession>, StoreError> {
        let sessions = self.sessions.read().await;
        Ok(sessions
            .workflow_index
            .get(workflow_id)
            .and_then(|id| sessions.sessions.get(id))
            .cloned())
    }

    async fn update(&self, session: &DelegationSession) -> Result<(), StoreError> {
        let mut sessions = self.sessions.write().await;
        if !sessions.sessions.contains_key(&session.id)
            || sessions.workflow_index.get(&session.workflow_id) != Some(&session.id)
        {
            return Err(StoreError::Operation);
        }
        sessions.sessions.insert(session.id.clone(), session.clone());
        drop(sessions);
        Ok(())
    }

    async fn delete(&self, id: &DelegationSessionId) -> Result<(), StoreError> {
        let mut sessions = self.sessions.write().await;
        if let Some(session) = sessions.sessions.remove(id) {
            sessions.workflow_index.remove(&session.workflow_id);
        }
        drop(sessions);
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
