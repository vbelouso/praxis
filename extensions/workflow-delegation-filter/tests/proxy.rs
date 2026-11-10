// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Functional fail-closed coverage for workflow delegation.

#[cfg(test)]
mod tests {
    use praxis_core::config::Config;
    use praxis_test_utils::{
        free_port, http_send, parse_status, start_backend_with_shutdown, start_proxy_with_registry,
    };

    #[test]
    fn workflow_delegation_rejects_requests_without_ppe_identity() -> Result<(), Box<dyn std::error::Error>> {
        let backend = start_backend_with_shutdown("must-not-receive-unauthenticated-work");
        let proxy_port = free_port();
        let yaml = format!(
            include_str!("fixtures/unauthenticated.yaml"),
            backend_port = backend.port(),
            proxy_port = proxy_port,
        );
        let config = Config::from_yaml(&yaml)?;
        let mut registry = praxis::build_full_registry();
        praxis_workflow_delegation_filter::register_filters(&mut registry);
        let proxy = start_proxy_with_registry(&config, &registry);

        let response = http_send(
            proxy.addr(),
            "GET /agents/ols/run HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );

        assert_eq!(
            parse_status(&response),
            401,
            "request without a PPE-authenticated principal must be denied"
        );
        Ok(())
    }
}
