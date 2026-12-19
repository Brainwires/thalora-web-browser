//! Chrome DevTools Protocol (CDP) wire types and backend trait.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Standard JSON-RPC 2.0 / CDP error code: invalid JSON payload.
pub const ERR_PARSE_ERROR: i64 = -32700;
/// Standard JSON-RPC 2.0 / CDP error code: invalid request object.
pub const ERR_INVALID_REQUEST: i64 = -32600;
/// Standard JSON-RPC 2.0 / CDP error code: unknown CDP method.
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
/// Standard JSON-RPC 2.0 / CDP error code: missing or invalid method parameters.
pub const ERR_INVALID_PARAMS: i64 = -32602;
/// Standard JSON-RPC 2.0 / CDP error code: internal error.
pub const ERR_INTERNAL_ERROR: i64 = -32603;
/// Standard CDP server error code for backend execution failures.
pub const ERR_SERVER_ERROR: i64 = -32000;

/// Heap-allocated, `Send` future returned by [`CdpBackend`] methods so the trait
/// remains object-safe (`Arc<dyn CdpBackend>`) without requiring `async-trait`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors returned by the CDP server lifecycle and transport layer.
#[derive(Debug, thiserror::Error)]
pub enum CdpError {
    /// Underlying TCP / I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// WebSocket protocol or handshake error.
    #[error("WebSocket error: {0}")]
    WebSocket(#[from] Box<tungstenite::Error>),
    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Backend execution error.
    #[error("Backend error: {0}")]
    Backend(String),
}

fn default_params() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Incoming CDP JSON-RPC command request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpRequest {
    /// Monotonically increasing client-chosen request identifier.
    pub id: u64,
    /// Fully qualified CDP method name, e.g. `"Page.navigate"`.
    pub method: String,
    /// Optional JSON parameters object (defaults to `{}` when omitted).
    #[serde(default = "default_params")]
    pub params: Value,
    /// Optional multiplexed target session identifier.
    #[serde(rename = "sessionId", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// JSON-RPC / CDP error object embedded in [`CdpResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdpErrorObject {
    /// Numeric JSON-RPC / CDP error code.
    pub code: i64,
    /// Human-readable error description.
    pub message: String,
}

/// Outgoing CDP JSON-RPC command response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpResponse {
    /// Echoed identifier from the corresponding [`CdpRequest`].
    pub id: u64,
    /// Result object when the command succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error object when the command failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CdpErrorObject>,
    /// Echoed multiplexed session identifier when present.
    #[serde(rename = "sessionId", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl CdpResponse {
    /// Construct a successful CDP response carrying `result`.
    pub fn ok(id: u64, result: Value, session_id: Option<String>) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
            session_id,
        }
    }

    /// Construct an error CDP response with `code` and `message`.
    pub fn err(id: u64, code: i64, message: impl Into<String>, session_id: Option<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(CdpErrorObject {
                code,
                message: message.into(),
            }),
            session_id,
        }
    }
}

/// Outgoing asynchronous CDP event notification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpEvent {
    /// Fully qualified CDP event name, e.g. `"Page.loadEventFired"`.
    pub method: String,
    /// Event payload object.
    pub params: Value,
    /// Optional multiplexed session identifier.
    #[serde(rename = "sessionId", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Metadata describing an inspectable browser target (page, worker, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetInfo {
    /// Unique identifier for this target.
    #[serde(rename = "targetId")]
    pub target_id: String,
    /// Target kind, e.g. `"page"`, `"iframe"`, or `"service_worker"`.
    #[serde(rename = "type")]
    pub target_type: String,
    /// Current document title.
    pub title: String,
    /// Current target URL.
    pub url: String,
    /// Whether a DevTools client is currently attached to this target.
    pub attached: bool,
}

/// Object-safe async backend trait bridging CDP commands to a browser engine.
pub trait CdpBackend: Send + Sync {
    /// List all currently open inspectable targets.
    fn list_targets(&self) -> BoxFuture<'_, Vec<TargetInfo>>;

    /// Create a new target navigated to `url`.
    fn create_target<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<TargetInfo, String>>;

    /// Close the target identified by `target_id`. Returns `Ok(true)` if closed.
    fn close_target<'a>(&'a self, target_id: &'a str) -> BoxFuture<'a, Result<bool, String>>;

    /// Navigate `target_id` to `url`, returning navigation metadata (e.g. `frameId`).
    fn navigate<'a>(
        &'a self,
        target_id: &'a str,
        url: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>>;

    /// Reload the current document in `target_id`.
    fn reload<'a>(&'a self, target_id: &'a str) -> BoxFuture<'a, Result<(), String>>;

    /// Capture a PNG screenshot of `target_id`, optionally covering the full scrollable page.
    fn capture_screenshot<'a>(
        &'a self,
        target_id: &'a str,
        full_page: bool,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>>;

    /// Serialize the full HTML document of `target_id`.
    fn get_document_html<'a>(&'a self, target_id: &'a str)
    -> BoxFuture<'a, Result<String, String>>;

    /// Find the first DOM node matching CSS `selector` in `target_id`.
    fn query_selector<'a>(
        &'a self,
        target_id: &'a str,
        selector: &'a str,
    ) -> BoxFuture<'a, Result<Option<u64>, String>>;

    /// Find all DOM nodes matching CSS `selector` in `target_id`.
    fn query_selector_all<'a>(
        &'a self,
        target_id: &'a str,
        selector: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u64>, String>>;

    /// Evaluate a JavaScript `expression` in `target_id`.
    fn evaluate<'a>(
        &'a self,
        target_id: &'a str,
        expression: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>>;

    /// Replace the list of blocked URL patterns for `target_id`.
    fn set_blocked_urls<'a>(
        &'a self,
        target_id: &'a str,
        urls: Vec<String>,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Fetch the stored network response body for `request_id` on `target_id`.
    fn get_response_body<'a>(
        &'a self,
        target_id: &'a str,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;

    /// Return all cookies visible to `target_id`.
    fn get_cookies<'a>(&'a self, target_id: &'a str) -> BoxFuture<'a, Result<Vec<Value>, String>>;

    /// Dispatch a synthetic mouse input event to `target_id`.
    fn dispatch_mouse_event<'a>(
        &'a self,
        target_id: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Dispatch a synthetic keyboard input event to `target_id`.
    fn dispatch_key_event<'a>(
        &'a self,
        target_id: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Override viewport dimensions and device pixel ratio for `target_id`.
    fn set_viewport<'a>(
        &'a self,
        target_id: &'a str,
        width: u32,
        height: u32,
        dpr: f64,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Return the full accessibility tree for `target_id`.
    fn get_accessibility_tree<'a>(
        &'a self,
        target_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>>;
}
