use std::{
    collections::{BTreeSet, HashMap},
    env,
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation,
    crypto::{CryptoProvider, aws_lc},
    decode, decode_header,
    jwk::JwkSet,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spiffe::WorkloadApiClient;
use tokio::time::sleep;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const A2A_VERSION: &str = "1.0";
const A2A_CONTENT_TYPE: &str = "application/a2a+json";
const SUBJECT_TOKEN_HEADER: &str = "x-workflow-subject-token";
const SESSION_HEADER: &str = "x-workflow-delegation-session";
const WORKFLOW_HEADER: &str = "x-workflow-id";
const TARGETS_HEADER: &str = "x-workflow-targets";
const SCOPE_HEADER: &str = "x-workflow-scope";
const SPIFFE_JWT_SVID_HEADER: &str = "x-spiffe-jwt-svid";
// The Praxis/RHBK SPIFFE federation integration uses this extension value.
// RFC 7523 §2.2 defines the separate jwt-bearer assertion type.
const SPIFFE_CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-spiffe";

/// Emit one structured trace line so every hop is independently auditable.
///
/// Each line is `POC_TRACE=<json>` on stdout, so `oc logs` output can be
/// filtered and parsed without a log collector.
fn trace(role: &str, event: &str, fields: Value) {
    let line = json!({
        "ts": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
        "role": role,
        "event": event,
        "data": fields,
    });
    println!("POC_TRACE={line}");
}

/// Report whether this run may record raw bearer values in its trace.
///
/// Off by default. Managed delegation disables this legacy debug feature.
fn capture_tokens() -> bool {
    env::var("E2E_CAPTURE_TOKENS").is_ok_and(|value| value == "true")
}

/// Decode a JWT payload into claims without verifying its signature.
///
/// The trace records what each hop actually received, so decoding is
/// deliberately independent of the verification the hop performs.
fn decode_claims(token: &str) -> Value {
    use base64::Engine as _;
    token
        .split('.')
        .nth(1)
        .and_then(|payload| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null)
}

/// Describe one token for compatibility traces, optionally including its value.
fn token_record(token: &str) -> Value {
    let mut record = json!({ "claims": decode_claims(token) });
    if capture_tokens() {
        record["raw"] = json!(token);
    }
    record
}

/// Select the claims used by managed Agent evidence and the managed acceptance
/// caller. Compatibility debug traces continue to use `token_record` instead.
fn selected_token_claims(token: &str) -> Value {
    let claims = decode_claims(token);
    selected_claims(&claims)
}

fn selected_claims(claims: &Value) -> Value {
    json!({
        "iss": claims.get("iss"),
        "sub": claims.get("sub"),
        "aud": claims.get("aud"),
        "scope": claims.get("scope"),
        "iat": claims.get("iat"),
        "exp": claims.get("exp"),
    })
}

#[derive(Clone)]
struct AppState {
    role: Role,
}

#[derive(Clone)]
enum Role {
    Agent(Arc<AgentConfig>),
}

struct AgentConfig {
    name: String,
    audience: String,
    issuer: String,
    required_scope: String,
    workload_jwt_svid_audience: String,
    expected_caller_spiffe_id: String,
    delegation_enabled: bool,
    verifier: JwtVerifier,
}

struct JwtVerifier {
    client: Client,
    issuer: String,
    audience: String,
    jwks_url: String,
}

struct MasAcmeContext<'a> {
    client: &'a Client,
    workload_api: &'a WorkloadApiClient,
    mas_url: &'a str,
    issuer: &'a str,
    assertion_audience: &'a str,
    expected_spiffe_id: &'a str,
    blueprint_id: &'a str,
    delegation_enabled: bool,
    expected_agent_uids: &'a BTreeSet<String>,
    managed_evidence: Option<ManagedMasEvidenceConfig>,
    workflow_timeout_seconds: u64,
    access_token: &'a mut Zeroizing<String>,
    token_expires_at: &'a mut tokio::time::Instant,
}

struct ExpectedMasAgent {
    uid: String,
    name: &'static str,
    audience: String,
}

struct ManagedMasEvidenceConfig {
    agents: [ExpectedMasAgent; 2],
    praxis_spiffe_id: String,
    require_post_expiry_tokens: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct A2aRequest {
    message: A2aMessage,
}

#[derive(Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    id: Value,
    method: String,
    params: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct A2aMessage {
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    parts: Vec<A2aPart>,
}

#[derive(Deserialize)]
struct A2aPart {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct A2aTask {
    id: String,
    context_id: String,
    status: A2aTaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    artifacts: Option<Vec<A2aArtifact>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct A2aTaskStatus {
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<A2aMessageOut>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct A2aMessageOut {
    role: String,
    parts: Vec<A2aPartOut>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct A2aArtifact {
    artifact_id: String,
    parts: Vec<A2aPartOut>,
}

#[derive(Serialize)]
struct A2aPartOut {
    text: String,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    exp: u64,
    aud: Value,
    #[serde(default)]
    scope: Option<String>,
}

/// One A2A error: an HTTP status, a human-readable message, and the A2A error
/// reason reported inside `google.rpc.ErrorInfo`.
#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: &'static str,
    reason: &'static str,
}

impl ApiError {
    /// Build an error whose reason falls back to the canonical status name.
    fn new(status: StatusCode, message: &'static str) -> Self {
        Self {
            status,
            message,
            reason: grpc_status_name(status),
        }
    }

    /// Build an error that reports a specific A2A error type as its reason.
    fn with_reason(status: StatusCode, message: &'static str, reason: &'static str) -> Self {
        Self {
            status,
            message,
            reason,
        }
    }
}

/// Map an HTTP status to the `google.rpc.Status` name the A2A spec expects.
fn grpc_status_name(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "INVALID_ARGUMENT",
        StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
        StatusCode::FORBIDDEN => "PERMISSION_DENIED",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::METHOD_NOT_ALLOWED => "UNIMPLEMENTED",
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE => "UNAVAILABLE",
        _ => "INTERNAL",
    }
}

/// Build the `google.rpc.Status` JSON body that the A2A HTTP binding requires.
///
/// The `details` array must carry a `google.rpc.ErrorInfo` whose `reason` is
/// the A2A error type in upper snake case without the `Error` suffix.
fn a2a_error_body(status: StatusCode, message: &str, reason: &str) -> Value {
    json!({
        "error": {
            "code": status.as_u16(),
            "status": grpc_status_name(status),
            "message": message,
            "details": [{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": reason,
                "domain": "a2a-protocol.org"
            }]
        }
    })
}

impl IntoResponse for ApiError {
    /// Render the `google.rpc.Status` JSON shape required by the HTTP binding.
    fn into_response(self) -> Response {
        let body = a2a_error_body(self.status, self.message, self.reason);
        json_response(self.status, A2A_CONTENT_TYPE, body)
    }
}

impl JwtVerifier {
    async fn verify(&self, token: &str) -> Result<Claims, ApiError> {
        let header =
            decode_header(token).map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "invalid bearer credential"))?;
        if header.alg != Algorithm::RS256 {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unsupported bearer credential"));
        }
        let key_id = header
            .kid
            .ok_or(ApiError::new(StatusCode::UNAUTHORIZED, "invalid bearer credential"))?;
        let key_set = self
            .client
            .get(&self.jwks_url)
            .send()
            .await
            .map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "identity provider unavailable"))?
            .error_for_status()
            .map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "identity provider unavailable"))?
            .json::<JwkSet>()
            .await
            .map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "identity provider response invalid"))?;
        let jwk = key_set
            .find(&key_id)
            .ok_or(ApiError::new(StatusCode::UNAUTHORIZED, "unknown signing key"))?;
        let key =
            DecodingKey::from_jwk(jwk).map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "invalid signing key"))?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = 0;
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        decode::<Claims>(token, &key, &validation)
            .map(|data| data.claims)
            .map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "invalid bearer credential"))
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("workflow A2A PoC startup failed: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    CryptoProvider::install_default(&aws_lc::DEFAULT_PROVIDER)
        .map_err(|_| "unable to install the JWT crypto provider".to_owned())?;
    let role_name = required_env("APP_ROLE")?;
    if role_name == "workload-check" {
        return verify_workload_api().await;
    }
    if role_name == "mas-acme-agent" {
        return run_mas_acme_agent().await;
    }
    if role_name == "mas-spiffe-proxy" {
        return run_mas_spiffe_proxy().await;
    }
    let client = Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "unable to create HTTPS client".to_owned())?;
    let role = match role_name.as_str() {
        "agent-a" | "agent-b" => Role::Agent(Arc::new(agent_config(&role_name, client.clone())?)),
        _ => {
            return Err(
                "APP_ROLE must be agent-a, agent-b, workload-check, mas-acme-agent, or mas-spiffe-proxy".to_owned(),
            );
        },
    };
    let app_state = AppState { role };
    let app = Router::new()
        .route("/healthz", get(health))
        .route("/.well-known/agent-card.json", get(agent_card))
        .route("/message:send", post(send_message))
        .fallback(fallback)
        .layer(axum::extract::DefaultBodyLimit::max(1_048_576))
        .with_state(app_state);
    let address: SocketAddr = env::var("LISTEN_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8080".to_owned())
        .parse()
        .map_err(|_| "LISTEN_ADDR is invalid".to_owned())?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|_| "unable to bind HTTP listener".to_owned())?;
    println!("workflow A2A PoC listening; role={role_name}");
    axum::serve(listener, app)
        .await
        .map_err(|_| "HTTP server stopped".to_owned())
}

const MAX_MAS_PROXY_BODY_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone)]
struct MasSpiffeProxyState {
    client: Client,
    audience: String,
    praxis_base_url: String,
    public_base_url: String,
    agent_card_urls: HashMap<String, String>,
}

async fn run_mas_spiffe_proxy() -> Result<(), String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(900))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "unable to create MAS SPIFFE proxy client".to_owned())?;
    let state = MasSpiffeProxyState {
        client,
        audience: required_env("MAS_SPIFFE_PROXY_AUDIENCE")?,
        praxis_base_url: required_http_url("MAS_SPIFFE_PROXY_PRAXIS_URL")?,
        public_base_url: required_http_url("MAS_SPIFFE_PROXY_PUBLIC_URL")?,
        agent_card_urls: HashMap::from([
            (
                "agent-a".to_owned(),
                required_http_url("MAS_SPIFFE_PROXY_AGENT_A_CARD_URL")?,
            ),
            (
                "agent-b".to_owned(),
                required_http_url("MAS_SPIFFE_PROXY_AGENT_B_CARD_URL")?,
            ),
        ]),
    };
    let app = Router::new()
        .route("/healthz", get(health))
        .fallback(mas_spiffe_proxy_fallback)
        .layer(axum::extract::DefaultBodyLimit::max(MAX_MAS_PROXY_BODY_BYTES))
        .with_state(state);
    let address: SocketAddr = env::var("LISTEN_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:8082".to_owned())
        .parse()
        .map_err(|_| "LISTEN_ADDR is invalid".to_owned())?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|_| "unable to bind MAS SPIFFE proxy listener".to_owned())?;
    println!("MAS SPIFFE proxy listening");
    axum::serve(listener, app)
        .await
        .map_err(|_| "MAS SPIFFE proxy stopped".to_owned())
}

fn required_http_url(name: &str) -> Result<String, String> {
    let value = required_env(name)?;
    if !(value.starts_with("http://") || value.starts_with("https://")) || value.ends_with('/') {
        return Err(format!(
            "{name} must be an absolute HTTP(S) URL without a trailing slash"
        ));
    }
    Ok(value)
}

async fn mas_spiffe_proxy_fallback(
    State(state): State<MasSpiffeProxyState>,
    request: axum::extract::Request,
) -> Response {
    let path = request.uri().path().to_owned();
    let Some(agent) = mas_proxy_agent_for_path(&path) else {
        return ApiError::new(StatusCode::NOT_FOUND, "resource not found").into_response();
    };
    if request.method() == axum::http::Method::GET && path.ends_with("/.well-known/agent-card.json") {
        return mas_spiffe_proxy_agent_card(&state, agent).await;
    }

    let request_id = Uuid::new_v4().to_string();
    let method = match reqwest::Method::from_bytes(request.method().as_str().as_bytes()) {
        Ok(method) => method,
        Err(_) => return ApiError::new(StatusCode::BAD_REQUEST, "invalid HTTP method").into_response(),
    };
    let mut target_url = format!("{}{}", state.praxis_base_url, path);
    if let Some(query) = request.uri().query() {
        target_url.push('?');
        target_url.push_str(query);
    }
    let headers = request.headers().clone();
    let body = match axum::body::to_bytes(request.into_body(), MAX_MAS_PROXY_BODY_BYTES).await {
        Ok(body) => body,
        Err(_) => return ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "request body is too large").into_response(),
    };
    let token = match fetch_workload_token(&state.audience).await {
        Ok(token) => token,
        Err(_) => {
            trace(
                "mas-spiffe-proxy",
                "svid_unavailable",
                json!({"request_id": request_id, "path": path}),
            );
            return ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "worker workload identity is unavailable",
            )
            .into_response();
        },
    };
    let authorization = match HeaderValue::from_str(&format!("Bearer {}", token.as_str())) {
        Ok(value) => value,
        Err(_) => {
            trace(
                "mas-spiffe-proxy",
                "svid_invalid",
                json!({"request_id": request_id, "path": path}),
            );
            return ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "worker workload identity is invalid")
                .into_response();
        },
    };
    let request_id_header = match HeaderValue::from_str(&request_id) {
        Ok(value) => value,
        Err(_) => {
            return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "unable to create request ID").into_response();
        },
    };
    let mut upstream_request = state
        .client
        .request(method, target_url)
        .header(header::AUTHORIZATION, authorization)
        .header("x-request-id", request_id_header.clone());
    for (name, value) in &headers {
        if should_forward_mas_proxy_request_header(name.as_str(), &headers) {
            upstream_request = upstream_request.header(name, value);
        }
    }
    let upstream = match upstream_request.body(body).send().await {
        Ok(response) => response,
        Err(_) => {
            trace(
                "mas-spiffe-proxy",
                "upstream_error",
                json!({"request_id": request_id, "path": path}),
            );
            return ApiError::new(StatusCode::BAD_GATEWAY, "Praxis request failed").into_response();
        },
    };
    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let response_body = Body::from_stream(upstream.bytes_stream());
    let mut response = Response::new(response_body);
    *response.status_mut() = status;
    for (name, value) in &upstream_headers {
        if !is_hop_by_hop_header(name.as_str(), &upstream_headers) {
            response.headers_mut().append(name.clone(), value.clone());
        }
    }
    response
        .headers_mut()
        .insert(axum::http::HeaderName::from_static("x-request-id"), request_id_header);
    trace(
        "mas-spiffe-proxy",
        "praxis_response",
        json!({"request_id": request_id, "path": path, "status": status.as_u16()}),
    );
    response
}

fn mas_proxy_agent_for_path(path: &str) -> Option<&'static str> {
    ["agent-a", "agent-b"].into_iter().find(|agent| {
        if path == format!("/{agent}") || path == format!("/{agent}/") {
            return true;
        }
        let Some(suffix) = path.strip_prefix(&format!("/{agent}/")) else {
            return false;
        };
        suffix.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':'))
        })
    })
}

fn should_forward_mas_proxy_request_header(name: &str, headers: &HeaderMap) -> bool {
    !is_hop_by_hop_header(name, headers)
        && !matches!(
            name,
            "authorization"
                | "cookie"
                | "host"
                | "content-length"
                | "x-api-key"
                | "x-request-id"
                | "x-real-ip"
                | "forwarded"
                | "proxy-authorization"
                | "proxy-connection"
                | "x-original-url"
                | "x-rewrite-url"
        )
        && !name.starts_with("x-workflow-")
        && !name.starts_with("x-spiffe-")
        && !name.starts_with("x-forwarded-")
        && !name.starts_with("x-auth-")
        && !name.starts_with("x-access-")
        && !name.starts_with("x-token-")
        && !name.starts_with("x-praxis-")
        && !name.starts_with("x-envoy-")
}

fn is_hop_by_hop_header(name: &str, headers: &HeaderMap) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    ) || headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|connection| {
            connection
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(name))
        })
}

async fn mas_spiffe_proxy_agent_card(state: &MasSpiffeProxyState, agent: &str) -> Response {
    let Some(card_url) = state.agent_card_urls.get(agent) else {
        return ApiError::new(StatusCode::NOT_FOUND, "Agent Card not found").into_response();
    };
    let upstream = match state.client.get(card_url).send().await {
        Ok(response) if response.status().is_success() => response,
        _ => return ApiError::new(StatusCode::BAD_GATEWAY, "unable to load the Agent Card").into_response(),
    };
    let mut card: Value = match upstream.json().await {
        Ok(card) => card,
        Err(_) => return ApiError::new(StatusCode::BAD_GATEWAY, "invalid Agent Card response").into_response(),
    };
    let Some(interfaces) = card.get_mut("supportedInterfaces").and_then(Value::as_array_mut) else {
        return ApiError::new(StatusCode::BAD_GATEWAY, "Agent Card has no supported interfaces").into_response();
    };
    if interfaces.is_empty() {
        return ApiError::new(StatusCode::BAD_GATEWAY, "Agent Card has no supported interfaces").into_response();
    }
    for interface in interfaces {
        let Some(binding) = interface.get("protocolBinding").and_then(Value::as_str) else {
            return ApiError::new(StatusCode::BAD_GATEWAY, "Agent Card interface has no protocol binding")
                .into_response();
        };
        let path = match binding {
            "HTTP+JSON" => format!("/{agent}"),
            "JSONRPC" => format!("/{agent}/"),
            _ => return ApiError::new(StatusCode::BAD_GATEWAY, "Agent Card protocol is not supported").into_response(),
        };
        interface["url"] = json!(format!("{}{path}", state.public_base_url));
    }
    Json(card).into_response()
}

async fn run_mas_acme_agent() -> Result<(), String> {
    let issuer = required_https_url("MAS_SSO_ISSUER")?.trim_end_matches('/').to_owned();
    let assertion_audience = required_https_url("MAS_CLIENT_ASSERTION_AUDIENCE")?;
    let expected_spiffe_id = required_env("MAS_EXPECTED_SPIFFE_ID")?;
    let mas_url = required_https_url("MAS_PUBLIC_URL")?.trim_end_matches('/').to_owned();
    let blueprint_id = required_env("MAS_BLUEPRINT_ID")?;
    let expected_agent_a_uid = required_env("MAS_EXPECTED_AGENT_A_UID")?;
    let expected_agent_b_uid = required_env("MAS_EXPECTED_AGENT_B_UID")?;
    let expected_agent_uids = BTreeSet::from([expected_agent_a_uid.clone(), expected_agent_b_uid.clone()]);
    if expected_agent_uids.len() != 2 {
        return Err("expected Agent A and Agent B UIDs must be distinct".to_owned());
    }
    let delegation_enabled = env::var("MAS_DELEGATION_ENABLED").as_deref() == Ok("true");
    let managed_evidence = if delegation_enabled {
        Some(ManagedMasEvidenceConfig {
            agents: [
                ExpectedMasAgent {
                    uid: expected_agent_a_uid,
                    name: "agent-a",
                    audience: required_env("MAS_EXPECTED_AGENT_A_AUDIENCE")?,
                },
                ExpectedMasAgent {
                    uid: expected_agent_b_uid,
                    name: "agent-b",
                    audience: required_env("MAS_EXPECTED_AGENT_B_AUDIENCE")?,
                },
            ],
            praxis_spiffe_id: required_env("MAS_EXPECTED_PRAXIS_SPIFFE_ID")?,
            require_post_expiry_tokens: parse_optional_bool(
                "MAS_REQUIRE_POST_EXPIRY_TOKENS",
                env::var("MAS_REQUIRE_POST_EXPIRY_TOKENS").ok().as_deref(),
            )?,
        })
    } else {
        None
    };
    let workflow_timeout_seconds = required_positive_seconds("MAS_WORKFLOW_TIMEOUT_SECONDS")?;
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "unable to create HTTPS client".to_owned())?;
    let workload_api = WorkloadApiClient::connect_env()
        .await
        .map_err(|_| "SPIFFE Workload API connection failed".to_owned())?;
    let (mut access_token, token_lifetime_seconds) = obtain_mas_workload_token(
        &client,
        &workload_api,
        &issuer,
        &assertion_audience,
        &expected_spiffe_id,
    )
    .await?;
    let mut token_expires_at = tokio::time::Instant::now() + Duration::from_secs(token_lifetime_seconds);

    println!("ACME_MAS_SUBMISSION_STARTED spiffe_id={expected_spiffe_id}");
    let mut context = MasAcmeContext {
        client: &client,
        workload_api: &workload_api,
        mas_url: &mas_url,
        issuer: &issuer,
        assertion_audience: &assertion_audience,
        expected_spiffe_id: &expected_spiffe_id,
        blueprint_id: &blueprint_id,
        delegation_enabled,
        expected_agent_uids: &expected_agent_uids,
        managed_evidence,
        workflow_timeout_seconds,
        access_token: &mut access_token,
        token_expires_at: &mut token_expires_at,
    };
    let (session_id, workflow_id, state) = run_mas_acceptance_session(&mut context).await?;
    println!("ACME_MAS_WORKFLOW_COMPLETED workflow_id={workflow_id}");
    trace(
        "mas-acme-agent",
        "mas_workflow_completed",
        json!({
            "caller_spiffe_id": expected_spiffe_id,
            "token_lifetime_seconds": token_lifetime_seconds,
            "session_id": session_id,
            "workflow_id": workflow_id,
            "state_fields": state.as_object().map(|object| object.keys().collect::<Vec<_>>()),
        }),
    );
    Ok(())
}

async fn run_mas_acceptance_session(context: &mut MasAcmeContext<'_>) -> Result<(String, String, Value), String> {
    if context.delegation_enabled {
        return run_managed_mas_acceptance(context).await;
    }
    context.refresh_workload_token_if_needed().await?;
    let create_response = context
        .client
        .post(format!("{}/api/sessions/user.session.create", context.mas_url))
        .bearer_auth(context.access_token.as_str())
        .json(&json!({"blueprintId": context.blueprint_id, "metadata": {}}))
        .send()
        .await
        .map_err(|_| "MAS session creation request failed".to_owned())?;
    if create_response.status() != StatusCode::OK {
        return Err(format!(
            "MAS session creation returned HTTP {}",
            create_response.status()
        ));
    }
    let session_id: String = create_response
        .json()
        .await
        .map_err(|_| "MAS session creation response was malformed".to_owned())?;
    if session_id.is_empty() {
        return Err("MAS session creation response did not contain a session ID".to_owned());
    }
    println!("ACME_MAS_SESSION_CREATED session_id={session_id}");

    let execution_result = async {
        context.refresh_workload_token_if_needed().await?;
        let submit_response = context
            .client
            .post(format!("{}/api/sessions/user.session.submit", context.mas_url))
            .bearer_auth(context.access_token.as_str())
            .json(&json!({
                "sessionId": session_id,
            "inputs": {
                "user_prompt": "Ask Agent A and Agent B to independently report that they can execute one workflow step through Praxis, then summarize both results."
            },
                "scope": "public"
            }))
            .send()
            .await
            .map_err(|_| "MAS session submission request failed".to_owned())?;
        if submit_response.status() != StatusCode::ACCEPTED {
            return Err(format!(
                "MAS session submission returned HTTP {}",
                submit_response.status()
            ));
        }
        let submission: Value = submit_response
            .json()
            .await
            .map_err(|_| "MAS session submission response was malformed".to_owned())?;
        let workflow_id = submission
            .get("workflowId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "MAS session submission response did not contain a workflow ID".to_owned())?;
        if submission.get("sessionId").and_then(Value::as_str) != Some(session_id.as_str()) {
            return Err("MAS session submission response changed the session ID".to_owned());
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(context.workflow_timeout_seconds);
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err("MAS workflow did not complete before the ACME test deadline".to_owned());
            }
            sleep(Duration::from_secs(2)).await;
            context.refresh_workload_token_if_needed().await?;
            let status_response = context
                .client
                .get(format!("{}/api/sessions/session.status.get", context.mas_url))
                .query(&[("sessionId", session_id.as_str())])
                .bearer_auth(context.access_token.as_str())
                .send()
                .await
                .map_err(|_| "MAS session status request failed".to_owned())?;
            if status_response.status() != StatusCode::OK {
                return Err(format!("MAS session status returned HTTP {}", status_response.status()));
            }
            let status: Value = status_response
                .json()
                .await
                .map_err(|_| "MAS session status response was malformed".to_owned())?;
            match status.as_str() {
                Some("COMPLETED") => break,
                Some("FAILED" | "CANCELLED") => {
                    return Err(format!(
                        "MAS workflow ended with {}",
                        status.as_str().unwrap_or("unknown status")
                    ));
                },
                Some(_) => continue,
                None => return Err("MAS session status response was not a string".to_owned()),
            }
        }

        context.refresh_workload_token_if_needed().await?;
        let state_response = context
            .client
            .get(format!("{}/api/sessions/session.state.get", context.mas_url))
            .query(&[("sessionId", session_id.as_str())])
            .bearer_auth(context.access_token.as_str())
            .send()
            .await
            .map_err(|_| "MAS session state request failed".to_owned())?;
        if state_response.status() != StatusCode::OK {
            return Err(format!("MAS session state returned HTTP {}", state_response.status()));
        }
        let state: Value = state_response
            .json()
            .await
            .map_err(|_| "MAS session state response was malformed".to_owned())?;
        if !state.is_object() {
            return Err("MAS session state response was not an object".to_owned());
        }
        verify_mas_agent_state(&state, context.expected_agent_uids)?;
        Ok((workflow_id.to_owned(), state))
    }
    .await;

    let cleanup_result = cleanup_mas_session(context, &session_id).await;
    let (workflow_id, state) = match execution_result {
        Ok(result) => result,
        Err(execution_error) => {
            if let Err(cleanup_error) = cleanup_result {
                eprintln!("ACME_MAS_SESSION_CLEANUP_FAILED error={cleanup_error}");
            }
            return Err(execution_error);
        },
    };
    if let Err(cleanup_error) = cleanup_result {
        eprintln!("ACME_MAS_SESSION_CLEANUP_SKIPPED error={cleanup_error}");
    }
    Ok((session_id, workflow_id, state))
}

const MANAGED_MAS_ROOT: &str = "/_praxis/mas/runs";

fn managed_run_id(record: &Value) -> Result<&str, String> {
    record
        .get("execution_id")
        .and_then(Value::as_str)
        .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| "Praxis did not return a valid execution reference".to_owned())
}

fn managed_run_completed(record: &Value) -> Result<bool, String> {
    if record.get("phase").and_then(Value::as_str) != Some("REVOKED") {
        return Ok(false);
    }
    if record.get("outcome").and_then(Value::as_str) != Some("COMPLETED") {
        return Err("Praxis run ended without a successful MAS outcome".to_owned());
    }
    if record.get("cleanup_pending").and_then(Value::as_bool) != Some(false) {
        return Err("Praxis run still has pending revocation".to_owned());
    }
    Ok(true)
}

async fn run_managed_mas_acceptance(context: &mut MasAcmeContext<'_>) -> Result<(String, String, Value), String> {
    context.refresh_workload_token_if_needed().await?;
    let reserve = context
        .client
        .post(format!("{}{MANAGED_MAS_ROOT}", context.mas_url))
        .bearer_auth(context.access_token.as_str())
        .json(&json!({}))
        .send()
        .await
        .map_err(|_| "Praxis run reservation failed".to_owned())?;
    if reserve.status() != StatusCode::CREATED {
        return Err(format!("Praxis run reservation returned HTTP {}", reserve.status()));
    }
    let reservation: Value = reserve
        .json()
        .await
        .map_err(|_| "Praxis reservation response was malformed".to_owned())?;
    let execution_id = managed_run_id(&reservation)?.to_owned();
    let run_url = format!("{}{MANAGED_MAS_ROOT}/{execution_id}", context.mas_url);
    println!("ACME_PRAXIS_RUN_RESERVED execution_id={execution_id}");
    context.refresh_workload_token_if_needed().await?;
    // Preserve the original submission authorization independently of any
    // refreshed bearer used later to read the owner-checked result.
    let claims = selected_token_claims(context.access_token.as_str());
    trace(
        "mas-acme-agent",
        "praxis_initiating_authorization",
        json!({
            "execution_id": execution_id,
            "issuer": claims.get("iss"),
            "subject": claims.get("sub"),
            "audience": claims.get("aud"),
            "scope": claims.get("scope"),
            "issued_at": claims.get("iat"),
            "expires_at": claims.get("exp"),
        }),
    );
    // Exactly one submit attempt. A lost response is reconciled by reading the
    // already known run; it must never cause another MAS graph submission.
    let submitted = context.client.post(format!("{run_url}/submit"))
        .bearer_auth(context.access_token.as_str())
        .json(&json!({"inputs":{"user_prompt":"Ask Agent A and Agent B to independently report that they can execute one workflow step through Praxis, then summarize both results."}}))
        .send().await;
    if let Ok(response) = submitted
        && response.status() != StatusCode::ACCEPTED
    {
        return Err(format!("Praxis run submission returned HTTP {}", response.status()));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(context.workflow_timeout_seconds);
    let mut previous_phase = None::<String>;
    let completed = loop {
        if tokio::time::Instant::now() >= deadline {
            // The adapter continues observation and cleanup independently; a
            // caller timeout must not revoke a possibly running execution.
            return Err("Praxis run did not finish before the ACME deadline".to_owned());
        }
        sleep(Duration::from_secs(2)).await;
        context.refresh_workload_token_if_needed().await?;
        let response = context
            .client
            .get(&run_url)
            .bearer_auth(context.access_token.as_str())
            .send()
            .await
            .map_err(|_| "Praxis run status request failed".to_owned())?;
        if response.status() != StatusCode::OK {
            return Err(format!("Praxis run status returned HTTP {}", response.status()));
        }
        let record: Value = response
            .json()
            .await
            .map_err(|_| "Praxis run status response was malformed".to_owned())?;
        if managed_run_id(&record)? != execution_id {
            return Err("Praxis run status changed the execution reference".to_owned());
        }
        let phase = record.get("phase").and_then(Value::as_str);
        if phase != previous_phase.as_deref() {
            trace(
                "mas-acme-agent",
                "praxis_run_observed",
                json!({
                    "execution_id": execution_id,
                    "phase": phase,
                    "mas_session_id": record.get("mas_session_id"),
                    "mas_workflow_id": record.get("mas_workflow_id"),
                    "outcome": record.get("outcome"),
                }),
            );
            previous_phase = phase.map(str::to_owned);
        }
        if managed_run_completed(&record)? {
            break record;
        }
    };
    let session_id = completed
        .get("mas_session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Completed Praxis run omitted its MAS session".to_owned())?
        .to_owned();
    let workflow_id = completed
        .get("mas_workflow_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Completed Praxis run omitted its MAS workflow".to_owned())?
        .to_owned();
    context.refresh_workload_token_if_needed().await?;
    let response = context
        .client
        .get(format!("{run_url}/state"))
        .bearer_auth(context.access_token.as_str())
        .send()
        .await
        .map_err(|_| "Praxis run result request failed".to_owned())?;
    if response.status() != StatusCode::OK {
        return Err(format!("Praxis run result returned HTTP {}", response.status()));
    }
    let state: Value = response
        .json()
        .await
        .map_err(|_| "Praxis run result was malformed".to_owned())?;
    if state.pointer("/turn_observability/turn_id").and_then(Value::as_str) != Some(workflow_id.as_str()) {
        return Err("Praxis result does not belong to the original MAS workflow".to_owned());
    }
    verify_mas_agent_state(&state, context.expected_agent_uids)?;
    let evidence_config = context
        .managed_evidence
        .as_ref()
        .ok_or_else(|| "Managed MAS evidence configuration is missing".to_owned())?;
    let agent_evidence = verify_managed_mas_agent_evidence(&state, &claims, evidence_config, unix_seconds()?)?;
    trace(
        "mas-acme-agent",
        "praxis_agent_evidence_verified",
        json!({"execution_id": execution_id, "agents": agent_evidence,
            "post_expiry_tokens_required": evidence_config.require_post_expiry_tokens}),
    );
    trace(
        "mas-acme-agent",
        "praxis_delegation_revoked",
        json!({"execution_id":execution_id,"session_id":session_id,"workflow_id":workflow_id}),
    );
    // Retain the dedicated session and blueprint for MAS history and results.
    Ok((session_id, workflow_id, state))
}

/// Check the controlled Agents' redacted evidence after MAS has independently
/// reported successful dispatches and results. The Agents still verify token
/// signatures; this check compares their results with the initiating identity.
fn verify_managed_mas_agent_evidence(
    state: &Value,
    initial_claims: &Value,
    config: &ManagedMasEvidenceConfig,
    now: u64,
) -> Result<Vec<Value>, String> {
    let initial_issuer = initial_claims
        .get("iss")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let initial_subject = initial_claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let initial_issued_at = initial_claims.get("iat").and_then(Value::as_u64);
    let initial_expires_at = initial_claims.get("exp").and_then(Value::as_u64);
    let (Some(initial_issuer), Some(initial_subject), Some(initial_issued_at), Some(initial_expires_at)) =
        (initial_issuer, initial_subject, initial_issued_at, initial_expires_at)
    else {
        return Err("Initiating MAS authorization omitted required acceptance claims".to_owned());
    };
    if initial_issued_at >= initial_expires_at || initial_issued_at > now {
        return Err("Initiating MAS authorization has invalid acceptance timestamps".to_owned());
    }
    let responses = state
        .pointer("/turn_observability/sub_agent_responses")
        .and_then(Value::as_object)
        .ok_or_else(|| "Managed MAS result omitted Agent evidence".to_owned())?;
    if responses.len() != config.agents.len() {
        return Err("Managed MAS result must contain exactly one result per expected Agent".to_owned());
    }
    let mut verified = Vec::with_capacity(config.agents.len());
    for expected in &config.agents {
        let mut matching = responses
            .values()
            .filter(|response| response.get("agent_uid").and_then(Value::as_str) == Some(expected.uid.as_str()));
        let response = matching
            .next()
            .ok_or_else(|| format!("Managed MAS result omitted evidence for {}", expected.uid))?;
        if matching.next().is_some() || response.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(format!(
                "Managed MAS result has duplicate or unsuccessful evidence for {}",
                expected.uid
            ));
        }
        let evidence: Value = response
            .get("content")
            .and_then(Value::as_str)
            .and_then(|content| serde_json::from_str(content).ok())
            .ok_or_else(|| format!("Managed MAS Agent {} returned invalid JSON evidence", expected.uid))?;
        let claims = evidence.pointer("/delegated_token/claims").unwrap_or(&Value::Null);
        if evidence.get("agent").and_then(Value::as_str) != Some(expected.name)
            || evidence.get("audience").and_then(Value::as_str) != Some(expected.audience.as_str())
            || !audiences(&claims["aud"])
                .iter()
                .any(|audience| audience == &expected.audience)
            || evidence.get("caller_spiffe_id").and_then(Value::as_str) != Some(config.praxis_spiffe_id.as_str())
        {
            return Err(format!(
                "Managed MAS Agent {} returned the wrong target or caller identity",
                expected.uid
            ));
        }
        if claims.get("iss").and_then(Value::as_str) != Some(initial_issuer)
            || claims.get("sub").and_then(Value::as_str) != Some(initial_subject)
            || evidence.get("subject").and_then(Value::as_str) != Some(initial_subject)
        {
            return Err(format!(
                "Managed MAS Agent {} changed the initiating OAuth identity",
                expected.uid
            ));
        }
        if !claims
            .get("scope")
            .and_then(Value::as_str)
            .is_some_and(|scope| scope.split_ascii_whitespace().any(|value| value == "agent.invoke"))
        {
            return Err(format!(
                "Managed MAS Agent {} omitted the required delegated scope",
                expected.uid
            ));
        }
        let issued_at = claims.get("iat").and_then(Value::as_u64);
        let expires_at = claims.get("exp").and_then(Value::as_u64);
        let validated_at = evidence.get("validated_at").and_then(Value::as_u64);
        let (Some(issued_at), Some(expires_at), Some(validated_at)) = (issued_at, expires_at, validated_at) else {
            return Err(format!(
                "Managed MAS Agent {} omitted token validation timestamps",
                expected.uid
            ));
        };
        if issued_at > validated_at
            || validated_at >= expires_at
            || validated_at < initial_issued_at
            || validated_at > now
            || evidence.get("expires_at").and_then(Value::as_u64) != Some(expires_at)
            || (config.require_post_expiry_tokens && issued_at <= initial_expires_at)
        {
            return Err(format!(
                "Managed MAS Agent {} returned invalid token validation timestamps",
                expected.uid
            ));
        }
        if evidence.get("task_state").and_then(Value::as_str) != Some("TASK_STATE_COMPLETED")
            || evidence.get("internal_headers_absent").and_then(Value::as_bool) != Some(true)
            || evidence.get("authorization_header_present").and_then(Value::as_bool) != Some(true)
        {
            return Err(format!(
                "Managed MAS Agent {} did not prove completion and clean authorization headers",
                expected.uid
            ));
        }
        verified.push(json!({
            "agent_uid": expected.uid,
            "agent": expected.name,
            "caller_spiffe_id": config.praxis_spiffe_id,
            "task_state": "TASK_STATE_COMPLETED",
            "validated_at": validated_at,
            "delegated_token": {"claims": selected_claims(claims)},
        }));
    }
    Ok(verified)
}

fn verify_mas_agent_state(state: &Value, expected_agent_uids: &BTreeSet<String>) -> Result<(), String> {
    let observability = state.get("turn_observability").and_then(Value::as_object);
    let delegation_count = observability
        .and_then(|value| value.get("delegation_dispatches"))
        .map(json_collection_len)
        .unwrap_or_default();
    let agent_response_count = observability
        .and_then(|value| value.get("sub_agent_responses"))
        .map(json_collection_len)
        .unwrap_or_default();
    let successful_agent_uids = mas_state_successful_agent_uids(state);
    let successful_dispatch_uids = mas_state_successful_dispatch_uids(state);
    let agent_results_successful = mas_state_has_expected_agent_results(state, expected_agent_uids);
    let agent_failure_recorded = mas_state_contains_agent_failure(state);
    if delegation_count < 2 || agent_response_count < 2 || !agent_results_successful || agent_failure_recorded {
        return Err(format!(
            "MAS workflow did not produce successful responses from the expected Agents (expected_agents={:?}, dispatches={delegation_count}, responses={agent_response_count}, successful_agents={successful_agent_uids:?}, successful_dispatches={successful_dispatch_uids:?}, failure_recorded={agent_failure_recorded})",
            expected_agent_uids
        ));
    }
    trace(
        "mas-acme-agent",
        "mas_agent_results",
        json!({
            "successful_agent_uids": successful_agent_uids,
            "successful_dispatch_uids": successful_dispatch_uids,
            "expected_agent_uids": expected_agent_uids,
        }),
    );
    Ok(())
}

fn json_collection_len(value: &Value) -> usize {
    value
        .as_array()
        .map(Vec::len)
        .or_else(|| value.as_object().map(serde_json::Map::len))
        .unwrap_or_default()
}

fn mas_state_successful_agent_uids(state: &Value) -> BTreeSet<String> {
    state
        .get("turn_observability")
        .and_then(|value| value.get("sub_agent_responses"))
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|responses| responses.values())
        .filter(|response| {
            response.get("success").and_then(Value::as_bool) == Some(true)
                && response
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| !content.trim().is_empty())
        })
        .filter_map(|response| response.get("agent_uid").and_then(Value::as_str))
        .filter(|agent_uid| !agent_uid.is_empty())
        .map(str::to_owned)
        .collect()
}

fn mas_state_successful_dispatch_uids(state: &Value) -> BTreeSet<String> {
    state
        .get("turn_observability")
        .and_then(|value| value.get("delegation_dispatches"))
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|dispatches| dispatches.values())
        .filter(|dispatch| dispatch.get("success").and_then(Value::as_bool) == Some(true))
        .filter_map(|dispatch| dispatch.get("target_agent_uid").and_then(Value::as_str))
        .filter(|agent_uid| !agent_uid.is_empty())
        .map(str::to_owned)
        .collect()
}

fn mas_state_has_expected_agent_results(state: &Value, expected_agent_uids: &BTreeSet<String>) -> bool {
    if expected_agent_uids.len() != 2 {
        return false;
    }
    expected_agent_uids.is_subset(&mas_state_successful_agent_uids(state))
        && expected_agent_uids.is_subset(&mas_state_successful_dispatch_uids(state))
        && mas_state_successful_agent_uids(state).is_subset(&mas_state_successful_dispatch_uids(state))
}

fn mas_state_contains_agent_failure(value: &Value) -> bool {
    match value {
        Value::String(message) => {
            let message = message.to_ascii_lowercase();
            ["http error ", "unauthorized", "failed to delegate", "a2a.task_error"]
                .iter()
                .any(|marker| message.contains(marker))
        },
        Value::Array(values) => values.iter().any(mas_state_contains_agent_failure),
        Value::Object(object) => object.iter().any(|(key, value)| {
            let key = key.to_ascii_lowercase();
            let failed_status = matches!(key.as_str(), "status" | "state")
                && value.as_str().is_some_and(|status| {
                    matches!(
                        status.to_ascii_lowercase().as_str(),
                        "failed" | "error" | "rejected" | "unauthorized" | "cancelled"
                    )
                });
            let error_field = matches!(key.as_str(), "error" | "failure")
                && !value.is_null()
                && value != &Value::Bool(false)
                && value.as_str() != Some("");
            failed_status || error_field || mas_state_contains_agent_failure(value)
        }),
        _ => false,
    }
}

async fn cleanup_mas_session(context: &mut MasAcmeContext<'_>, session_id: &str) -> Result<(), String> {
    context.refresh_workload_token_if_needed().await?;
    let response = context
        .client
        .delete(format!("{}/api/sessions/session.delete", context.mas_url))
        .query(&[("sessionId", session_id)])
        .bearer_auth(context.access_token.as_str())
        .send()
        .await
        .map_err(|_| "MAS session cleanup request failed".to_owned())?;
    if !response.status().is_success() {
        return Err(format!("MAS session cleanup returned HTTP {}", response.status()));
    }
    Ok(())
}

impl MasAcmeContext<'_> {
    async fn refresh_workload_token_if_needed(&mut self) -> Result<(), String> {
        if tokio::time::Instant::now() + Duration::from_secs(15) < *self.token_expires_at {
            return Ok(());
        }
        let (renewed_token, lifetime_seconds) = obtain_mas_workload_token(
            self.client,
            self.workload_api,
            self.issuer,
            self.assertion_audience,
            self.expected_spiffe_id,
        )
        .await?;
        *self.access_token = renewed_token;
        *self.token_expires_at = tokio::time::Instant::now() + Duration::from_secs(lifetime_seconds);
        Ok(())
    }
}

async fn obtain_mas_workload_token(
    client: &Client,
    workload_api: &WorkloadApiClient,
    issuer: &str,
    assertion_audience: &str,
    expected_spiffe_id: &str,
) -> Result<(Zeroizing<String>, u64), String> {
    let caller_svid = fetch_workload_token(assertion_audience)
        .await
        .map_err(|_| "ACME workload JWT-SVID fetch failed".to_owned())?;
    let caller_identity = workload_api
        .validate_jwt_token(assertion_audience, caller_svid.as_str())
        .await
        .map_err(|_| "ACME workload JWT-SVID validation failed".to_owned())?;
    if caller_identity.spiffe_id().to_string() != expected_spiffe_id {
        return Err("ACME workload SPIFFE ID did not match the configured federation client".to_owned());
    }
    let response = client
        .post(format!("{issuer}/protocol/openid-connect/token"))
        .form(&[
            ("grant_type", "client_credentials"),
            ("client_assertion_type", SPIFFE_CLIENT_ASSERTION_TYPE),
            ("client_assertion", caller_svid.as_str()),
        ])
        .send()
        .await
        .map_err(|_| "ACME workload token request failed".to_owned())?;
    if response.status() != StatusCode::OK {
        return Err(format!(
            "OAuth issuer rejected the ACME workload token request with HTTP {}",
            response.status()
        ));
    }
    let mut response_body = Zeroizing::new(
        response
            .text()
            .await
            .map_err(|_| "ACME workload token response was unreadable".to_owned())?,
    );
    let mut token_response: MasOAuthTokenResponse = serde_json::from_str(response_body.as_str())
        .map_err(|_| "ACME workload token response was malformed".to_owned())?;
    let access_token = Zeroizing::new(std::mem::take(&mut token_response.access_token));
    let is_bearer = token_response.token_type.eq_ignore_ascii_case("Bearer");
    let expires_in = token_response.expires_in.filter(|seconds| *seconds > 0);
    drop(token_response);
    response_body.zeroize();
    if access_token.is_empty() {
        return Err("OAuth issuer response did not contain an access token".to_owned());
    }
    if !is_bearer {
        return Err("OAuth issuer returned an unsupported token type".to_owned());
    }
    let expires_in =
        expires_in.ok_or_else(|| "OAuth issuer response did not contain a valid token lifetime".to_owned())?;
    Ok((access_token, expires_in))
}

#[derive(Deserialize)]
struct MasOAuthTokenResponse {
    access_token: String,
    token_type: String,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

impl Drop for MasOAuthTokenResponse {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
        if let Some(token) = &mut self.id_token {
            token.zeroize();
        }
    }
}

fn required_positive_seconds(name: &str) -> Result<u64, String> {
    let value = required_env(name)?;
    value
        .parse::<u64>()
        .ok()
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| format!("{name} must be a positive integer"))
}

async fn verify_workload_api() -> Result<(), String> {
    let audience = required_env("WORKLOAD_CHECK_AUDIENCE")?;
    let client = WorkloadApiClient::connect_env()
        .await
        .map_err(|_| "SPIFFE Workload API connection failed".to_owned())?;
    let token = client
        .fetch_jwt_token([audience.as_str()], None)
        .await
        .map(Zeroizing::new)
        .map_err(|_| "SPIFFE JWT-SVID fetch failed".to_owned())?;
    let validated = client
        .validate_jwt_token(&audience, token.as_str())
        .await
        .map_err(|_| "SPIFFE JWT-SVID validation failed".to_owned())?;
    println!("spiffe_id={}", validated.spiffe_id());
    Ok(())
}

async fn fetch_workload_token(audience: &str) -> Result<Zeroizing<String>, ()> {
    let client = WorkloadApiClient::connect_env().await.map_err(|_| ())?;
    let token = client.fetch_jwt_token([audience], None).await.map_err(|_| ())?;
    Ok(Zeroizing::new(token))
}

fn agent_config(role: &str, client: Client) -> Result<AgentConfig, String> {
    let name = role.to_owned();
    let prefix = match role {
        "agent-a" => "AGENT_A",
        "agent-b" => "AGENT_B",
        _ => return Err("unsupported Agent role".to_owned()),
    };
    let audience = required_env(&format!("{prefix}_OAUTH_AUDIENCE"))?;
    let issuer = required_env(&format!("{prefix}_OAUTH_ISSUER"))?;
    let required_scope = env::var(format!("{prefix}_REQUIRED_SCOPE")).unwrap_or_else(|_| "agent.invoke".to_owned());
    let workload_jwt_svid_audience = required_env(&format!("{prefix}_WORKLOAD_JWT_SVID_AUDIENCE"))?;
    let expected_caller_spiffe_id = required_env(&format!("{prefix}_EXPECTED_CALLER_SPIFFE_ID"))?;
    let delegation_enabled = parse_optional_bool(
        "MAS_DELEGATION_ENABLED",
        env::var("MAS_DELEGATION_ENABLED").ok().as_deref(),
    )?;
    let jwks_url = required_https_url(&format!("{prefix}_JWKS_URL"))?;
    let verifier = JwtVerifier {
        client,
        issuer: issuer.clone(),
        audience: audience.clone(),
        jwks_url,
    };
    Ok(AgentConfig {
        name,
        audience,
        issuer,
        required_scope,
        workload_jwt_svid_audience,
        expected_caller_spiffe_id,
        delegation_enabled,
        verifier,
    })
}

fn required_env(name: &str) -> Result<String, String> {
    let value = env::var(name).map_err(|_| format!("{name} is required"))?;
    if value.trim().is_empty() || value.trim() != value {
        return Err(format!("{name} must be non-empty and have no surrounding whitespace"));
    }
    Ok(value)
}

fn parse_optional_bool(name: &str, value: Option<&str>) -> Result<bool, String> {
    match value {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        _ => Err(format!("{name} must be true or false")),
    }
}

fn unix_seconds() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .map_err(|_| "System time is before the Unix epoch".to_owned())
}

fn required_https_url(name: &str) -> Result<String, String> {
    let value = required_env(name)?;
    if !value.starts_with("https://") || value.ends_with('/') {
        return Err(format!("{name} must be an absolute HTTPS URL without a trailing slash"));
    }
    Ok(value)
}

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn agent_card(State(state): State<AppState>) -> Response {
    let Role::Agent(config) = &state.role;
    let name = if config.name == "agent-a" { "Agent A" } else { "Agent B" };
    let description = "Accepts a workflow step through Praxis delegation.";
    let url = match config.name.as_str() {
        "agent-a" => env::var("AGENT_A_PUBLIC_URL").unwrap_or_else(|_| "https://agent-a.invalid".to_owned()),
        _ => env::var("AGENT_B_PUBLIC_URL").unwrap_or_else(|_| "https://agent-b.invalid".to_owned()),
    };
    let mut supported_interfaces =
        vec![json!({"url": url, "protocolBinding": "HTTP+JSON", "protocolVersion": A2A_VERSION})];
    supported_interfaces
        .push(json!({"url": format!("{url}/"), "protocolBinding": "JSONRPC", "protocolVersion": A2A_VERSION}));
    let card = json!({
        "name": name,
        "description": description,
        "version": "0.1.0",
        "supportedInterfaces": supported_interfaces,
        "capabilities": {"streaming": false, "pushNotifications": false},
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain", "application/json"],
        "securitySchemes": {"bearerAuth": {
            "httpAuthSecurityScheme": {
                "description": "Caller SPIFFE JWT-SVID used to authenticate to Praxis.",
                "scheme": "Bearer",
                "bearerFormat": "JWT"
            }
        }},
        "securityRequirements": [{"schemes": {"bearerAuth": {"list": []}}}],
        "skills": [{
            "id": "workflow.execute",
            "name": "Execute workflow step",
            "description": "Executes one deterministic workflow step and returns redacted token validation evidence.",
            "tags": ["workflow", "delegation"],
            "examples": ["Execute the delegated workflow step"]
        }]
    });
    json_response(StatusCode::OK, A2A_CONTENT_TYPE, card)
}

async fn send_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<A2aRequest>,
) -> Result<Response, ApiError> {
    if headers.get("A2A-Version").and_then(|value| value.to_str().ok()) != Some(A2A_VERSION) {
        return Err(ApiError::with_reason(
            StatusCode::BAD_REQUEST,
            "unsupported A2A version",
            "VERSION_NOT_SUPPORTED",
        ));
    }
    let Role::Agent(config) = &state.role;
    run_agent_step(config, headers, request).await
}

async fn run_agent_step(config: &AgentConfig, headers: HeaderMap, request: A2aRequest) -> Result<Response, ApiError> {
    let authenticated = authenticate_agent_request(config, &headers).await?;
    authenticated_agent_step(config, headers, request, authenticated)
}

fn authenticated_agent_step(
    config: &AgentConfig,
    headers: HeaderMap,
    request: A2aRequest,
    authenticated: (String, Claims, Zeroizing<String>),
) -> Result<Response, ApiError> {
    let (caller_spiffe_id, claims, token) = authenticated;
    let validated_at = unix_seconds().map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unable to record token validation time",
        )
    })?;
    let task_state = "TASK_STATE_COMPLETED".to_owned();
    let token_evidence = if config.delegation_enabled {
        // Managed output never honors the compatibility raw-token debug flag.
        json!({"claims": selected_token_claims(token.as_str())})
    } else {
        token_record(token.as_str())
    };
    let internal_headers_absent = [
        WORKFLOW_HEADER,
        SESSION_HEADER,
        TARGETS_HEADER,
        SCOPE_HEADER,
        SUBJECT_TOKEN_HEADER,
    ]
    .iter()
    .all(|name| !headers.contains_key(*name));
    if !internal_headers_absent {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "workflow context reached target agent",
        ));
    }
    let message_id = request.message.message_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    if request
        .message
        .parts
        .iter()
        .all(|part| part.text.as_deref().unwrap_or_default().is_empty())
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "A2A message must contain text"));
    }
    trace(
        &config.name,
        "delegated_request_accepted",
        json!({
            "expected_audience": config.audience,
            "required_scope": config.required_scope,
            "caller_spiffe_id": caller_spiffe_id,
            "internal_headers_absent": internal_headers_absent,
            "inspected_internal_headers": [
                WORKFLOW_HEADER, SESSION_HEADER, TARGETS_HEADER, SCOPE_HEADER, SUBJECT_TOKEN_HEADER
            ],
            "received_headers": headers.keys().map(|name| name.as_str()).collect::<Vec<_>>(),
            "validated_at": validated_at,
            "delegated_token": token_evidence,
        }),
    );
    let evidence = json!({
        "agent": config.name,
        "caller_spiffe_id": caller_spiffe_id,
        "audience": config.audience,
        "expires_at": claims.exp,
        "subject": claims.sub,
        "internal_headers_absent": internal_headers_absent,
        "authorization_header_present": headers.contains_key(header::AUTHORIZATION),
        "task_state": task_state,
        "validated_at": validated_at,
        "delegated_token": token_evidence
    });
    let evidence_text = serde_json::to_string(&evidence)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "unable to form result"))?;
    let task = A2aTask {
        id: Uuid::new_v4().to_string(),
        context_id: message_id,
        status: A2aTaskStatus {
            state: task_state,
            message: None,
        },
        artifacts: Some(vec![A2aArtifact {
            artifact_id: format!("{}-result", config.name),
            parts: vec![A2aPartOut { text: evidence_text }],
        }]),
    };
    Ok(json_response(StatusCode::OK, A2A_CONTENT_TYPE, json!({"task": task})))
}

fn audiences(value: &Value) -> Vec<String> {
    match value {
        Value::String(value) => vec![value.clone()],
        Value::Array(values) => values.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// Validate Praxis's JWT-SVID and the target-specific OAuth access token.
async fn authenticate_agent_request(
    config: &AgentConfig,
    headers: &HeaderMap,
) -> Result<(String, Claims, Zeroizing<String>), ApiError> {
    let caller_spiffe_id =
        authenticate_workload_jwt_svid(headers, SPIFFE_JWT_SVID_HEADER, &config.workload_jwt_svid_audience).await?;
    if caller_spiffe_id != config.expected_caller_spiffe_id {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "caller workload identity is not authorized",
        ));
    }

    let token = bearer_token(headers)?;
    let claims = config.verifier.verify(token.as_str()).await?;
    let scopes = claims.scope.as_deref().unwrap_or_default().split_ascii_whitespace();
    if !scopes.into_iter().any(|scope| scope == config.required_scope) {
        trace(
            &config.name,
            "delegated_request_denied",
            json!({"reason": "required target scope missing", "required_scope": config.required_scope,
                   "presented_scope": claims.scope}),
        );
        return Err(ApiError::new(StatusCode::FORBIDDEN, "required target scope missing"));
    }
    if claims.iss != config.issuer
        || !audiences(&claims.aud)
            .iter()
            .any(|audience| audience == &config.audience)
    {
        trace(
            &config.name,
            "delegated_request_denied",
            json!({"reason": "target token claims mismatch", "expected_issuer": config.issuer,
                   "presented_issuer": claims.iss, "expected_audience": config.audience,
                   "presented_audience": claims.aud}),
        );
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "target token claims mismatch"));
    }
    Ok((caller_spiffe_id, claims, token))
}

/// Validate one raw JWT-SVID with the local SPIFFE Workload API.
async fn authenticate_workload_jwt_svid(
    headers: &HeaderMap,
    header_name: &str,
    audience: &str,
) -> Result<String, ApiError> {
    let mut values = headers.get_all(header_name).iter();
    let token = values
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty() && !value.contains(char::is_whitespace))
        .ok_or(ApiError::new(StatusCode::UNAUTHORIZED, "workload JWT-SVID required"))?;
    if values.next().is_some() {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "one workload JWT-SVID required",
        ));
    }
    validate_workload_jwt_svid(token, audience).await
}

async fn validate_workload_jwt_svid(token: &str, audience: &str) -> Result<String, ApiError> {
    let client = WorkloadApiClient::connect_env()
        .await
        .map_err(|_| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "SPIFFE Workload API unavailable"))?;
    let validated = client
        .validate_jwt_token(audience, token)
        .await
        .map_err(|_| ApiError::new(StatusCode::UNAUTHORIZED, "invalid workload JWT-SVID"))?;
    Ok(validated.spiffe_id().to_string())
}

fn bearer_token(headers: &HeaderMap) -> Result<Zeroizing<String>, ApiError> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::new(StatusCode::UNAUTHORIZED, "Bearer credential required"))?;
    if values.next().is_some() {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "one Bearer credential required",
        ));
    }
    let (scheme, token) = value
        .split_once(' ')
        .ok_or(ApiError::new(StatusCode::UNAUTHORIZED, "Bearer credential required"))?;
    if !scheme.eq_ignore_ascii_case("Bearer") || token.trim().is_empty() || token.contains(char::is_whitespace) {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "Bearer credential required"));
    }
    Ok(Zeroizing::new(token.to_owned()))
}

async fn fallback(State(state): State<AppState>, headers: HeaderMap, request: axum::extract::Request) -> Response {
    let path = request.uri().path();
    if path.ends_with("/.well-known/agent-card.json") && request.method() == axum::http::Method::GET {
        return agent_card(State(state)).await;
    }
    if request.method() != axum::http::Method::POST {
        return ApiError::new(StatusCode::NOT_FOUND, "resource not found").into_response();
    }
    let body = match axum::body::to_bytes(request.into_body(), 1_048_576).await {
        Ok(body) => body,
        Err(_) => return ApiError::new(StatusCode::BAD_REQUEST, "invalid request body").into_response(),
    };
    let value: Value = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return ApiError::new(StatusCode::BAD_REQUEST, "invalid A2A request").into_response(),
    };
    if value.get("jsonrpc").is_some() {
        return handle_json_rpc(State(state), headers, value).await;
    }
    let request: A2aRequest = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(_) => return ApiError::new(StatusCode::BAD_REQUEST, "invalid A2A request").into_response(),
    };
    match send_message(State(state), headers, Json(request)).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn handle_json_rpc(State(state): State<AppState>, headers: HeaderMap, value: Value) -> Response {
    let request: JsonRpcRequest = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(_) => return jsonrpc_error(Value::Null, -32600, "invalid JSON-RPC request", Value::Null),
    };
    if request.jsonrpc != "2.0" {
        return jsonrpc_error(request.id, -32600, "jsonrpc must be 2.0", Value::Null);
    }

    match request.method.as_str() {
        "SendMessage" => {
            let message: A2aRequest = match serde_json::from_value(request.params) {
                Ok(message) => message,
                Err(_) => return jsonrpc_error(request.id, -32602, "invalid SendMessage params", Value::Null),
            };
            match send_message(State(state), headers, Json(message)).await {
                Ok(response) => jsonrpc_wrap_response(request.id, response).await,
                Err(error) => jsonrpc_error(
                    request.id,
                    -32000,
                    error.message,
                    json!({"status": error.status.as_u16(), "reason": error.reason}),
                ),
            }
        },
        _ => jsonrpc_error(request.id, -32601, "method not found", Value::Null),
    }
}

async fn jsonrpc_wrap_response(id: Value, response: Response) -> Response {
    let status = response.status();
    let body = match axum::body::to_bytes(response.into_body(), 1_048_576).await {
        Ok(body) => body,
        Err(_) => return jsonrpc_error(id, -32603, "failed to read A2A response", Value::Null),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return jsonrpc_error(id, -32603, "A2A response was not valid JSON", Value::Null),
    };
    if !status.is_success() {
        return jsonrpc_error(
            id,
            -32000,
            "A2A request failed",
            json!({"status": status.as_u16(), "body": body}),
        );
    }
    json_response(
        StatusCode::OK,
        "application/json",
        json!({"jsonrpc": "2.0", "id": id, "result": body}),
    )
}

fn jsonrpc_error(id: Value, code: i64, message: &str, data: Value) -> Response {
    let mut error = json!({"code": code, "message": message});
    if !data.is_null() {
        error["data"] = data;
    }
    json_response(
        StatusCode::OK,
        "application/json",
        json!({"jsonrpc": "2.0", "id": id, "error": error}),
    )
}

fn json_response(status: StatusCode, content_type: &str, body: Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn managed_evidence_fixture() -> (ManagedMasEvidenceConfig, Value, Value) {
        // Reverse lexical UID order to catch accidental sorted-set A/B mapping.
        let config = ManagedMasEvidenceConfig {
            agents: [
                ExpectedMasAgent {
                    uid: "z_agent_a".to_owned(),
                    name: "agent-a",
                    audience: "target-a".to_owned(),
                },
                ExpectedMasAgent {
                    uid: "a_agent_b".to_owned(),
                    name: "agent-b",
                    audience: "target-b".to_owned(),
                },
            ],
            praxis_spiffe_id: "spiffe://example.org/praxis".to_owned(),
            require_post_expiry_tokens: false,
        };
        let initial = json!({"iss": "https://issuer.test", "sub": "original-acme", "iat": 800, "exp": 900});
        let mut responses = serde_json::Map::new();
        let mut dispatches = serde_json::Map::new();
        for (index, expected) in config.agents.iter().enumerate() {
            let evidence = json!({
                "agent": expected.name, "audience": expected.audience,
                "subject": "original-acme", "expires_at": 1100,
                "caller_spiffe_id": config.praxis_spiffe_id,
                "internal_headers_absent": true, "authorization_header_present": true,
                "task_state": "TASK_STATE_COMPLETED", "validated_at": 950,
                "delegated_token": {"claims": {
                    "iss": "https://issuer.test", "sub": "original-acme", "aud": [expected.audience],
                    "scope": "openid agent.invoke", "iat": 920, "exp": 1100,
                }},
            });
            let task_id = format!("task-{index}");
            responses.insert(
                task_id.clone(),
                json!({"agent_uid": expected.uid, "success": true, "content": evidence.to_string()}),
            );
            dispatches.insert(task_id, json!({"target_agent_uid": expected.uid, "success": true}));
        }
        let state =
            json!({"turn_observability": {"sub_agent_responses": responses, "delegation_dispatches": dispatches}});
        (config, initial, state)
    }

    fn change_agent_evidence(state: &mut Value, index: usize, change: impl FnOnce(&mut Value)) {
        let response = &mut state["turn_observability"]["sub_agent_responses"][format!("task-{index}")];
        let mut evidence: Value = serde_json::from_str(response["content"].as_str().unwrap()).unwrap();
        change(&mut evidence);
        response["content"] = json!(evidence.to_string());
    }

    #[test]
    fn managed_acceptance_checks_actual_agent_json_with_original_submission_claims() {
        let (mut config, initial, state) = managed_evidence_fixture();
        let uids = config.agents.iter().map(|agent| agent.uid.clone()).collect();
        verify_mas_agent_state(&state, &uids).unwrap();
        let verified = verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).unwrap();
        assert_eq!(verified.len(), 2);
        assert_eq!(verified[0]["agent_uid"], "z_agent_a");
        assert_eq!(verified[0]["agent"], "agent-a");
        config.require_post_expiry_tokens = true;
        verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).unwrap();
        // Validate at Agent verification time, not at a later result read.
        verify_managed_mas_agent_evidence(&state, &initial, &config, 1200).unwrap();
        let refreshed_reader_claims =
            json!({"iss":"https://issuer.test","sub":"refreshed-reader","iat":960,"exp":1300});
        assert!(verify_managed_mas_agent_evidence(&state, &refreshed_reader_claims, &config, 1000).is_err());
    }

    #[test]
    fn managed_acceptance_rejects_incorrect_target_claims_timestamps_and_completion() {
        let cases = [
            ("/agent", json!("agent-b")),
            ("/audience", json!("target-b")),
            ("/subject", json!("different-subject")),
            ("/caller_spiffe_id", json!("spiffe://example.org/other")),
            ("/delegated_token/claims/iss", json!("https://wrong-issuer.test")),
            ("/delegated_token/claims/sub", json!("different-subject")),
            ("/delegated_token/claims/aud", json!(["wrong-target"])),
            ("/delegated_token/claims/aud", json!(null)),
            ("/delegated_token/claims/scope", json!("agent.invoke.other")),
            ("/delegated_token/claims/scope", json!(null)),
            ("/delegated_token/claims/iat", json!(951)),
            ("/delegated_token/claims/iat", json!(null)),
            ("/delegated_token/claims/exp", json!(950)),
            ("/delegated_token/claims/exp", json!(null)),
            ("/expires_at", json!(1099)),
            ("/validated_at", json!(799)),
            ("/validated_at", json!(1001)),
            ("/validated_at", json!(null)),
            ("/task_state", json!("TASK_STATE_WORKING")),
            ("/task_state", json!(null)),
            ("/internal_headers_absent", json!(false)),
            ("/authorization_header_present", json!(false)),
        ];
        for (path, value) in cases {
            for index in 0..2 {
                let (config, initial, mut state) = managed_evidence_fixture();
                // Wrong Agent/outer audience values must differ for either target.
                let value = if matches!(path, "/agent" | "/audience") {
                    json!("wrong-target")
                } else {
                    value.clone()
                };
                change_agent_evidence(&mut state, index, |evidence| {
                    *evidence.pointer_mut(path).unwrap() = value
                });
                assert!(
                    verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).is_err(),
                    "accepted {path} for Agent {index}"
                );
            }
        }
    }

    #[test]
    fn managed_acceptance_rejects_missing_duplicate_malformed_and_unsuccessful_results() {
        for failure in [
            "missing",
            "duplicate",
            "malformed",
            "unsuccessful",
            "wrong-uid",
            "raw-token-only",
        ] {
            let (config, initial, mut state) = managed_evidence_fixture();
            let responses = state["turn_observability"]["sub_agent_responses"]
                .as_object_mut()
                .unwrap();
            match failure {
                "missing" => {
                    responses.remove("task-1");
                },
                "duplicate" => {
                    responses.insert("task-1".to_owned(), responses["task-0"].clone());
                },
                "malformed" => {
                    responses.get_mut("task-0").unwrap()["content"] = json!("Agent A succeeded.");
                },
                "unsuccessful" => {
                    responses.get_mut("task-0").unwrap()["success"] = json!(false);
                },
                "wrong-uid" => {
                    responses.get_mut("task-0").unwrap()["agent_uid"] = json!("other");
                },
                "raw-token-only" => change_agent_evidence(&mut state, 0, |evidence| {
                    evidence["delegated_token"] = json!({"raw":"must-not-be-used"})
                }),
                _ => unreachable!(),
            }
            assert!(
                verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).is_err(),
                "accepted {failure}"
            );
        }
        let (config, _, mut state) = managed_evidence_fixture();
        state["turn_observability"]["sub_agent_responses"]["task-0"]["success"] = json!(false);
        let uids = config.agents.iter().map(|agent| agent.uid.clone()).collect();
        assert!(
            verify_mas_agent_state(&state, &uids).is_err(),
            "baseline MAS success=false must still fail acceptance"
        );
    }

    #[test]
    fn post_expiry_acceptance_requires_both_target_tokens_issued_after_original_expiry() {
        for index in 0..2 {
            for issued_at in [890, 900] {
                let (mut config, initial, mut state) = managed_evidence_fixture();
                change_agent_evidence(&mut state, index, |evidence| {
                    evidence["delegated_token"]["claims"]["iat"] = json!(issued_at)
                });
                verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).unwrap();
                config.require_post_expiry_tokens = true;
                assert!(verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).is_err());
            }
        }
        assert!(!parse_optional_bool("flag", None).unwrap());
        assert!(!parse_optional_bool("flag", Some("false")).unwrap());
        assert!(parse_optional_bool("flag", Some("true")).unwrap());
        assert!(parse_optional_bool("flag", Some("yes")).is_err());
    }

    #[test]
    fn managed_evidence_contains_only_selected_claims_and_never_raw_credentials() {
        use base64::Engine as _;
        let claims = json!({"iss":"issuer","sub":"subject","aud":"target","scope":"agent.invoke","iat":1,"exp":2,
            "email":"private@example.org","raw":"secret","arbitrary":"private"});
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        let selected = selected_token_claims(&format!("header.{encoded}.signature-secret"));
        assert_eq!(selected.as_object().unwrap().len(), 6);
        assert_eq!(selected["sub"], "subject");
        assert!(!selected.to_string().contains("private"));
        assert!(!selected.to_string().contains("secret"));
        let (config, initial, mut state) = managed_evidence_fixture();
        change_agent_evidence(&mut state, 0, |evidence| {
            evidence["delegated_token"]["raw"] = json!("secret");
            evidence["delegated_token"]["claims"]["email"] = json!("private@example.org");
        });
        let verified = verify_managed_mas_agent_evidence(&state, &initial, &config, 1000).unwrap();
        assert!(!json!(verified).to_string().contains("secret"));
        assert!(!json!(verified).to_string().contains("private"));
    }

    #[tokio::test]
    async fn agent_outputs_and_traces_redact_managed_evidence_and_preserve_compatibility_capture() {
        use base64::Engine as _;

        const CHILD_MODE: &str = "PRAXIS_TEST_AGENT_EVIDENCE_MODE";
        const TEST: &str = "tests::agent_outputs_and_traces_redact_managed_evidence_and_preserve_compatibility_capture";
        let Ok(mode) = env::var(CHILD_MODE) else {
            // Each child changes only its own environment, including the legacy
            // raw-capture flag. Filter exactly this test and set the marker to
            // avoid recursion and concurrent process-global env mutation.
            for mode in ["true", "false"] {
                let output = std::process::Command::new(env::current_exe().unwrap())
                    .args(["--exact", TEST, "--nocapture"])
                    .env(CHILD_MODE, mode)
                    .env("E2E_CAPTURE_TOKENS", "true")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "Agent evidence child failed: {} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let stdout = String::from_utf8(output.stdout).unwrap();
                let traces: Vec<Value> = stdout
                    .lines()
                    .filter_map(|line| line.split_once("POC_TRACE="))
                    .map(|(_, encoded)| serde_json::from_str(encoded).unwrap())
                    .collect();
                assert_eq!(traces.len(), 1);
                assert_eq!(traces[0]["event"], "delegated_request_accepted");
                let token = &traces[0]["data"]["delegated_token"];
                if mode == "true" {
                    assert_eq!(token.as_object().unwrap().len(), 1);
                    assert_eq!(token["claims"].as_object().unwrap().len(), 6);
                    assert!(!stdout.contains("private@example.org"));
                    assert!(!stdout.contains("private-extra"));
                    assert!(!stdout.contains("signature-secret"));
                } else {
                    assert_eq!(token["claims"]["email"], "private@example.org");
                    assert_eq!(token["claims"]["arbitrary"], "private-extra");
                    assert!(token["raw"].as_str().unwrap().ends_with(".signature-secret"));
                }
            }
            return;
        };

        let delegation_enabled = parse_optional_bool("MAS_DELEGATION_ENABLED", Some(&mode)).unwrap();
        let claims = json!({
            "iss":"https://issuer.test", "sub":"acme", "aud":"agent-a", "scope":"agent.invoke",
            "iat":1, "exp":4102444800_u64, "email":"private@example.org", "arbitrary":"private-extra", "raw":"private-extra"
        });
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        let token = format!("header.{encoded}.signature-secret");
        let config = AgentConfig {
            name: "agent-a".to_owned(),
            audience: "agent-a".to_owned(),
            issuer: "https://issuer.test".to_owned(),
            required_scope: "agent.invoke".to_owned(),
            workload_jwt_svid_audience: "agent-a".to_owned(),
            expected_caller_spiffe_id: "spiffe://example.org/praxis".to_owned(),
            delegation_enabled,
            verifier: JwtVerifier {
                client: Client::new(),
                issuer: "https://issuer.test".to_owned(),
                audience: "agent-a".to_owned(),
                jwks_url: "https://issuer.invalid/jwks".to_owned(),
            },
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        // Exercise the actual post-auth production response/trace path with
        // synthetic verified credentials. JWT/SVID verification is not under
        // test here, and no identity-provider calls are needed.
        let response = authenticated_agent_step(
            &config,
            headers,
            A2aRequest {
                message: A2aMessage {
                    message_id: Some("fixture-message".to_owned()),
                    parts: vec![A2aPart {
                        text: Some("Execute".to_owned()),
                    }],
                },
            },
            (
                config.expected_caller_spiffe_id.clone(),
                serde_json::from_value(claims.clone()).unwrap(),
                Zeroizing::new(token.clone()),
            ),
        )
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1_048_576).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let evidence: Value = serde_json::from_str(
            body.pointer("/task/artifacts/0/parts/0/text")
                .unwrap()
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(evidence["task_state"], body["task"]["status"]["state"]);
        assert!(evidence["validated_at"].as_u64().unwrap() > 0);
        if delegation_enabled {
            assert_eq!(evidence["delegated_token"], json!({"claims":selected_claims(&claims)}));
            assert!(!evidence.to_string().contains("private"));
            assert!(!evidence.to_string().contains("signature-secret"));
        } else {
            assert_eq!(evidence["delegated_token"], json!({"claims":claims,"raw":token}));
        }
    }

    #[test]
    fn managed_acceptance_requires_confirmed_cleanup_and_original_run_identity() {
        assert!(
            !managed_run_completed(&json!({"phase":"TERMINAL","outcome":"COMPLETED","cleanup_pending":true})).unwrap()
        );
        assert!(
            managed_run_completed(&json!({"phase":"REVOKED","outcome":"COMPLETED","cleanup_pending":false})).unwrap()
        );
        assert!(managed_run_completed(&json!({"phase":"REVOKED","outcome":"FAILED","cleanup_pending":false})).is_err());
        assert!(
            managed_run_completed(&json!({"phase":"REVOKED","outcome":"COMPLETED","cleanup_pending":true})).is_err()
        );
        assert!(managed_run_id(&json!({"execution_id":"../../other-run"})).is_err());
        assert!(managed_run_id(&json!({"execution_id":"f47ac10b58cc4372a5670e02b2c3d479"})).is_ok());
    }

    #[test]
    fn mas_agent_response_check_rejects_failed_dispatches() {
        let failed_state = json!({
            "turn_observability": {
                "sub_agent_responses": {
                    "agent_a": {
                        "status": "failed",
                        "error": "Failed to delegate task due to HTTP 401 Unauthorized error."
                    }
                }
            }
        });
        assert!(mas_state_contains_agent_failure(&failed_state));

        let successful_state = json!({
            "turn_observability": {
                "sub_agent_responses": {
                    "agent_a": {"status": "completed", "response": "Agent A completed the step."},
                    "agent_b": {"status": "completed", "response": "Agent B completed the step."}
                }
            }
        });
        assert!(!mas_state_contains_agent_failure(&successful_state));
    }

    #[test]
    fn mas_agent_acceptance_requires_the_expected_successful_agent_results_and_dispatches() {
        let successful_state = json!({
            "turn_observability": {
                "delegation_dispatches": {
                    "task-a": {"target_agent_uid": "agent_a", "success": true},
                    "task-b": {"target_agent_uid": "agent_b", "success": true}
                },
                "sub_agent_responses": {
                    "task-a": {"agent_uid": "agent_a", "success": true, "content": "Agent A completed."},
                    "task-b": {"agent_uid": "agent_b", "success": true, "content": "Agent B completed."}
                }
            }
        });
        let repeated_agent_state = json!({
            "turn_observability": {
                "delegation_dispatches": {
                    "task-a": {"target_agent_uid": "agent_a", "success": true}
                },
                "sub_agent_responses": {
                    "task-a": {"agent_uid": "agent_a", "success": true, "content": "First response."},
                    "task-b": {"agent_uid": "agent_a", "success": true, "content": "Second response."}
                }
            }
        });
        let unexpected_agent_state = json!({
            "turn_observability": {
                "delegation_dispatches": {
                    "task-a": {"target_agent_uid": "agent_a", "success": true},
                    "task-c": {"target_agent_uid": "agent_c", "success": true}
                },
                "sub_agent_responses": {
                    "task-a": {"agent_uid": "agent_a", "success": true, "content": "Agent A completed."},
                    "task-c": {"agent_uid": "agent_c", "success": true, "content": "Unexpected Agent completed."}
                }
            }
        });
        let expected_agent_uids = BTreeSet::from(["agent_a".to_owned(), "agent_b".to_owned()]);

        let successful_agents = mas_state_successful_agent_uids(&successful_state);
        let successful_dispatches = mas_state_successful_dispatch_uids(&successful_state);
        assert!(successful_agents.len() >= 2);
        assert!(successful_agents.is_subset(&successful_dispatches));
        assert!(mas_state_has_expected_agent_results(
            &successful_state,
            &expected_agent_uids
        ));

        let repeated_agent_uids = mas_state_successful_agent_uids(&repeated_agent_state);
        assert!(repeated_agent_uids.len() < 2);
        assert!(!mas_state_has_expected_agent_results(
            &repeated_agent_state,
            &expected_agent_uids
        ));
        assert!(!mas_state_has_expected_agent_results(
            &unexpected_agent_state,
            &expected_agent_uids
        ));
    }

    #[test]
    fn bearer_parser_extracts_only_one_well_formed_credential() {
        let mut headers = HeaderMap::new();
        assert!(bearer_token(&headers).is_err());
        for value in ["jwt-svid", "Basic jwt-svid", "Bearer", "Bearer ", "Bearer two tokens"] {
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
            assert!(bearer_token(&headers).is_err());
        }
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer jwt-svid"));
        assert_eq!(bearer_token(&headers).unwrap().as_str(), "jwt-svid");
        headers.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer other"));
        assert!(bearer_token(&headers).is_err());
    }

    /// The HTTP binding requires the `google.rpc.Status` envelope, carrying a
    /// `google.rpc.ErrorInfo` detail that names the A2A error type.
    #[test]
    fn error_body_matches_the_a2a_http_binding() {
        let body = a2a_error_body(
            StatusCode::NOT_FOUND,
            "The specified task ID does not exist or is not accessible",
            "TASK_NOT_FOUND",
        );
        assert_eq!(body["error"]["code"], 404);
        assert_eq!(body["error"]["status"], "NOT_FOUND");
        let detail = &body["error"]["details"][0];
        assert_eq!(detail["@type"], "type.googleapis.com/google.rpc.ErrorInfo");
        assert_eq!(detail["reason"], "TASK_NOT_FOUND");
        assert_eq!(detail["domain"], "a2a-protocol.org");
    }

    /// An unsupported `A2A-Version` maps to 400 with `VERSION_NOT_SUPPORTED`.
    #[test]
    fn unsupported_version_reports_the_named_a2a_error() {
        let error = ApiError::with_reason(
            StatusCode::BAD_REQUEST,
            "unsupported A2A version",
            "VERSION_NOT_SUPPORTED",
        );
        let body = a2a_error_body(error.status, error.message, error.reason);
        assert_eq!(body["error"]["code"], 400);
        assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
        assert_eq!(body["error"]["details"][0]["reason"], "VERSION_NOT_SUPPORTED");
    }

    /// Statuses without a specific A2A error type still name a gRPC status.
    #[test]
    fn status_names_follow_the_grpc_mapping() {
        assert_eq!(grpc_status_name(StatusCode::UNAUTHORIZED), "UNAUTHENTICATED");
        assert_eq!(grpc_status_name(StatusCode::FORBIDDEN), "PERMISSION_DENIED");
        assert_eq!(grpc_status_name(StatusCode::SERVICE_UNAVAILABLE), "UNAVAILABLE");
        assert_eq!(
            ApiError::new(StatusCode::FORBIDDEN, "denied").reason,
            "PERMISSION_DENIED"
        );
    }
}
