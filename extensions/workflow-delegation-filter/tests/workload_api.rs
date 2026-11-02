// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! Live JWT-SVID acceptance coverage requiring an accessible SPIRE Agent.

#[cfg(test)]
#[expect(clippy::allow_attributes, reason = "test-only lint relaxations")]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "live integration test assertions"
)]
mod tests {
    use praxis_workflow_delegation_filter::{
        SpiffeWorkloadApiAuthenticator, WorkloadAuthError, WorkloadAuthenticator as _,
    };
    use secrecy::SecretString;

    #[tokio::test]
    #[ignore = "requires SPIFFE_ENDPOINT_SOCKET and pre-issued JWT-SVID fixtures"]
    async fn workload_api_validates_audience_expiry_and_stable_spiffe_identity() {
        let audience = std::env::var("PRAXIS_TEST_JWT_SVID_AUDIENCE").expect("set the expected JWT-SVID audience");
        let expected_spiffe_id = std::env::var("PRAXIS_TEST_EXPECTED_SPIFFE_ID").expect("set the expected SPIFFE ID");
        let authenticator = SpiffeWorkloadApiAuthenticator::new(audience);

        let valid = authenticator
            .authenticate(secret_env("PRAXIS_TEST_JWT_SVID_VALID"))
            .await
            .expect("SPIRE should validate the correctly-audienced JWT-SVID");
        let rotated = authenticator
            .authenticate(secret_env("PRAXIS_TEST_JWT_SVID_ROTATED"))
            .await
            .expect("SPIRE should validate a fresh JWT-SVID for the same workload");
        assert_eq!(valid.spiffe_id().to_string(), expected_spiffe_id);
        assert_eq!(rotated.spiffe_id(), valid.spiffe_id());

        for variable in ["PRAXIS_TEST_JWT_SVID_WRONG_AUDIENCE", "PRAXIS_TEST_JWT_SVID_EXPIRED"] {
            assert!(matches!(
                authenticator.authenticate(secret_env(variable)).await,
                Err(WorkloadAuthError::InvalidCredential)
            ));
        }
    }

    /// Load a secret test fixture without including its contents in panic text.
    fn secret_env(name: &str) -> SecretString {
        let secret = std::env::var(name).expect("set all required JWT-SVID fixtures");
        SecretString::new(secret.into())
    }
}
