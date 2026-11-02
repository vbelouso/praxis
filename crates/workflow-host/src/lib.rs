// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

#![forbid(unsafe_code)]

//! Registry support for workflow-delegation pipeline tests.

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
