// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

#![forbid(unsafe_code)]

//! A downstream Praxis host composed through public extension APIs.

use praxis::ServerComposition;
use praxis_filter::FilterRegistry;

/// Assemble Praxis built-in filters and the optional workflow delegation filter.
#[must_use]
pub fn registry() -> FilterRegistry {
    #[cfg_attr(
        not(feature = "workflow-delegation"),
        expect(unused_mut, reason = "no optional filter")
    )]
    let mut registry = praxis::build_full_registry();
    #[cfg(feature = "workflow-delegation")]
    praxis_workflow_delegation_filter::register_filters(&mut registry);
    registry
}

/// Attach the Praxis-managed HTTP client to the delegation transport.
#[must_use]
pub fn composition() -> ServerComposition {
    let composition = ServerComposition::with_registry(registry());
    #[cfg(feature = "workflow-delegation")]
    let composition = composition.add_pipeline_extension_factory(|context| {
        Ok(Box::new(praxis_workflow_delegation_filter::DelegationTransport::new(
            context.subrequest_client().clone(),
        )))
    });
    composition
}
