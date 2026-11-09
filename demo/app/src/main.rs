use std::{collections::HashMap, env, net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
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
use tokio::{sync::RwLock, time::sleep};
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
const ORCHESTRATOR_JWT_SVID_AUDIENCE: &str = "workflow-orchestrator";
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
/// Off by default. The PoC enables it only for live acceptance runs, whose
/// evidence directory is git-ignored and whose tokens expire in minutes.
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

/// Describe one token for the trace: always its claims, optionally its value.
///
/// The `jti` claim inside `claims` correlates the same token across hops
/// without disclosing it, so a redacted trace is still auditable.
fn token_record(token: &str) -> Value {
    let mut record = json!({ "claims": decode_claims(token) });
    if capture_tokens() {
        record["raw"] = json!(token);
    }
    record
}

#[derive(Clone)]
struct AppState {
    role: Role,
    tasks: Arc<RwLock<HashMap<String, TaskRecord>>>,
    client: Client,
}

#[derive(Clone)]
enum Role {
    Orchestrator(Arc<OrchestratorConfig>),
    Agent(Arc<AgentConfig>),
}

struct OrchestratorConfig {
    subject_verifier: JwtVerifier,
    praxis_base_url: String,
    target_a_base_url: String,
    target_b_base_url: String,
    target_a_audience: String,
    target_b_audience: String,
    configured_workflow_id: Option<String>,
    wait_after_target_a: bool,
    praxis_jwt_svid_audience: String,
}

struct AgentConfig {
    name: String,
    audience: String,
    issuer: String,
    required_scope: String,
    workload_jwt_svid_audience: String,
    expected_caller_spiffe_id: String,
    verifier: JwtVerifier,
}

#[derive(Clone, Copy)]
struct WorkflowInput<'a> {
    workflow_id: &'a str,
    root_subject: &'a str,
    caller_spiffe_id: &'a str,
    subject_exp: u64,
    request_text: &'a str,
}

#[derive(Clone, Copy)]
struct WorkflowContext<'a> {
    input: WorkflowInput<'a>,
    session_id: &'a str,
}

struct JwtVerifier {
    client: Client,
    issuer: String,
    audience: String,
    jwks_url: String,
}

#[derive(Clone)]
struct TaskRecord {
    caller_spiffe_id: String,
    task: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct A2aRequest {
    message: A2aMessage,
    #[serde(default)]
    configuration: Option<A2aConfiguration>,
}

#[derive(Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    id: Value,
    method: String,
    params: Value,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct A2aConfiguration {
    #[serde(default)]
    return_immediately: bool,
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
struct InitiateResponse {
    delegation_session_id: String,
}

#[derive(Deserialize)]
struct AgentEvidence {
    audience: String,
    expires_at: u64,
    subject: String,
    internal_headers_absent: bool,
    /// Token the agent actually received, as claims and optionally raw.
    #[serde(default)]
    delegated_token: Value,
}

#[derive(Deserialize)]
struct AgentCard {
    #[serde(rename = "supportedInterfaces")]
    supported_interfaces: Vec<AgentInterface>,
}

#[derive(Deserialize)]
struct AgentInterface {
    url: String,
    #[serde(rename = "protocolBinding")]
    protocol_binding: String,
    #[serde(rename = "protocolVersion")]
    protocol_version: String,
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
    fn from_env(prefix: &str, client: Client) -> Result<Self, String> {
        let issuer = required_env(&format!("{prefix}_ISSUER"))?;
        let audience = required_env(&format!("{prefix}_AUDIENCE"))?;
        let jwks_url = required_env(&format!("{prefix}_JWKS_URL"))?;
        if !issuer.starts_with("https://") || !jwks_url.starts_with("https://") {
            return Err(format!("{prefix} issuer and JWKS URL must use HTTPS"));
        }
        Ok(Self {
            client,
            issuer,
            audience,
            jwks_url,
        })
    }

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
    if role_name == "acme-agent" {
        return run_acme_agent().await;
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
        "orchestrator" => Role::Orchestrator(Arc::new(orchestrator_config(client.clone())?)),
        "agent-a" | "agent-b" => Role::Agent(Arc::new(agent_config(&role_name, client.clone())?)),
        _ => {
            return Err(
                "APP_ROLE must be orchestrator, agent-a, agent-b, workload-check, acme-agent, mas-acme-agent, or mas-spiffe-proxy"
                    .to_owned(),
            );
        },
    };
    let app_state = AppState {
        role,
        tasks: Arc::new(RwLock::new(HashMap::new())),
        client,
    };
    let app = Router::new()
        .route("/healthz", get(health))
        .route("/.well-known/agent-card.json", get(agent_card))
        .route("/tasks/{task_id}", get(get_task))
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

async fn run_acme_agent() -> Result<(), String> {
    let issuer = required_https_url("SUBJECT_OAUTH_ISSUER")?;
    let client_id = required_env("E2E_SUBJECT_CLIENT_ID")?;
    let username = required_env("E2E_SUBJECT_USERNAME")?;
    let password = Zeroizing::new(required_env("E2E_SUBJECT_PASSWORD")?);
    let orchestrator_url = required_https_url("ORCHESTRATOR_PUBLIC_URL")?;
    let token_endpoint = format!("{issuer}/protocol/openid-connect/token");
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "unable to create HTTPS client".to_owned())?;
    let workload_api = WorkloadApiClient::connect_env()
        .await
        .map_err(|_| "SPIFFE Workload API connection failed".to_owned())?;
    let subject_verifier = JwtVerifier::from_env("SUBJECT_OAUTH", client.clone())?;
    let subject_response = client
        .post(token_endpoint)
        .form(&[
            ("grant_type", "password"),
            ("client_id", client_id.as_str()),
            ("username", username.as_str()),
            ("password", password.as_str()),
            ("scope", "openid"),
        ])
        .send()
        .await
        .map_err(|_| "Token_A request to RHBK failed".to_owned())?
        .error_for_status()
        .map_err(|_| "RHBK rejected the test subject-token request".to_owned())?;
    let mut subject_body = Zeroizing::new(
        subject_response
            .text()
            .await
            .map_err(|_| "RHBK subject-token response was unreadable".to_owned())?,
    );
    let mut subject_json: Value = serde_json::from_str(subject_body.as_str())
        .map_err(|_| "RHBK subject-token response was malformed".to_owned())?;
    let subject_access_token = Zeroizing::new(
        subject_json
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| "RHBK response did not contain Token_A".to_owned())?
            .to_owned(),
    );
    for field in ["access_token", "refresh_token", "id_token"] {
        subject_json[field] = Value::Null;
    }
    drop(subject_json);
    subject_body.zeroize();
    let root_claims = subject_verifier
        .verify(subject_access_token.as_str())
        .await
        .map_err(|_| "RHBK issued an invalid Token_A for the test requester".to_owned())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "system clock is before the Unix epoch".to_owned())?
        .as_secs();
    let token_lifetime_seconds = root_claims.exp.saturating_sub(now);
    if token_lifetime_seconds < 60 {
        return Err("RHBK Token_A expires too soon to run the PoC".to_owned());
    }
    let caller_svid = fetch_workload_token(ORCHESTRATOR_JWT_SVID_AUDIENCE)
        .await
        .map_err(|_| "caller JWT-SVID fetch failed".to_owned())?;
    let caller_identity = workload_api
        .validate_jwt_token(ORCHESTRATOR_JWT_SVID_AUDIENCE, caller_svid.as_str())
        .await
        .map_err(|_| "caller JWT-SVID validation failed".to_owned())?;
    let caller_spiffe_id = caller_identity.spiffe_id().to_string();
    println!("ACME_AGENT_STARTED spiffe_id={caller_spiffe_id}");
    println!("E2E_TOKEN_A_LIFETIME_SECONDS={token_lifetime_seconds}");
    let root_token_record = token_record(subject_access_token.as_str());
    let caller_svid_record = token_record(caller_svid.as_str());
    trace(
        "acme-agent",
        "caller_credentials_obtained",
        json!({
            "caller_spiffe_id": caller_spiffe_id,
            "token_a_lifetime_seconds": token_lifetime_seconds,
            "token_a_issuer": issuer,
            "token_a": root_token_record,
            "jwt_svid_audience": ORCHESTRATOR_JWT_SVID_AUDIENCE,
            "jwt_svid": caller_svid_record,
        }),
    );

    let request = json!({
        "message": {
            "messageId": Uuid::new_v4().to_string(),
            "parts": [{"text": "Run the workflow delegation PoC across Agent A and Agent B."}]
        },
        "configuration": {"returnImmediately": true}
    });
    let response = client
        .post(format!("{orchestrator_url}/message:send"))
        .bearer_auth(caller_svid.as_str())
        .header(SUBJECT_TOKEN_HEADER, subject_access_token.as_str())
        .header("A2A-Version", A2A_VERSION)
        .header(header::CONTENT_TYPE, A2A_CONTENT_TYPE)
        .header(header::ACCEPT, A2A_CONTENT_TYPE)
        .json(&request)
        .send()
        .await
        .map_err(|_| "A2A request to the Orchestrator failed".to_owned())?
        .error_for_status()
        .map_err(|_| "Orchestrator rejected the acme-agent request".to_owned())?;
    drop(subject_access_token);
    let initial: Value = response
        .json()
        .await
        .map_err(|_| "Orchestrator A2A response was malformed".to_owned())?;
    let task_id = initial
        .pointer("/task/id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Orchestrator response did not contain an A2A task ID".to_owned())?;
    println!("E2E_A2A_TASK_ACCEPTED task_id={task_id}");

    let task_url = format!("{orchestrator_url}/tasks/{task_id}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1500);
    let mut next_progress = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("workflow did not complete before the caller deadline".to_owned());
        }
        sleep(Duration::from_secs(5)).await;
        let caller_svid = fetch_workload_token(ORCHESTRATOR_JWT_SVID_AUDIENCE)
            .await
            .map_err(|_| "fresh caller JWT-SVID fetch failed during task polling".to_owned())?;
        let validated_caller = workload_api
            .validate_jwt_token(ORCHESTRATOR_JWT_SVID_AUDIENCE, caller_svid.as_str())
            .await
            .map_err(|_| "fresh caller JWT-SVID validation failed during task polling".to_owned())?;
        if validated_caller.spiffe_id().to_string() != caller_spiffe_id {
            return Err("caller SPIFFE ID changed during the workflow".to_owned());
        }
        let task: Value = client
            .get(&task_url)
            .bearer_auth(caller_svid.as_str())
            .header("A2A-Version", A2A_VERSION)
            .header(header::ACCEPT, A2A_CONTENT_TYPE)
            .send()
            .await
            .map_err(|_| "A2A task polling request failed".to_owned())?
            .error_for_status()
            .map_err(|_| "Orchestrator rejected A2A task polling".to_owned())?
            .json()
            .await
            .map_err(|_| "Orchestrator A2A task response was malformed".to_owned())?;
        match task.pointer("/status/state").and_then(Value::as_str) {
            Some("TASK_STATE_WORKING") => {
                if tokio::time::Instant::now() >= next_progress {
                    println!("E2E_A2A_TASK_STATE=TASK_STATE_WORKING");
                    next_progress = tokio::time::Instant::now() + Duration::from_secs(30);
                }
                continue;
            },
            Some("TASK_STATE_COMPLETED") => {
                let summary_text = task
                    .pointer("/artifacts/0/parts/0/text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "completed A2A task did not contain workflow results".to_owned())?;
                let summary: Value =
                    serde_json::from_str(summary_text).map_err(|_| "workflow result was malformed".to_owned())?;
                if !summary_matches_acceptance(&summary) {
                    return Err("workflow result did not satisfy acceptance checks".to_owned());
                }
                if summary["caller_spiffe_id"] != caller_spiffe_id {
                    return Err("workflow result caller SPIFFE ID did not match".to_owned());
                }
                println!("ACME_AGENT_RESULT={summary}");
                let trace_document = json!({
                    "captured_at": std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |since| since.as_secs()),
                    "tokens_captured": capture_tokens(),
                    "caller": {
                        "spiffe_id": caller_spiffe_id,
                        "token_a": root_token_record,
                        "initial_jwt_svid": caller_svid_record,
                        "polling_jwt_svid": token_record(caller_svid.as_str()),
                    },
                    "orchestrator_summary": summary,
                });
                println!("ACME_AGENT_TRACE={trace_document}");
                return Ok(());
            },
            Some("TASK_STATE_FAILED") => {
                return Err("Orchestrator reported a failed workflow task".to_owned());
            },
            _ => return Err("Orchestrator returned an unknown A2A task state".to_owned()),
        }
    }
}

async fn run_mas_acme_agent() -> Result<(), String> {
    let issuer = required_https_url("MAS_SSO_ISSUER")?.trim_end_matches('/').to_owned();
    let assertion_audience = required_https_url("MAS_CLIENT_ASSERTION_AUDIENCE")?;
    let expected_spiffe_id = required_env("MAS_EXPECTED_SPIFFE_ID")?;
    let mas_url = required_https_url("MAS_PUBLIC_URL")?.trim_end_matches('/').to_owned();
    let configured_blueprint_id = env::var("MAS_BLUEPRINT_ID").unwrap_or_default();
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

    let owns_blueprint = configured_blueprint_id.is_empty();
    let blueprint_id = if owns_blueprint {
        let id = create_mas_acceptance_blueprint(
            &client,
            &workload_api,
            &mas_url,
            &issuer,
            &assertion_audience,
            &expected_spiffe_id,
            &mut access_token,
            &mut token_expires_at,
        )
        .await?;
        println!("ACME_MAS_BLUEPRINT_CREATED blueprint_id={id}");
        id
    } else {
        configured_blueprint_id
    };

    println!("ACME_MAS_SUBMISSION_STARTED spiffe_id={expected_spiffe_id}");
    let session_result = run_mas_acceptance_session(
        &client,
        &workload_api,
        &mas_url,
        &issuer,
        &assertion_audience,
        &expected_spiffe_id,
        &blueprint_id,
        workflow_timeout_seconds,
        &mut access_token,
        &mut token_expires_at,
    )
    .await;

    let blueprint_cleanup_result = if owns_blueprint {
        remove_mas_acceptance_blueprint(
            &client,
            &workload_api,
            &mas_url,
            &issuer,
            &assertion_audience,
            &expected_spiffe_id,
            &blueprint_id,
            &mut access_token,
            &mut token_expires_at,
        )
        .await
    } else {
        Ok(())
    };
    let (session_id, workflow_id, state) = match session_result {
        Ok(result) => result,
        Err(session_error) => {
            if let Err(cleanup_error) = blueprint_cleanup_result {
                eprintln!("ACME_MAS_BLUEPRINT_CLEANUP_FAILED error={cleanup_error}");
            }
            return Err(session_error);
        },
    };
    blueprint_cleanup_result?;
    println!("ACME_MAS_WORKFLOW_COMPLETED workflow_id={workflow_id}");
    trace(
        "acme-agent",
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

async fn create_mas_acceptance_blueprint(
    client: &Client,
    workload_api: &WorkloadApiClient,
    mas_url: &str,
    issuer: &str,
    assertion_audience: &str,
    expected_spiffe_id: &str,
    access_token: &mut Zeroizing<String>,
    token_expires_at: &mut tokio::time::Instant,
) -> Result<String, String> {
    refresh_mas_workload_token_if_needed(
        client,
        workload_api,
        issuer,
        assertion_audience,
        expected_spiffe_id,
        access_token,
        token_expires_at,
    )
    .await?;
    let blueprint = json!({
        "name": "Praxis ACME autonomous acceptance",
        "description": "Bounded MAS workflow using built-in question and final-answer nodes.",
        "nodes": [
            {
                "rid": "acme_question",
                "name": "ACME question",
                "type": "user_question_node",
                "config": {"type": "user_question_node"}
            },
            {
                "rid": "acme_final_answer",
                "name": "ACME final answer",
                "type": "final_answer_node",
                "config": {"type": "final_answer_node"}
            }
        ],
        "plan": [
            {"uid": "acme_question_step", "node": "acme_question"},
            {
                "uid": "acme_final_answer_step",
                "after": "acme_question_step",
                "node": "acme_final_answer"
            }
        ]
    });
    let blueprint_raw =
        serde_json::to_string(&blueprint).map_err(|_| "MAS blueprint serialization failed".to_owned())?;
    let response = client
        .post(format!("{mas_url}/api/blueprints/blueprint.save"))
        .bearer_auth(access_token.as_str())
        .json(&json!({"blueprintRaw": blueprint_raw}))
        .send()
        .await
        .map_err(|_| "MAS blueprint creation request failed".to_owned())?;
    if response.status() != StatusCode::CREATED {
        return Err(format!("MAS blueprint creation returned HTTP {}", response.status()));
    }
    let saved: Value = response
        .json()
        .await
        .map_err(|_| "MAS blueprint creation response was malformed".to_owned())?;
    saved
        .get("blueprint_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "MAS blueprint creation response did not contain an ID".to_owned())
}

async fn run_mas_acceptance_session(
    client: &Client,
    workload_api: &WorkloadApiClient,
    mas_url: &str,
    issuer: &str,
    assertion_audience: &str,
    expected_spiffe_id: &str,
    blueprint_id: &str,
    workflow_timeout_seconds: u64,
    access_token: &mut Zeroizing<String>,
    token_expires_at: &mut tokio::time::Instant,
) -> Result<(String, String, Value), String> {
    refresh_mas_workload_token_if_needed(
        client,
        workload_api,
        issuer,
        assertion_audience,
        expected_spiffe_id,
        access_token,
        token_expires_at,
    )
    .await?;
    let create_response = client
        .post(format!("{mas_url}/api/sessions/user.session.create"))
        .bearer_auth(access_token.as_str())
        .json(&json!({"blueprintId": blueprint_id, "metadata": {}}))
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
        refresh_mas_workload_token_if_needed(
            client,
            workload_api,
            issuer,
            assertion_audience,
            expected_spiffe_id,
            access_token,
            token_expires_at,
        )
        .await?;
        let submit_response = client
            .post(format!("{mas_url}/api/sessions/user.session.submit"))
            .bearer_auth(access_token.as_str())
            .json(&json!({
                "sessionId": session_id,
                "inputs": {"question": "Run the ACME autonomous acceptance workflow."},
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

        let deadline = tokio::time::Instant::now() + Duration::from_secs(workflow_timeout_seconds);
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err("MAS workflow did not complete before the ACME test deadline".to_owned());
            }
            sleep(Duration::from_secs(2)).await;
            refresh_mas_workload_token_if_needed(
                client,
                workload_api,
                issuer,
                assertion_audience,
                expected_spiffe_id,
                access_token,
                token_expires_at,
            )
            .await?;
            let status_response = client
                .get(format!("{mas_url}/api/sessions/session.status.get"))
                .query(&[("sessionId", session_id.as_str())])
                .bearer_auth(access_token.as_str())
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

        refresh_mas_workload_token_if_needed(
            client,
            workload_api,
            issuer,
            assertion_audience,
            expected_spiffe_id,
            access_token,
            token_expires_at,
        )
        .await?;
        let state_response = client
            .get(format!("{mas_url}/api/sessions/session.state.get"))
            .query(&[("sessionId", session_id.as_str())])
            .bearer_auth(access_token.as_str())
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
        Ok((workflow_id.to_owned(), state))
    }
    .await;

    let cleanup_result = cleanup_mas_session(
        client,
        workload_api,
        mas_url,
        issuer,
        assertion_audience,
        expected_spiffe_id,
        &session_id,
        access_token,
        token_expires_at,
    )
    .await;
    let (workflow_id, state) = match execution_result {
        Ok(result) => result,
        Err(execution_error) => {
            if let Err(cleanup_error) = cleanup_result {
                eprintln!("ACME_MAS_SESSION_CLEANUP_FAILED error={cleanup_error}");
            }
            return Err(execution_error);
        },
    };
    cleanup_result?;
    Ok((session_id, workflow_id, state))
}

async fn cleanup_mas_session(
    client: &Client,
    workload_api: &WorkloadApiClient,
    mas_url: &str,
    issuer: &str,
    assertion_audience: &str,
    expected_spiffe_id: &str,
    session_id: &str,
    access_token: &mut Zeroizing<String>,
    token_expires_at: &mut tokio::time::Instant,
) -> Result<(), String> {
    refresh_mas_workload_token_if_needed(
        client,
        workload_api,
        issuer,
        assertion_audience,
        expected_spiffe_id,
        access_token,
        token_expires_at,
    )
    .await?;
    let response = client
        .delete(format!("{mas_url}/api/sessions/session.delete"))
        .query(&[("sessionId", session_id)])
        .bearer_auth(access_token.as_str())
        .send()
        .await
        .map_err(|_| "MAS session cleanup request failed".to_owned())?;
    if !response.status().is_success() {
        return Err(format!("MAS session cleanup returned HTTP {}", response.status()));
    }
    Ok(())
}

async fn remove_mas_acceptance_blueprint(
    client: &Client,
    workload_api: &WorkloadApiClient,
    mas_url: &str,
    issuer: &str,
    assertion_audience: &str,
    expected_spiffe_id: &str,
    blueprint_id: &str,
    access_token: &mut Zeroizing<String>,
    token_expires_at: &mut tokio::time::Instant,
) -> Result<(), String> {
    refresh_mas_workload_token_if_needed(
        client,
        workload_api,
        issuer,
        assertion_audience,
        expected_spiffe_id,
        access_token,
        token_expires_at,
    )
    .await?;
    let response = client
        .delete(format!("{mas_url}/api/blueprints/remove.blueprint"))
        .query(&[("blueprintId", blueprint_id)])
        .bearer_auth(access_token.as_str())
        .send()
        .await
        .map_err(|_| "MAS blueprint cleanup request failed".to_owned())?;
    if !response.status().is_success() {
        return Err(format!("MAS blueprint cleanup returned HTTP {}", response.status()));
    }
    Ok(())
}

async fn refresh_mas_workload_token_if_needed(
    client: &Client,
    workload_api: &WorkloadApiClient,
    issuer: &str,
    assertion_audience: &str,
    expected_spiffe_id: &str,
    access_token: &mut Zeroizing<String>,
    token_expires_at: &mut tokio::time::Instant,
) -> Result<(), String> {
    if tokio::time::Instant::now() + Duration::from_secs(15) < *token_expires_at {
        return Ok(());
    }
    let (renewed_token, lifetime_seconds) =
        obtain_mas_workload_token(client, workload_api, issuer, assertion_audience, expected_spiffe_id).await?;
    *access_token = renewed_token;
    *token_expires_at = tokio::time::Instant::now() + Duration::from_secs(lifetime_seconds);
    Ok(())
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

fn summary_matches_acceptance(summary: &Value) -> bool {
    summary["agent_a"]["audience"] == "agent-a"
        && summary["agent_b"]["audience"] == "agent-b"
        && summary["agent_a"]["root_subject_unchanged"].as_bool() == Some(true)
        && summary["agent_b"]["root_subject_unchanged"].as_bool() == Some(true)
        && summary["agent_a"]["internal_headers_absent"].as_bool() == Some(true)
        && summary["agent_b"]["internal_headers_absent"].as_bool() == Some(true)
        && summary["revocation_denied_future_acquire"].as_bool() == Some(true)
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

fn orchestrator_config(client: Client) -> Result<OrchestratorConfig, String> {
    let workflow_id = env::var("POC_WORKFLOW_ID").ok().filter(|value| !value.is_empty());
    Ok(OrchestratorConfig {
        subject_verifier: JwtVerifier::from_env("SUBJECT_OAUTH", client)?,
        praxis_base_url: required_https_url("PRAXIS_BASE_URL")?,
        target_a_base_url: required_https_url("AGENT_A_PRAXIS_URL")?,
        target_b_base_url: required_https_url("AGENT_B_PRAXIS_URL")?,
        target_a_audience: required_env("AGENT_A_OAUTH_AUDIENCE")?,
        target_b_audience: required_env("AGENT_B_OAUTH_AUDIENCE")?,
        configured_workflow_id: workflow_id,
        wait_after_target_a: env::var("WAIT_FOR_SUBJECT_EXPIRY")
            .map(|value| value == "true")
            .unwrap_or(true),
        praxis_jwt_svid_audience: required_env("PRAXIS_JWT_SVID_AUDIENCE")?,
    })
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
    let (name, description, url) = match &state.role {
        Role::Orchestrator(_config) => (
            "ACME Workflow Orchestrator",
            "Accepts an ACME workflow request and coordinates two delegated A2A agents.",
            env::var("ORCHESTRATOR_PUBLIC_URL").unwrap_or_else(|_| "https://orchestrator.invalid".to_owned()),
        ),
        Role::Agent(config) => (
            if config.name == "agent-a" { "Agent A" } else { "Agent B" },
            "Accepts a workflow step through Praxis delegation.",
            match config.name.as_str() {
                "agent-a" => env::var("AGENT_A_PUBLIC_URL").unwrap_or_else(|_| "https://agent-a.invalid".to_owned()),
                _ => env::var("AGENT_B_PUBLIC_URL").unwrap_or_else(|_| "https://agent-b.invalid".to_owned()),
            },
        ),
    };
    let mut supported_interfaces =
        vec![json!({"url": url, "protocolBinding": "HTTP+JSON", "protocolVersion": A2A_VERSION})];
    if matches!(&state.role, Role::Agent(_)) {
        supported_interfaces
            .push(json!({"url": format!("{url}/"), "protocolBinding": "JSONRPC", "protocolVersion": A2A_VERSION}));
    }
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
    match &state.role {
        Role::Orchestrator(config) => start_workflow(state.clone(), config.clone(), headers, request).await,
        Role::Agent(config) => run_agent_step(config, headers, request).await,
    }
}

async fn start_workflow(
    state: AppState,
    config: Arc<OrchestratorConfig>,
    headers: HeaderMap,
    request: A2aRequest,
) -> Result<Response, ApiError> {
    if !request
        .configuration
        .as_ref()
        .is_some_and(|configuration| configuration.return_immediately)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "returnImmediately must be true for this long-running PoC",
        ));
    }
    let caller_spiffe_id = authenticate_caller(&headers).await?;
    let subject_token = Zeroizing::new(
        headers
            .get(SUBJECT_TOKEN_HEADER)
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
            .ok_or(ApiError::new(StatusCode::BAD_REQUEST, "subject token is required"))?
            .to_owned(),
    );
    let root_claims = config.subject_verifier.verify(subject_token.as_str()).await?;
    let root_subject = root_claims.sub;
    let expiration = root_claims.exp;
    let message_text = request
        .message
        .parts
        .iter()
        .filter_map(|part| part.text.as_deref())
        .collect::<Vec<_>>()
        .join(" ");
    if message_text.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "A2A message must contain text"));
    }
    let task_id = Uuid::new_v4().to_string();
    let context_id = Uuid::new_v4().to_string();
    let workflow_id = config
        .configured_workflow_id
        .clone()
        .or_else(|| {
            env::var("POC_WORKFLOW_ID_PREFIX")
                .ok()
                .map(|prefix| format!("{prefix}-{task_id}"))
        })
        .unwrap_or_else(|| format!("workflow-{task_id}"));
    let initial_task = make_task(&task_id, &context_id, "TASK_STATE_WORKING", None);
    state.tasks.write().await.insert(
        task_id.clone(),
        TaskRecord {
            caller_spiffe_id: caller_spiffe_id.clone(),
            task: initial_task.clone(),
        },
    );
    let task_store = state.tasks.clone();
    let client = state.client.clone();
    let caller_spiffe_id = caller_spiffe_id.clone();
    tokio::spawn(async move {
        let result = run_delegation_workflow(
            client,
            &config,
            WorkflowInput {
                workflow_id: &workflow_id,
                root_subject: &root_subject,
                caller_spiffe_id: &caller_spiffe_id,
                subject_exp: expiration,
                request_text: &message_text,
            },
            subject_token,
        )
        .await;
        let final_task = match result {
            Ok(summary) => make_task(
                &task_id,
                &context_id,
                "TASK_STATE_COMPLETED",
                Some(vec![A2aArtifact {
                    artifact_id: "delegation-results".to_owned(),
                    parts: vec![A2aPartOut {
                        text: serde_json::to_string(&summary).unwrap_or_else(|_| "{}".to_owned()),
                    }],
                }]),
            ),
            Err(()) => make_task(
                &task_id,
                &context_id,
                "TASK_STATE_FAILED",
                Some(vec![A2aArtifact {
                    artifact_id: "delegation-error".to_owned(),
                    parts: vec![A2aPartOut {
                        text: "Workflow delegation PoC failed; inspect redacted workload logs.".to_owned(),
                    }],
                }]),
            ),
        };
        task_store.write().await.insert(
            task_id.clone(),
            TaskRecord {
                caller_spiffe_id,
                task: final_task,
            },
        );
    });
    Ok(json_response(
        StatusCode::OK,
        A2A_CONTENT_TYPE,
        json!({"task": initial_task}),
    ))
}

async fn run_delegation_workflow(
    client: Client,
    config: &OrchestratorConfig,
    input: WorkflowInput<'_>,
    mut subject_token: Zeroizing<String>,
) -> Result<Value, ()> {
    let session_id = initiate(&client, config, input.workflow_id, subject_token.as_str()).await?;
    subject_token.zeroize();
    let context = WorkflowContext {
        input,
        session_id: &session_id,
    };
    let workflow_result = execute_workflow_steps(&client, config, &context).await;
    revoke(&client, config, input.workflow_id, &session_id).await?;
    let revoke_enforced = acquire_after_revoke(&client, config, input.workflow_id, &session_id).await?;
    let mut summary = workflow_result?;
    let Some(summary_object) = summary.as_object_mut() else {
        return Err(());
    };
    summary_object.insert("revocation_denied_future_acquire".to_owned(), json!(revoke_enforced));
    summary_object.insert("caller_spiffe_id".to_owned(), json!(context.input.caller_spiffe_id));
    summary_object.insert("a2a_task_state".to_owned(), json!("TASK_STATE_COMPLETED"));
    if !revoke_enforced {
        return Err(());
    }
    println!("POC_E2E_RESULT={summary}");
    Ok(summary)
}

async fn execute_workflow_steps(
    client: &Client,
    config: &OrchestratorConfig,
    context: &WorkflowContext<'_>,
) -> Result<Value, ()> {
    let _ = fetch_agent_card(client, config, "agent-a", context).await?;
    let agent_a = call_target(client, config, "agent-a", context).await?;
    let root_subject_unchanged_a = agent_a.subject == context.input.root_subject;
    let mut wait_seconds = 0u64;
    if config.wait_after_target_a {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| ())?
            .as_secs();
        wait_seconds = context.input.subject_exp.saturating_sub(now).saturating_add(2);
        sleep(Duration::from_secs(wait_seconds)).await;
    }
    let _ = fetch_agent_card(client, config, "agent-b", context).await?;
    let agent_b = call_target(client, config, "agent-b", context).await?;
    let root_subject_unchanged_b = agent_b.subject == context.input.root_subject;
    if !agent_a.internal_headers_absent
        || !agent_b.internal_headers_absent
        || !root_subject_unchanged_a
        || !root_subject_unchanged_b
    {
        return Err(());
    }
    Ok(json!({
        "workflow_id": context.input.workflow_id,
        "root_subject": context.input.root_subject,
        "agent_a": {"audience": agent_a.audience, "expires_at": agent_a.expires_at, "root_subject_unchanged": root_subject_unchanged_a, "internal_headers_absent": agent_a.internal_headers_absent, "subject": agent_a.subject, "delegated_token": agent_a.delegated_token},
        "agent_b": {"audience": agent_b.audience, "expires_at": agent_b.expires_at, "root_subject_unchanged": root_subject_unchanged_b, "internal_headers_absent": agent_b.internal_headers_absent, "subject": agent_b.subject, "delegated_token": agent_b.delegated_token},
        "subject_token_expiry_wait_seconds": wait_seconds,
        "input_message_id_present": true
    }))
}

async fn initiate(
    client: &Client,
    config: &OrchestratorConfig,
    workflow_id: &str,
    subject_token: &str,
) -> Result<String, ()> {
    let workload_token = fetch_workload_token(&config.praxis_jwt_svid_audience).await?;
    let response = client
        .post(format!("{}/_praxis/delegations/initiate", config.praxis_base_url))
        .bearer_auth(workload_token.as_str())
        .header(WORKFLOW_HEADER, workflow_id)
        .header(TARGETS_HEADER, "agent-a,agent-b")
        .header(SCOPE_HEADER, "agent.invoke")
        .header(SUBJECT_TOKEN_HEADER, subject_token)
        .send()
        .await
        .map_err(|_| ())?;
    let status = response.status();
    trace(
        "orchestrator",
        "praxis_initiate",
        json!({
            "workflow_id": workflow_id,
            "targets": "agent-a,agent-b",
            "scope": "agent.invoke",
            "praxis_status": status.as_u16(),
            "subject_token": token_record(subject_token),
            "workload_jwt_svid": token_record(workload_token.as_str()),
        }),
    );
    if status != StatusCode::CREATED {
        return Err(());
    }
    response
        .json::<InitiateResponse>()
        .await
        .map(|result| {
            trace(
                "orchestrator",
                "praxis_initiate_session",
                json!({"delegation_session_id": result.delegation_session_id}),
            );
            result.delegation_session_id
        })
        .map_err(|_| ())
}

async fn fetch_agent_card(
    client: &Client,
    config: &OrchestratorConfig,
    target: &str,
    context: &WorkflowContext<'_>,
) -> Result<AgentCard, ()> {
    let base_url = match target {
        "agent-a" => &config.target_a_base_url,
        "agent-b" => &config.target_b_base_url,
        _ => return Err(()),
    };
    let workload_token = fetch_workload_token(&config.praxis_jwt_svid_audience).await?;
    let response = client
        .get(format!("{base_url}/.well-known/agent-card.json"))
        .bearer_auth(workload_token.as_str())
        .header("A2A-Version", A2A_VERSION)
        .header(WORKFLOW_HEADER, context.input.workflow_id)
        .header(SESSION_HEADER, context.session_id)
        .send()
        .await
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    let card = response.json::<AgentCard>().await.map_err(|_| ())?;
    let interface = card.supported_interfaces.first().ok_or(())?;
    if interface.protocol_binding != "HTTP+JSON"
        || interface.protocol_version != A2A_VERSION
        || !interface.url.starts_with(base_url)
    {
        return Err(());
    }
    Ok(card)
}

async fn call_target(
    client: &Client,
    config: &OrchestratorConfig,
    target: &str,
    context: &WorkflowContext<'_>,
) -> Result<AgentEvidence, ()> {
    let base_url = match target {
        "agent-a" => &config.target_a_base_url,
        "agent-b" => &config.target_b_base_url,
        _ => return Err(()),
    };
    let workload_token = fetch_workload_token(&config.praxis_jwt_svid_audience).await?;
    let request_body = json!({
        "message": {
            "messageId": Uuid::new_v4().to_string(),
            "role": "ROLE_USER",
            "parts": [{"text": context.input.request_text}]
        },
        "configuration": {"acceptedOutputModes": ["application/json"]}
    });
    let response = client
        .post(format!("{base_url}/message:send"))
        .bearer_auth(workload_token.as_str())
        .header(header::CONTENT_TYPE, A2A_CONTENT_TYPE)
        .header("A2A-Version", A2A_VERSION)
        .header(WORKFLOW_HEADER, context.input.workflow_id)
        .header(SESSION_HEADER, context.session_id)
        .json(&request_body)
        .send()
        .await
        .map_err(|_| ())?;
    trace(
        "orchestrator",
        "praxis_acquire_and_proxy",
        json!({
            "target": target,
            "workflow_id": context.input.workflow_id,
            "delegation_session_id": context.session_id,
            "praxis_status": response.status().as_u16(),
            "workload_jwt_svid": token_record(workload_token.as_str()),
        }),
    );
    if !response.status().is_success() {
        return Err(());
    }
    let value: Value = response.json().await.map_err(|_| ())?;
    let task = value.get("task").ok_or(())?;
    if task.pointer("/status/state").and_then(Value::as_str) != Some("TASK_STATE_COMPLETED") {
        return Err(());
    }
    let artifact_text = task
        .pointer("/artifacts/0/parts/0/text")
        .and_then(Value::as_str)
        .ok_or(())?;
    let evidence: AgentEvidence = serde_json::from_str(artifact_text).map_err(|_| ())?;
    let expected_audience = match target {
        "agent-a" => &config.target_a_audience,
        "agent-b" => &config.target_b_audience,
        _ => return Err(()),
    };
    if &evidence.audience != expected_audience {
        return Err(());
    }
    Ok(evidence)
}

async fn revoke(client: &Client, config: &OrchestratorConfig, workflow_id: &str, session_id: &str) -> Result<(), ()> {
    let workload_token = fetch_workload_token(&config.praxis_jwt_svid_audience).await?;
    let response = client
        .post(format!("{}/_praxis/delegations/revoke", config.praxis_base_url))
        .bearer_auth(workload_token.as_str())
        .header(WORKFLOW_HEADER, workflow_id)
        .header(SESSION_HEADER, session_id)
        .send()
        .await
        .map_err(|_| ())?;
    trace(
        "orchestrator",
        "praxis_revoke",
        json!({
            "workflow_id": workflow_id,
            "delegation_session_id": session_id,
            "praxis_status": response.status().as_u16(),
        }),
    );
    if response.status() == StatusCode::NO_CONTENT {
        Ok(())
    } else {
        Err(())
    }
}

async fn acquire_after_revoke(
    client: &Client,
    config: &OrchestratorConfig,
    workflow_id: &str,
    session_id: &str,
) -> Result<bool, ()> {
    let workload_token = fetch_workload_token(&config.praxis_jwt_svid_audience).await?;
    let response = client
        .get(format!(
            "{}/agent-a/.well-known/agent-card.json",
            config.praxis_base_url
        ))
        .bearer_auth(workload_token.as_str())
        .header("A2A-Version", A2A_VERSION)
        .header(WORKFLOW_HEADER, workflow_id)
        .header(SESSION_HEADER, session_id)
        .send()
        .await
        .map_err(|_| ())?;
    let denied = response.status() == StatusCode::FORBIDDEN;
    trace(
        "orchestrator",
        "praxis_acquire_after_revoke",
        json!({
            "workflow_id": workflow_id,
            "delegation_session_id": session_id,
            "praxis_status": response.status().as_u16(),
            "expected_status": 403,
            "revocation_enforced": denied,
        }),
    );
    Ok(denied)
}

async fn fetch_workload_token(audience: &str) -> Result<Zeroizing<String>, ()> {
    let client = WorkloadApiClient::connect_env().await.map_err(|_| ())?;
    let token = client.fetch_jwt_token([audience], None).await.map_err(|_| ())?;
    Ok(Zeroizing::new(token))
}

async fn run_agent_step(config: &AgentConfig, headers: HeaderMap, request: A2aRequest) -> Result<Response, ApiError> {
    let (caller_spiffe_id, claims, token) = authenticate_agent_request(config, &headers).await?;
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
            "delegated_token": token_record(token.as_str()),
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
        "delegated_token": token_record(token.as_str())
    });
    let evidence_text = serde_json::to_string(&evidence)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "unable to form result"))?;
    let task = A2aTask {
        id: Uuid::new_v4().to_string(),
        context_id: message_id,
        status: A2aTaskStatus {
            state: "TASK_STATE_COMPLETED".to_owned(),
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

async fn get_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Role::Orchestrator(_) = &state.role else {
        return Err(ApiError::with_reason(
            StatusCode::NOT_FOUND,
            "task not found",
            "TASK_NOT_FOUND",
        ));
    };
    if headers.get("A2A-Version").and_then(|value| value.to_str().ok()) != Some(A2A_VERSION) {
        return Err(ApiError::with_reason(
            StatusCode::BAD_REQUEST,
            "unsupported A2A version",
            "VERSION_NOT_SUPPORTED",
        ));
    }
    let caller_spiffe_id = authenticate_caller(&headers).await?;
    let tasks = state.tasks.read().await;
    let record = tasks.get(&task_id).ok_or(ApiError::with_reason(
        StatusCode::NOT_FOUND,
        "task not found",
        "TASK_NOT_FOUND",
    ))?;
    if !record.caller_spiffe_id.is_empty() && record.caller_spiffe_id != caller_spiffe_id {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "task belongs to another caller"));
    }
    Ok(json_response(StatusCode::OK, A2A_CONTENT_TYPE, record.task.clone()))
}

async fn authenticate_caller(headers: &HeaderMap) -> Result<String, ApiError> {
    let token = bearer_token(headers)?;
    validate_workload_jwt_svid(token.as_str(), ORCHESTRATOR_JWT_SVID_AUDIENCE).await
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
        if matches!(&state.role, Role::Agent(_)) {
            return handle_json_rpc(State(state), headers, value).await;
        }
        return ApiError::new(StatusCode::BAD_REQUEST, "JSON-RPC is supported only by A2A agents").into_response();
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
        "GetTask" => {
            let Some(task_id) = request.params.get("id").and_then(Value::as_str) else {
                return jsonrpc_error(request.id, -32602, "GetTask params require an id", Value::Null);
            };
            match get_task(State(state), Path(task_id.to_owned()), headers).await {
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

fn make_task(task_id: &str, context_id: &str, state: &str, artifacts: Option<Vec<A2aArtifact>>) -> Value {
    serde_json::to_value(A2aTask {
        id: task_id.to_owned(),
        context_id: context_id.to_owned(),
        status: A2aTaskStatus {
            state: state.to_owned(),
            message: None,
        },
        artifacts,
    })
    .unwrap_or_else(|_| json!({"id": task_id, "contextId": context_id, "status": {"state": "TASK_STATE_FAILED"}}))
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
