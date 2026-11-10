// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 Praxis Contributors

//! RHBK adapter using OAuth token introspection, refresh, and token exchange.

use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Uri, header};
use praxis_core::{
    connectivity::UrlResolutionPolicy,
    subrequest::{SubRequest, SubRequestClient},
};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use spiffe::WorkloadApiClient;
use tokio::sync::OnceCell;
use zeroize::Zeroizing;

use crate::{
    authorization_server::{
        AuthorizationError, AuthorizationServer, EstablishDelegationRequest, RefreshRequest, RenewableAuthorization,
        RenewedAuthorization, TargetCredentialRequest,
    },
    session::ExecutionCredential,
};

/// Maximum accepted RHBK response body size.
const MAX_AUTHORIZATION_RESPONSE_BYTES: usize = 16_384;
/// Standard RFC 8693 access-token type identifier.
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
/// Standard RFC 8693 refresh-token type identifier.
const REFRESH_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:refresh_token";
/// Standard OAuth token-exchange grant identifier.
const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
/// Keycloak Federated Client Authentication assertion type for SPIFFE JWT-SVIDs.
const SPIFFE_CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-spiffe";

/// OAuth client authentication selected for the RHBK requester client.
pub(crate) enum RhbkClientAuthentication {
    /// Secret-based client authentication for local or compatibility setups.
    ClientSecret(SecretString),
    /// SPIFFE JWT-SVID authentication through Keycloak Federated Client Authentication.
    FederatedJwt {
        /// JWT-SVID audience Keycloak expects for the client assertion.
        audience: String,
    },
}

/// Validated RHBK token and introspection endpoint configuration.
pub(crate) struct RhbkAuthorizationServer {
    /// Standard OAuth token endpoint.
    token_url: String,
    /// OAuth token introspection endpoint.
    introspection_url: String,
    /// Praxis confidential OAuth requester client identifier.
    requester_client_id: String,
    /// Authentication method for the confidential requester client.
    client_authentication: RhbkClientAuthentication,
    /// Lazily connected SPIFFE Workload API client used for FCA assertions.
    workload_api_client: OnceCell<WorkloadApiClient>,
    /// Overall deadline for each RHBK exchange.
    timeout: Duration,
}

/// Standard OAuth token response fields consumed by this adapter.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenResponse {
    /// Short-lived access token issued by RHBK.
    access_token: SecretString,
    /// OAuth token type, required to be Bearer.
    token_type: String,
    /// Access-token lifetime in seconds.
    expires_in: u64,
    /// Optional renewable-token lifetime reported by RHBK.
    #[serde(default)]
    refresh_expires_in: Option<u64>,
    /// Renewable credential returned by token exchange or refresh.
    #[serde(default)]
    refresh_token: Option<SecretString>,
    /// Granted OAuth scope string.
    #[serde(default)]
    scope: Option<String>,
    /// RFC 8693 response token type when returned.
    #[serde(default)]
    issued_token_type: Option<String>,
    /// Optional ID token, held in a redacting secret type.
    #[serde(default)]
    id_token: Option<SecretString>,
    /// RHBK session identifier metadata.
    #[serde(default)]
    session_state: Option<String>,
    /// RHBK not-before policy metadata.
    #[serde(default, rename = "not-before-policy")]
    not_before_policy: Option<u64>,
}

/// Standard OAuth introspection fields required for root-subject binding.
#[derive(Deserialize)]
struct IntrospectionResponse {
    /// Whether the introspected initiating token is active.
    active: bool,
    /// Subject claim associated with the active token.
    sub: Option<String>,
}

impl RhbkAuthorizationServer {
    /// Build an RHBK adapter after validating HTTPS endpoint configuration.
    pub(crate) fn new(
        token_url: String,
        introspection_url: String,
        requester_client_id: String,
        client_authentication: RhbkClientAuthentication,
        timeout: Duration,
    ) -> Result<Self, AuthorizationError> {
        let valid_client_authentication = match &client_authentication {
            RhbkClientAuthentication::ClientSecret(_) => true,
            RhbkClientAuthentication::FederatedJwt { audience } => is_https_url(audience),
        };
        if !is_https_url(&token_url)
            || !is_https_url(&introspection_url)
            || requester_client_id.trim().is_empty()
            || !valid_client_authentication
            || timeout.is_zero()
        {
            return Err(AuthorizationError::Operation);
        }
        Ok(Self {
            token_url,
            introspection_url,
            requester_client_id,
            client_authentication,
            workload_api_client: OnceCell::new(),
            timeout,
        })
    }

    /// Submit a bounded OAuth form request and return parsed JSON.
    #[expect(
        clippy::too_many_lines,
        reason = "one bounded OAuth form exchange owns transport and response validation"
    )]
    #[expect(
        clippy::large_stack_frames,
        reason = "the async exchange holds bounded request state and the configured response cap"
    )]
    async fn post_form(
        &self,
        client: &SubRequestClient,
        endpoint: &str,
        fields: &[(&str, &str)],
    ) -> Result<serde_json::Value, AuthorizationError> {
        let assertion = match &self.client_authentication {
            RhbkClientAuthentication::ClientSecret(secret) if secret.expose_secret().is_empty() => {
                return Err(AuthorizationError::Operation);
            },
            RhbkClientAuthentication::ClientSecret(_) => None,
            RhbkClientAuthentication::FederatedJwt { audience } => {
                let workload_api_client = self
                    .workload_api_client
                    .get_or_try_init(WorkloadApiClient::connect_env)
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "SPIFFE Workload API connection failed for client assertion");
                        AuthorizationError::Operation
                    })?;
                let token = workload_api_client
                    .fetch_jwt_token([audience.as_str()], None)
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, audience, "JWT-SVID fetch for the client assertion failed");
                        AuthorizationError::Operation
                    })?;
                Some(Zeroizing::new(token))
            },
        };
        let mut authenticated_fields = fields.to_vec();
        append_client_authentication(
            &mut authenticated_fields,
            &self.requester_client_id,
            &self.client_authentication,
            assertion.as_ref().map(|token| token.as_str()),
        )?;
        let encoded = encode_form(&authenticated_fields);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let request = SubRequest {
            method: Method::POST,
            uri: Uri::from_static("/"),
            headers,
            body: Bytes::copy_from_slice(encoded.as_bytes()),
        };
        let response = client
            .execute_url(
                endpoint,
                request,
                |_| Ok::<(), Box<dyn std::error::Error + Send + Sync>>(()),
                UrlResolutionPolicy::OperatorCached,
                self.timeout,
                MAX_AUTHORIZATION_RESPONSE_BYTES,
                None,
            )
            .await
            .map_err(|error| {
                tracing::warn!(%error, endpoint, "authorization server request failed");
                AuthorizationError::Operation
            })?;
        if !(200..300).contains(&response.status) {
            // An OAuth error body carries only `error` and `error_description`.
            // Both name the failure and neither contains a credential.
            let (code, description) = oauth_error_details(&response.body);
            tracing::warn!(
                endpoint,
                status = response.status,
                error = code.as_deref().unwrap_or("unknown"),
                error_description = description.as_deref().unwrap_or(""),
                "authorization server rejected the request"
            );
            return Err(AuthorizationError::Operation);
        }
        serde_json::from_slice(&response.body).map_err(|error| {
            tracing::warn!(%error, endpoint, "authorization server response was not valid JSON");
            AuthorizationError::InvalidResponse
        })
    }

    /// Exchange an access token using the standard RFC 8693 grant fields.
    async fn exchange(
        &self,
        client: &SubRequestClient,
        subject_token: &SecretString,
        requested_token_type: &str,
        audience: &str,
    ) -> Result<TokenResponse, AuthorizationError> {
        let response = self
            .post_form(
                client,
                &self.token_url,
                &[
                    ("grant_type", TOKEN_EXCHANGE_GRANT),
                    ("subject_token", subject_token.expose_secret()),
                    ("subject_token_type", ACCESS_TOKEN_TYPE),
                    ("requested_token_type", requested_token_type),
                    ("audience", audience),
                ],
            )
            .await?;
        serde_json::from_value(response).map_err(|_error| AuthorizationError::InvalidResponse)
    }

    /// Check a token response's lifetime, type, and Bearer token syntax.
    fn validate_token(response: &TokenResponse, expected_token_type: Option<&str>) -> Result<(), AuthorizationError> {
        let _issuer_metadata = (
            response.refresh_expires_in,
            response.issued_token_type.as_deref(),
            response.id_token.as_ref(),
            response.session_state.as_deref(),
            response.not_before_policy,
        );
        if !response.token_type.eq_ignore_ascii_case("bearer")
            || response.expires_in == 0
            || !is_valid_bearer_token(response.access_token.expose_secret())
            || response.scope.as_ref().is_some_and(|scope| scope.trim().is_empty())
            || expected_token_type.is_some_and(|expected| response.issued_token_type.as_deref() != Some(expected))
        {
            return Err(AuthorizationError::InvalidResponse);
        }
        Ok(())
    }

    /// Introspect the initiating token and return its immutable subject.
    async fn introspect_subject(
        &self,
        client: &SubRequestClient,
        token: &SecretString,
    ) -> Result<String, AuthorizationError> {
        let response = self
            .post_form(client, &self.introspection_url, &[("token", token.expose_secret())])
            .await?;
        let response: IntrospectionResponse =
            serde_json::from_value(response).map_err(|_error| AuthorizationError::InvalidResponse)?;
        response
            .active
            .then_some(response.sub)
            .flatten()
            .filter(|subject| !subject.trim().is_empty())
            .ok_or(AuthorizationError::InvalidResponse)
    }
}

#[async_trait::async_trait]
impl AuthorizationServer for RhbkAuthorizationServer {
    async fn inspect_subject(
        &self,
        client: &SubRequestClient,
        initiating_access_token: SecretString,
    ) -> Result<String, AuthorizationError> {
        self.introspect_subject(client, &initiating_access_token).await
    }

    #[expect(
        clippy::large_stack_frames,
        reason = "the initialization sequence composes bounded RHBK exchange futures"
    )]
    async fn establish_delegation(
        &self,
        client: &SubRequestClient,
        request: EstablishDelegationRequest,
    ) -> Result<RenewableAuthorization, AuthorizationError> {
        let root_subject = self
            .introspect_subject(client, &request.initiating_access_token)
            .await?;
        let response = self
            .exchange(
                client,
                &request.initiating_access_token,
                REFRESH_TOKEN_TYPE,
                &request.continuation_audience,
            )
            .await?;
        Self::validate_token(&response, Some(REFRESH_TOKEN_TYPE))?;
        let renewable_credential = renewable_credential(response)?;
        Ok(RenewableAuthorization {
            root_subject,
            renewable_credential,
        })
    }

    async fn refresh(
        &self,
        client: &SubRequestClient,
        request: RefreshRequest,
    ) -> Result<RenewedAuthorization, AuthorizationError> {
        let response = self
            .post_form(
                client,
                &self.token_url,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", request.renewable_credential.expose_secret()),
                ],
            )
            .await?;
        let response: TokenResponse =
            serde_json::from_value(response).map_err(|_error| AuthorizationError::InvalidResponse)?;
        Self::validate_token(&response, None)?;
        if response
            .refresh_token
            .as_ref()
            .is_some_and(|token| !is_valid_bearer_token(token.expose_secret()))
        {
            return Err(AuthorizationError::InvalidResponse);
        }
        Ok(RenewedAuthorization {
            access_token: response.access_token,
            renewable_credential: response.refresh_token,
        })
    }

    async fn acquire_for_target(
        &self,
        client: &SubRequestClient,
        request: TargetCredentialRequest,
    ) -> Result<ExecutionCredential, AuthorizationError> {
        let response = self
            .exchange(client, &request.base_access_token, ACCESS_TOKEN_TYPE, &request.audience)
            .await?;
        Self::validate_token(&response, Some(ACCESS_TOKEN_TYPE))?;
        Ok(ExecutionCredential {
            access_token: response.access_token,
            expires_in_seconds: response.expires_in,
        })
    }
}

/// Require a valid renewable credential from the initiating token exchange.
fn renewable_credential(response: TokenResponse) -> Result<SecretString, AuthorizationError> {
    let credential = response.refresh_token.ok_or(AuthorizationError::InvalidResponse)?;
    if !is_valid_bearer_token(credential.expose_secret()) {
        return Err(AuthorizationError::InvalidResponse);
    }
    Ok(credential)
}

/// Encode form values before an async suspension can retain the serializer.
fn encode_form(fields: &[(&str, &str)]) -> Zeroizing<String> {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in fields {
        form.append_pair(name, value);
    }
    Zeroizing::new(form.finish())
}

/// Add exactly one supported OAuth client authentication method to a form.
///
/// Federated Client Authentication resolves the client from the assertion's
/// `sub` claim, which holds the requester's SPIFFE ID. Keycloak rejects a
/// SPIFFE client assertion that is accompanied by a `client_id` parameter
/// unless the two are equal, so `client_id` is sent only for client secrets.
fn append_client_authentication<'field>(
    fields: &mut Vec<(&'field str, &'field str)>,
    client_id: &'field str,
    authentication: &'field RhbkClientAuthentication,
    assertion: Option<&'field str>,
) -> Result<(), AuthorizationError> {
    match (authentication, assertion) {
        (RhbkClientAuthentication::ClientSecret(secret), None) if !secret.expose_secret().is_empty() => {
            fields.push(("client_id", client_id));
            fields.push(("client_secret", secret.expose_secret()));
        },
        (RhbkClientAuthentication::FederatedJwt { .. }, Some(assertion)) if !assertion.is_empty() => {
            fields.push(("client_assertion_type", SPIFFE_CLIENT_ASSERTION_TYPE));
            fields.push(("client_assertion", assertion));
        },
        _ => return Err(AuthorizationError::Operation),
    }
    Ok(())
}

/// Extract the OAuth `error` and `error_description` from a failure body.
///
/// RFC 6749 limits an error response to these descriptive fields, so neither
/// carries a credential and both are safe to log. Every other field is ignored.
fn oauth_error_details(body: &[u8]) -> (Option<String>, Option<String>) {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .map_or((None, None), |value| {
            (
                value
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                value
                    .get("error_description")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            )
        })
}

/// Require an absolute HTTPS URL with an authority and no user information.
fn is_https_url(url: &str) -> bool {
    url.parse::<Uri>().ok().is_some_and(|parsed| {
        parsed.scheme_str() == Some("https")
            && parsed
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
    })
}

/// Check the RFC 6750 bearer-token character set and non-empty token body.
fn is_valid_bearer_token(token: &str) -> bool {
    let token_body = token.trim_end_matches('=');
    !token_body.is_empty()
        && token_body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/'))
}

#[cfg(test)]
#[expect(clippy::allow_attributes, reason = "test-only lint relaxations")]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "tests")]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// Parse a token response and require a refresh token for session creation.
    #[test]
    fn initiate_requires_a_non_empty_refresh_token() {
        let no_refresh: TokenResponse =
            serde_json::from_str(r#"{"access_token":"base-token","token_type":"Bearer","expires_in":60}"#)
                .expect("valid token response");
        assert!(matches!(
            renewable_credential(no_refresh),
            Err(AuthorizationError::InvalidResponse)
        ));
        let empty_refresh: TokenResponse = serde_json::from_str(
            r#"{"access_token":"base-token","token_type":"Bearer","expires_in":60,"refresh_token":""}"#,
        )
        .expect("valid token response shape");
        assert!(matches!(
            renewable_credential(empty_refresh),
            Err(AuthorizationError::InvalidResponse)
        ));
    }

    /// Encode FCA using the JWT-SVID assertion type without a client secret.
    #[test]
    fn federated_client_authentication_adds_only_assertion_fields() {
        let authentication = RhbkClientAuthentication::FederatedJwt {
            audience: "https://rhbk.example/realms/praxis".to_owned(),
        };
        let mut fields = vec![("grant_type", "client_credentials")];
        append_client_authentication(
            &mut fields,
            "praxis-delegation",
            &authentication,
            Some("jwt.svid.value"),
        )
        .expect("FCA form fields are valid");
        let encoded = encode_form(&fields);
        let values: HashMap<String, String> = url::form_urlencoded::parse(encoded.as_bytes()).into_owned().collect();
        // Keycloak resolves the client from the assertion's SPIFFE subject and
        // rejects a client_id that does not equal that subject.
        assert!(!values.contains_key("client_id"));
        assert_eq!(
            values.get("client_assertion_type").map(String::as_str),
            Some(SPIFFE_CLIENT_ASSERTION_TYPE)
        );
        assert_eq!(
            values.get("client_assertion").map(String::as_str),
            Some("jwt.svid.value")
        );
        assert!(!values.contains_key("client_secret"));
    }

    /// Reject unknown response fields to keep credential parsing bounded.
    #[test]
    fn token_response_rejects_unknown_fields() {
        let response = serde_json::from_str::<TokenResponse>(
            r#"{"access_token":"base-token","token_type":"Bearer","expires_in":60,"refresh_token":"renewable","unexpected":"value"}"#,
        );
        assert!(response.is_err());
    }
}
