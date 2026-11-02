// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Supply the server-owned HTTP transport through public pipeline hooks.

use praxis_core::subrequest::SubRequestClient;
use praxis_filter::{PipelineExtension, RequestExtensions};

/// Shared transport attached to each request by the host's composition.
///
/// This carries connection policy and pools, never delegation session state.
#[derive(Clone, Debug)]
pub struct DelegationTransport {
    /// Clone of the host-owned client; its underlying connection pool is shared.
    client: SubRequestClient,
}

impl DelegationTransport {
    /// Wrap the server-owned shared client exposed by `ExtensionContext`.
    #[must_use]
    pub fn new(client: SubRequestClient) -> Self {
        Self { client }
    }

    /// Borrow the transport for bounded authorization-server requests.
    pub(crate) fn client(&self) -> &SubRequestClient {
        &self.client
    }
}

impl PipelineExtension for DelegationTransport {
    fn prepare(&self, extensions: &mut RequestExtensions) {
        extensions.insert(self.clone());
    }
}
