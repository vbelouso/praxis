// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! In-process workflow delegation lifecycle for Praxis.
//!
//! Praxis owns INITIATE, ACQUIRE, REVOKE, workflow policy, credential renewal,
//! and downstream credential injection. RHBK remains the OAuth authorization
//! server and token issuer. Store implementations are replaceable; the filter
//! factory currently wires explicitly test-only in-memory stores.

#![forbid(unsafe_code)]

mod authorization_server;
mod filter;
mod manager;
mod rhbk;
mod session;
mod store;
mod workload_auth;

pub use authorization_server::{
    AuthorizationError, AuthorizationServer, EstablishDelegationRequest, RefreshRequest, RenewableAuthorization,
    RenewedAuthorization, TargetCredentialRequest,
};
pub use filter::WorkflowDelegationFilter;
pub use manager::{
    AcquireRequest, DelegationError, DelegationManager, InitiateRequest, InitiateResult, RevokeRequest, TargetPolicy,
};
use praxis_filter::export_filters;
pub use session::{DelegationSession, DelegationSessionId, DelegationStatus, ExecutionCredential, Secret, SecretRef};
pub use store::{CredentialStore, DelegationStore, InMemoryCredentialStore, InMemoryDelegationStore, StoreError};
pub use workload_auth::{
    AuthenticatedWorkload, SpiffeWorkloadApiAuthenticator, SpiffeWorkloadApiTokenProvider, WorkloadAuthError,
    WorkloadAuthenticator, WorkloadTokenProvider,
};

export_filters! {
    http "workflow_delegation" => WorkflowDelegationFilter::from_config,
}
