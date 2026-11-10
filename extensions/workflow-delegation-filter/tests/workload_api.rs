// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Live JWT-SVID issuance coverage requiring an accessible SPIRE Agent.

#[cfg(test)]
#[expect(clippy::allow_attributes, reason = "test-only lint relaxations")]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "live integration test assertions"
)]
mod tests {
    use praxis_workflow_delegation_filter::{SpiffeWorkloadApiTokenProvider, WorkloadTokenProvider as _};
    use secrecy::ExposeSecret as _;
    use spiffe::WorkloadApiClient;

    #[tokio::test]
    #[ignore = "requires SPIFFE_ENDPOINT_SOCKET and a registered Praxis workload"]
    async fn workload_api_issues_audience_bound_token_for_downstream_agents() {
        let audience = std::env::var("PRAXIS_TEST_JWT_SVID_AUDIENCE").expect("set the expected JWT-SVID audience");
        let expected_spiffe_id = std::env::var("PRAXIS_TEST_EXPECTED_SPIFFE_ID").expect("set the expected SPIFFE ID");
        let provider = SpiffeWorkloadApiTokenProvider::new();
        let token = provider
            .fetch_jwt_svid(&audience)
            .await
            .expect("SPIRE should issue a JWT-SVID for the configured Agent audience");
        let client = WorkloadApiClient::connect_env()
            .await
            .expect("connect to the local SPIFFE Workload API");
        let identity = client
            .validate_jwt_token(&audience, token.expose_secret())
            .await
            .expect("the issued token should validate for the requested audience");

        assert_eq!(identity.spiffe_id().to_string(), expected_spiffe_id);
    }
}
