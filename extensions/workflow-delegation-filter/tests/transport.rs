// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Verify transport integration through the public Praxis pipeline hook.

#[cfg(test)]
mod tests {
    use praxis_core::subrequest::{SubRequestClient, SubRequestConnector};
    use praxis_filter::{PipelineExtension as _, RequestExtensions};
    use praxis_workflow_delegation_filter::DelegationTransport;

    #[test]
    fn pipeline_supplies_transport_to_each_request() {
        praxis_tls::provider::install();
        let transport = DelegationTransport::new(SubRequestClient::new(SubRequestConnector::new(1, None)));
        let mut first_request = RequestExtensions::new();
        let mut second_request = RequestExtensions::new();
        assert!(first_request.get::<DelegationTransport>().is_none());
        transport.prepare(&mut first_request);
        transport.prepare(&mut second_request);
        assert!(first_request.get::<DelegationTransport>().is_some());
        assert!(second_request.get::<DelegationTransport>().is_some());
    }
}
