//! HTTP MCP transport — stateful, thread-per-session model.
//!
//! Each MCP session (identified by `Mcp-Session-Id`) runs on a dedicated OS thread
//! with its own single-threaded tokio runtime and `McpServer` instance. This sidesteps
//! the `!Send` constraint of `McpServer` while still providing true per-session
//! isolation.
//!
//! Protocol: MCP Streamable HTTP (2025-03-26)
//! - `POST /mcp`: JSON-RPC requests (`application/json` or `text/event-stream` when
//!   the client explicitly asks for SSE without JSON).
//! - `GET /mcp`: SSE notification stream bound to `Mcp-Session-Id`.
//! - `DELETE /mcp`: explicit session termination.
//! - `GET /health`: liveness check.
//!
//! Security defaults:
//! - Loopback binds (`127.0.0.1`, `::1`, `localhost`) enforce `Host` validation
//!   (DNS-rebinding defense) and reject non-loopback `Origin` headers.
//! - Non-loopback binds (e.g. `0.0.0.0`) fail closed unless a bearer token
//!   (`--auth-token` / `THALORA_MCP_TOKEN`) is configured, or
//!   `--allow-insecure-remote` / `THALORA_ALLOW_INSECURE_HTTP=1` is explicitly set.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use crate::protocols::mcp_server::core::McpServer;

/// Minimum recommended length for a bearer token on non-loopback binds.
const MIN_AUTH_TOKEN_LEN: usize = 16;

/// Configuration for the HTTP MCP server.
#[derive(Debug, Clone)]
pub struct HttpTransportConfig {
    /// Interface address to bind (default: `127.0.0.1`).
    pub host: String,
    /// TCP port to listen on (default: `8080`).
    pub port: u16,
    /// Optional bearer token required on `/mcp` (`Authorization: Bearer <token>`).
    /// Required whenever `host` is non-loopback unless `allow_insecure_remote` is true.
    pub auth_token: Option<String>,
    /// Explicit opt-in to bind a non-loopback address without authentication.
    pub allow_insecure_remote: bool,
    /// Maximum concurrent MCP sessions (default: 64).
    pub max_sessions: usize,
}

impl HttpTransportConfig {
    /// Build configuration from host/port plus environment defaults:
    /// - `THALORA_MCP_TOKEN`
    /// - `THALORA_ALLOW_INSECURE_HTTP`
    /// - `THALORA_MAX_MCP_SESSIONS`
    pub fn from_env(host: String, port: u16) -> Self {
        let auth_token = std::env::var("THALORA_MCP_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let allow_insecure_remote = std::env::var("THALORA_ALLOW_INSECURE_HTTP")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        let max_sessions: usize = std::env::var("THALORA_MAX_MCP_SESSIONS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(64);

        Self {
            host,
            port,
            auth_token,
            allow_insecure_remote,
            max_sessions,
        }
    }
}

// ---------------------------------------------------------------------------
// Security validation helpers
// ---------------------------------------------------------------------------

/// True if `host` refers to a loopback address (`127.0.0.0/8`, `::1`, or `localhost`).
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Extract the hostname (without optional `:port` or IPv6 brackets) from a `Host` header.
fn host_header_hostname(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let end = rest.find(']')?;
        return Some(&rest[..end]);
    }
    Some(raw.split(':').next().unwrap_or(raw))
}

/// Constant-time byte comparison to prevent timing side channels on bearer tokens.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Validate that the bind configuration satisfies the fail-closed security policy.
pub fn validate_bind_config(config: &HttpTransportConfig) -> anyhow::Result<()> {
    let loopback = is_loopback_host(&config.host);
    if let Some(token) = config.auth_token.as_deref()
        && token.len() < MIN_AUTH_TOKEN_LEN
    {
        anyhow::bail!("HTTP MCP auth token must be at least {MIN_AUTH_TOKEN_LEN} characters long");
    }

    if !loopback && config.auth_token.is_none() && !config.allow_insecure_remote {
        anyhow::bail!(
            "Refusing to bind HTTP MCP server to non-loopback host '{}' without authentication. \
             Set --auth-token / THALORA_MCP_TOKEN (min {} chars), bind to 127.0.0.1, or pass \
             --allow-insecure-remote / THALORA_ALLOW_INSECURE_HTTP=1 for a trusted private network.",
            config.host,
            MIN_AUTH_TOKEN_LEN
        );
    }

    if !loopback && config.auth_token.is_none() && config.allow_insecure_remote {
        tracing::warn!(
            host = %config.host,
            "HTTP MCP server is bound to a non-loopback address WITHOUT authentication \
             (THALORA_ALLOW_INSECURE_HTTP / --allow-insecure-remote)"
        );
    }

    Ok(())
}

/// Validate `Authorization`, `Host` (DNS rebinding), and `Origin` (CSRF / browser isolation)
/// headers on incoming `/mcp` requests.
#[allow(clippy::result_large_err)]
fn check_request_security(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    // 1. Bearer authentication (when configured)
    if let Some(expected) = state.auth_token.as_deref() {
        let supplied = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            });
        let authorized =
            supplied.is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()));
        if !authorized {
            return Err(Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header("WWW-Authenticate", "Bearer")
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": {
                            "code": -32000,
                            "message": "Unauthorized: missing or invalid Bearer token"
                        }
                    }))
                    .unwrap(),
                ))
                .unwrap());
        }
    }

    // 2. DNS-rebinding defense on loopback binds: Host header must also be loopback
    if state.is_loopback
        && let Some(raw_host) = headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
    {
        let valid_host = host_header_hostname(raw_host).is_some_and(is_loopback_host);
        if !valid_host {
            tracing::warn!(host = %raw_host, "Rejected MCP request with non-loopback Host header");
            return Err(forbidden_response(
                "Forbidden: invalid Host header for loopback MCP server",
            ));
        }
    }

    // 3. Origin validation per MCP Streamable HTTP (2025-03-26):
    // Non-browser clients omit Origin; browser requests include Origin and must be
    // same-host / loopback.
    if let Some(origin_raw) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        let origin_allowed = url::Url::parse(origin_raw)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .is_some_and(|origin_host| {
                is_loopback_host(&origin_host)
                    || (!state.is_loopback && origin_host.eq_ignore_ascii_case(&state.bind_host))
            });
        if !origin_allowed {
            tracing::warn!(origin = %origin_raw, "Rejected MCP request with disallowed Origin header");
            return Err(forbidden_response(
                "Forbidden: cross-origin browser requests are not allowed",
            ));
        }
    }

    Ok(())
}

fn forbidden_response(message: &str) -> Response {
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from(
            serde_json::to_string(&json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32000, "message": message }
            }))
            .unwrap(),
        ))
        .unwrap()
}

/// True when the client explicitly asks for `text/event-stream` and does not accept
/// `application/json` (or `*/*`).
fn prefers_sse_only(headers: &HeaderMap) -> bool {
    let Some(accept) = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let lower = accept.to_ascii_lowercase();
    lower.contains("text/event-stream")
        && !lower.contains("application/json")
        && !lower.contains("*/*")
}

// ---------------------------------------------------------------------------
// Session message types
// ---------------------------------------------------------------------------

struct SessionMsg {
    method: String,
    params: Value,
    response_tx: oneshot::Sender<Value>,
}

// `SyncSender<SessionMsg>` is `Send` because `SessionMsg: Send`:
// - `String: Send`, `Value: Send`, `oneshot::Sender<Value>: Send`
struct SessionHandle {
    tx: std::sync::mpsc::SyncSender<SessionMsg>,
    /// Broadcast channel for server-initiated JSON-RPC notifications (consumed by `GET /mcp` SSE).
    notifications: broadcast::Sender<String>,
}

// ---------------------------------------------------------------------------
// Shared axum state
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct AppState {
    sessions: Arc<RwLock<HashMap<String, SessionHandle>>>,
    max_sessions: usize,
    auth_token: Option<String>,
    bind_host: String,
    is_loopback: bool,
}

// ---------------------------------------------------------------------------
// Session worker thread
// ---------------------------------------------------------------------------

/// Spawn an OS thread that owns a `McpServer` and processes requests via a
/// sync channel. Returns a `SessionHandle` for routing requests to this session.
fn spawn_session() -> SessionHandle {
    let (tx, rx) = std::sync::mpsc::sync_channel::<SessionMsg>(64);
    let (notifications, _) = broadcast::channel::<String>(64);

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("session tokio runtime");

        let local = tokio::task::LocalSet::new();
        local.block_on(&rt, async move {
            let mut server = McpServer::new();

            while let Ok(msg) = rx.recv() {
                let result = dispatch(&mut server, &msg.method, msg.params).await;
                // Ignore send errors (client may have disconnected)
                let _ = msg.response_tx.send(result);
            }
        });
    });

    SessionHandle { tx, notifications }
}

/// Dispatch a single JSON-RPC method call on the session's `McpServer`.
async fn dispatch(server: &mut McpServer, method: &str, params: Value) -> Value {
    match method {
        "initialize" => {
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "thalora-mcp-server",
                    "version": env!("CARGO_PKG_VERSION")
                }
            })
        }
        "tools/list" => {
            let defs = server.get_tool_definitions();
            json!({ "tools": defs })
        }
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = params.get("arguments").cloned().unwrap_or_default();
            let result = server.call_tool(name, arguments).await;
            // Convert McpResponse to a JSON-RPC-friendly Value
            let is_error = result.is_error;
            let content = result.content;
            json!({ "content": content, "isError": is_error })
        }
        "notifications/initialized" | "notifications/cancelled" | "notifications/progress" => {
            // Notifications don't require a response; return a sentinel
            json!(null)
        }
        other => {
            json!({
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {other}")
                }
            })
        }
    }
}

// ---------------------------------------------------------------------------
// axum route handlers
// ---------------------------------------------------------------------------

async fn handle_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Response {
    if let Err(resp) = check_request_security(&state, &headers) {
        return resp;
    }

    let id = req.get("id").cloned().unwrap_or(json!(null));
    let method = req
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let params = req.get("params").cloned().unwrap_or_default();

    let is_initialize = method == "initialize";

    // Route / create session
    let (result, new_session_id): (Value, Option<String>) = if is_initialize {
        // Check session limit before spawning a new thread
        let current_count = state.sessions.read().len();
        if current_count >= state.max_sessions {
            tracing::warn!(
                current = current_count,
                max = state.max_sessions,
                "MCP session limit reached, rejecting new session"
            );
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32000,
                            "message": "Server at maximum session capacity"
                        }
                    }))
                    .unwrap(),
                ))
                .unwrap();
        }

        // New session
        let sid = uuid::Uuid::new_v4().to_string();
        let handle = spawn_session();
        let (response_tx, response_rx) = oneshot::channel();
        let _ = handle.tx.send(SessionMsg {
            method,
            params,
            response_tx,
        });
        state.sessions.write().insert(sid.clone(), handle);
        let result = response_rx.await.unwrap_or_default();
        (result, Some(sid))
    } else {
        // Existing session
        let sid = match headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from)
        {
            Some(s) => s,
            None => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("Content-Type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::to_string(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32600, "message": "Missing Mcp-Session-Id header" }
                        }))
                        .unwrap(),
                    ))
                    .unwrap();
            }
        };

        let (response_tx, response_rx) = oneshot::channel();
        let sent = {
            let sessions = state.sessions.read();
            if let Some(handle) = sessions.get(&sid) {
                handle
                    .tx
                    .send(SessionMsg {
                        method,
                        params,
                        response_tx,
                    })
                    .is_ok()
            } else {
                false
            }
        };

        if !sent {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32001, "message": "Session not found or closed" }
                    }))
                    .unwrap(),
                ))
                .unwrap();
        }

        (response_rx.await.unwrap_or_default(), None)
    };

    // Notifications return null result — send 202 Accepted with no body
    if result.is_null() {
        let mut builder = Response::builder()
            .status(StatusCode::ACCEPTED)
            .header("Content-Type", "application/json");
        if let Some(ref sid) = new_session_id {
            builder = builder.header("Mcp-Session-Id", sid.as_str());
        }
        return builder.body(axum::body::Body::empty()).unwrap();
    }

    // Build JSON-RPC response
    let body = if result.get("error").is_some() {
        json!({ "jsonrpc": "2.0", "id": id, "error": result["error"] })
    } else {
        json!({ "jsonrpc": "2.0", "id": id, "result": result })
    };
    let serialized = serde_json::to_string(&body).unwrap();

    if prefers_sse_only(&headers) {
        let sse_body = format!("event: message\ndata: {serialized}\n\n");
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "text/event-stream")
            .header("Cache-Control", "no-cache");
        if let Some(ref sid) = new_session_id {
            builder = builder.header("Mcp-Session-Id", sid.as_str());
        }
        return builder.body(axum::body::Body::from(sse_body)).unwrap();
    }

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/json");
    if let Some(ref sid) = new_session_id {
        builder = builder.header("Mcp-Session-Id", sid.as_str());
    }
    builder.body(axum::body::Body::from(serialized)).unwrap()
}

/// `GET /mcp`: Server-Sent Events stream for server-initiated notifications on an
/// existing MCP session (MCP Streamable HTTP 2025-03-26).
async fn handle_mcp_sse(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_request_security(&state, &headers) {
        return resp;
    }

    let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
    else {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": "Missing Mcp-Session-Id header" }
                }))
                .unwrap(),
            ))
            .unwrap();
    };

    let rx = {
        let sessions = state.sessions.read();
        sessions
            .get(&sid)
            .map(|handle| handle.notifications.subscribe())
    };
    let Some(rx) = rx else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32001, "message": "Session not found or closed" }
                }))
                .unwrap(),
            ))
            .unwrap();
    };

    let event_stream = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(payload) => {
                    let event = Event::default().event("message").data(payload);
                    return Some((Ok::<Event, Infallible>(event), rx));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Sse::new(event_stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

/// `DELETE /mcp`: Terminate an existing MCP session and tear down its worker thread.
async fn handle_mcp_delete(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_request_security(&state, &headers) {
        return resp;
    }

    let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
    else {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32600, "message": "Missing Mcp-Session-Id header" }
                }))
                .unwrap(),
            ))
            .unwrap();
    };

    let removed = state.sessions.write().remove(&sid).is_some();
    if removed {
        Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(axum::body::Body::empty())
            .unwrap()
    } else {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Content-Type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32001, "message": "Session not found or closed" }
                }))
                .unwrap(),
            ))
            .unwrap()
    }
}

async fn health_handler() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

fn build_router(config: &HttpTransportConfig) -> Router {
    let state = AppState {
        sessions: Arc::new(RwLock::new(HashMap::new())),
        max_sessions: config.max_sessions,
        auth_token: config.auth_token.clone(),
        bind_host: config.host.clone(),
        is_loopback: is_loopback_host(&config.host),
    };

    Router::new()
        .route(
            "/mcp",
            post(handle_mcp)
                .get(handle_mcp_sse)
                .delete(handle_mcp_delete),
        )
        .route("/health", get(health_handler))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Start the HTTP MCP server using environment-variable security settings.
pub async fn run_http_transport(host: String, port: u16) -> anyhow::Result<()> {
    run_http_transport_with_config(HttpTransportConfig::from_env(host, port)).await
}

/// Start the HTTP MCP server with explicit configuration. Each session runs on
/// a dedicated OS thread so the `!Send` server is never sent across thread boundaries.
pub async fn run_http_transport_with_config(config: HttpTransportConfig) -> anyhow::Result<()> {
    validate_bind_config(&config)?;

    let app = build_router(&config);
    let addr = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        addr = %addr,
        authenticated = config.auth_token.is_some(),
        "Thalora HTTP MCP server listening"
    );
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn test_state(host: &str, auth_token: Option<&str>) -> AppState {
        AppState {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            max_sessions: 4,
            auth_token: auth_token.map(str::to_string),
            bind_host: host.to_string(),
            is_loopback: is_loopback_host(host),
        }
    }

    #[test]
    fn loopback_host_detection() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.1.1"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("LOCALHOST"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("::"));
        assert!(!is_loopback_host("192.168.1.5"));
        assert!(!is_loopback_host("evil.com"));
    }

    #[test]
    fn bind_config_fails_closed_on_unauthenticated_non_loopback() {
        let loopback = HttpTransportConfig {
            host: "127.0.0.1".into(),
            port: 8080,
            auth_token: None,
            allow_insecure_remote: false,
            max_sessions: 8,
        };
        assert!(validate_bind_config(&loopback).is_ok());

        let remote_no_auth = HttpTransportConfig {
            host: "0.0.0.0".into(),
            port: 8080,
            auth_token: None,
            allow_insecure_remote: false,
            max_sessions: 8,
        };
        assert!(validate_bind_config(&remote_no_auth).is_err());

        let short_token = HttpTransportConfig {
            host: "0.0.0.0".into(),
            port: 8080,
            auth_token: Some("short".into()),
            allow_insecure_remote: false,
            max_sessions: 8,
        };
        assert!(validate_bind_config(&short_token).is_err());

        let remote_with_token = HttpTransportConfig {
            host: "0.0.0.0".into(),
            port: 8080,
            auth_token: Some("0123456789abcdef".into()),
            allow_insecure_remote: false,
            max_sessions: 8,
        };
        assert!(validate_bind_config(&remote_with_token).is_ok());

        let remote_explicit_opt_in = HttpTransportConfig {
            host: "0.0.0.0".into(),
            port: 8080,
            auth_token: None,
            allow_insecure_remote: true,
            max_sessions: 8,
        };
        assert!(validate_bind_config(&remote_explicit_opt_in).is_ok());
    }

    #[test]
    fn request_security_blocks_dns_rebinding_and_cross_origin() {
        let state = test_state("127.0.0.1", None);

        // No Host / Origin (e.g. unit test / non-browser client): allowed
        assert!(check_request_security(&state, &HeaderMap::new()).is_ok());

        // Loopback Host + loopback Origin: allowed
        let mut ok_headers = HeaderMap::new();
        ok_headers.insert("host", HeaderValue::from_static("127.0.0.1:8080"));
        ok_headers.insert("origin", HeaderValue::from_static("http://localhost:3000"));
        assert!(check_request_security(&state, &ok_headers).is_ok());

        // DNS rebinding Host header: rejected with 403
        let mut rebind = HeaderMap::new();
        rebind.insert("host", HeaderValue::from_static("attacker.example:8080"));
        let resp = check_request_security(&state, &rebind).unwrap_err();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Cross-origin browser request: rejected with 403
        let mut xorigin = HeaderMap::new();
        xorigin.insert("host", HeaderValue::from_static("localhost:8080"));
        xorigin.insert("origin", HeaderValue::from_static("https://evil.example"));
        let resp = check_request_security(&state, &xorigin).unwrap_err();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn request_security_enforces_bearer_token() {
        let state = test_state("127.0.0.1", Some("super-secret-token-1234"));

        let resp = check_request_security(&state, &HeaderMap::new()).unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let mut wrong = HeaderMap::new();
        wrong.insert(
            "authorization",
            HeaderValue::from_static("Bearer wrong-token-value-9999"),
        );
        let resp = check_request_security(&state, &wrong).unwrap_err();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let mut ok = HeaderMap::new();
        ok.insert(
            "authorization",
            HeaderValue::from_static("Bearer super-secret-token-1234"),
        );
        assert!(check_request_security(&state, &ok).is_ok());
    }

    #[tokio::test]
    async fn http_mcp_lifecycle_auth_sse_and_delete() {
        let token = "test-bearer-token-0123456789";
        let config = HttpTransportConfig {
            host: "127.0.0.1".into(),
            port: 0,
            auth_token: Some(token.into()),
            allow_insecure_remote: false,
            max_sessions: 4,
        };
        let app = build_router(&config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // /health stays accessible without auth
        let health = client.get(format!("{base}/health")).send().await.unwrap();
        assert_eq!(health.status(), reqwest::StatusCode::OK);

        // /mcp rejects missing bearer token
        let unauth = client
            .post(format!("{base}/mcp"))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // /mcp rejects cross-origin browser requests even with a valid token
        let xorigin = client
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Origin", "https://evil.example")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .send()
            .await
            .unwrap();
        assert_eq!(xorigin.status(), reqwest::StatusCode::FORBIDDEN);

        // Initialize a session with valid bearer token
        let init = client
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .send()
            .await
            .unwrap();
        assert_eq!(init.status(), reqwest::StatusCode::OK);
        let sid = init
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        // Explicit SSE-only Accept returns text/event-stream
        let sse_post = client
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Mcp-Session-Id", &sid)
            .header("Accept", "text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_post.status(), reqwest::StatusCode::OK);
        assert!(
            sse_post
                .headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        let sse_text = sse_post.text().await.unwrap();
        assert!(sse_text.starts_with("event: message\ndata: "));
        assert!(sse_text.contains("\"tools\""));

        // DELETE /mcp tears down the session
        let del = client
            .delete(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Mcp-Session-Id", &sid)
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), reqwest::StatusCode::NO_CONTENT);

        // Subsequent call against deleted session returns 404
        let gone = client
            .post(format!("{base}/mcp"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Mcp-Session-Id", &sid)
            .json(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(gone.status(), reqwest::StatusCode::NOT_FOUND);

        server_task.abort();
    }
}
