//! CDP HTTP discovery and WebSocket JSON-RPC server.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use tungstenite::Message;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{Response as HttpResponse, StatusCode, header};

use crate::dispatch::dispatch_cdp_method;
use crate::protocol::{CdpBackend, CdpError, CdpRequest, CdpResponse, ERR_PARSE_ERROR, TargetInfo};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const PEEK_BUF_BYTES: usize = 8 * 1024;
const MAX_PEEK_RETRIES: usize = 200;
const PEEK_RETRY_DELAY: Duration = Duration::from_millis(5);

/// Configuration for [`CdpServer`].
#[derive(Debug, Clone)]
pub struct CdpServerConfig {
    /// Interface address to bind (defaults to `"127.0.0.1"`).
    pub host: String,
    /// TCP port to bind (defaults to `9222`; pass `0` to let the OS choose an ephemeral port).
    pub port: u16,
    /// Browser product/version advertised by `/json/version` (e.g. `"Thalora/0.2.0"`).
    pub browser_version: String,
}

impl Default for CdpServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 9222,
            browser_version: "Thalora/0.2.0".to_string(),
        }
    }
}

/// Handle to a running background [`CdpServer`] supporting clean shutdown.
pub struct CdpServerHandle {
    addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: JoinHandle<()>,
}

impl CdpServerHandle {
    /// Actual bound socket address (useful when binding port `0` in tests).
    pub fn bind_addr(&self) -> SocketAddr {
        self.addr
    }

    /// WebSocket debugger endpoint URL for the browser target.
    pub fn ws_browser_url(&self) -> String {
        format!("ws://{}/devtools/browser", self.addr)
    }

    /// Signal the accept loop to stop and wait for the server task to finish.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = (&mut self.join_handle).await;
    }
}

impl Drop for CdpServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Chrome DevTools Protocol HTTP discovery + WebSocket JSON-RPC server.
pub struct CdpServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    config: CdpServerConfig,
    backend: Arc<dyn CdpBackend>,
}

impl CdpServer {
    /// Bind the TCP listener according to `config`.
    pub async fn bind(
        config: CdpServerConfig,
        backend: Arc<dyn CdpBackend>,
    ) -> Result<Self, CdpError> {
        let listener = TcpListener::bind((config.host.as_str(), config.port)).await?;
        let local_addr = listener.local_addr()?;
        info!(addr = %local_addr, "CDP server bound");
        Ok(Self {
            listener,
            local_addr,
            config,
            backend,
        })
    }

    /// Return the actual bound [`SocketAddr`] (resolving ephemeral port `0`).
    pub fn bind_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Bind and spawn the server in one step, returning a [`CdpServerHandle`].
    pub async fn start(
        config: CdpServerConfig,
        backend: Arc<dyn CdpBackend>,
    ) -> Result<CdpServerHandle, CdpError> {
        Ok(Self::bind(config, backend).await?.spawn())
    }

    /// Spawn the accept loop onto the Tokio runtime and return a shutdown handle.
    pub fn spawn(self) -> CdpServerHandle {
        let addr = self.local_addr;
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let join_handle = tokio::spawn(async move {
            self.run_until(shutdown_rx).await;
        });
        CdpServerHandle {
            addr,
            shutdown_tx: Some(shutdown_tx),
            join_handle,
        }
    }

    /// Run the accept loop until `shutdown_rx` resolves.
    pub async fn run_until(self, mut shutdown_rx: oneshot::Receiver<()>) {
        let browser_version = Arc::new(self.config.browser_version);
        let local_addr = self.local_addr;

        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown_rx => {
                    debug!(addr = %local_addr, "CDP server received shutdown signal");
                    break;
                }
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok((stream, peer_addr)) => {
                            let backend = Arc::clone(&self.backend);
                            let version = Arc::clone(&browser_version);
                            tokio::spawn(async move {
                                debug!(peer = %peer_addr, "accepted CDP connection");
                                handle_connection(stream, backend, local_addr, version).await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "CDP server accept failed");
                        }
                    }
                }
            }
        }
    }
}

enum PeekOutcome {
    Closed,
    Http,
    WebSocket,
}

async fn handle_connection(
    stream: TcpStream,
    backend: Arc<dyn CdpBackend>,
    local_addr: SocketAddr,
    browser_version: Arc<String>,
) {
    match peek_connection_kind(&stream).await {
        Ok(PeekOutcome::Closed) => {}
        Ok(PeekOutcome::WebSocket) => {
            handle_websocket(stream, backend, local_addr).await;
        }
        Ok(PeekOutcome::Http) => {
            handle_http(stream, backend, local_addr, &browser_version).await;
        }
        Err(err) => {
            debug!(error = %err, "failed peeking incoming CDP connection");
        }
    }
}

async fn peek_connection_kind(stream: &TcpStream) -> std::io::Result<PeekOutcome> {
    let mut buf = [0u8; PEEK_BUF_BYTES];
    for _ in 0..MAX_PEEK_RETRIES {
        let n = stream.peek(&mut buf).await?;
        if n == 0 {
            return Ok(PeekOutcome::Closed);
        }
        if let Some(header_end) = find_header_end(&buf[..n]) {
            let header_text = String::from_utf8_lossy(&buf[..header_end]);
            if has_websocket_upgrade(&header_text) {
                return Ok(PeekOutcome::WebSocket);
            }
            return Ok(PeekOutcome::Http);
        }
        if n == buf.len() {
            let header_text = String::from_utf8_lossy(&buf[..n]);
            if has_websocket_upgrade(&header_text) {
                return Ok(PeekOutcome::WebSocket);
            }
            return Ok(PeekOutcome::Http);
        }
        tokio::time::sleep(PEEK_RETRY_DELAY).await;
    }

    let n = stream.peek(&mut buf).await?;
    if n == 0 {
        return Ok(PeekOutcome::Closed);
    }
    let header_text = String::from_utf8_lossy(&buf[..n]);
    if has_websocket_upgrade(&header_text) {
        Ok(PeekOutcome::WebSocket)
    } else {
        Ok(PeekOutcome::Http)
    }
}

fn has_websocket_upgrade(headers_text: &str) -> bool {
    for line in headers_text.split("\r\n").skip(1) {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("upgrade")
            && value
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("websocket"))
        {
            return true;
        }
    }
    false
}

async fn handle_websocket(stream: TcpStream, backend: Arc<dyn CdpBackend>, local_addr: SocketAddr) {
    let is_loopback = local_addr.ip().is_loopback();
    let server_port = local_addr.port();
    let captured_path: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let path_for_cb = Arc::clone(&captured_path);

    #[allow(clippy::result_large_err)]
    let handshake = tokio_tungstenite::accept_hdr_async(
        stream,
        move |req: &Request, response: Response| -> Result<Response, ErrorResponse> {
            let host = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok());
            let origin = req
                .headers()
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok());

            if let Err(reason) = validate_host_and_origin(is_loopback, server_port, host, origin) {
                warn!(host = ?host, origin = ?origin, reason, "rejected CDP WebSocket upgrade");
                return Err(ws_error_response(StatusCode::FORBIDDEN, reason));
            }

            let path = req.uri().path();
            let valid_path = path == "/devtools/browser"
                || path.starts_with("/devtools/browser/")
                || path
                    .strip_prefix("/devtools/page/")
                    .is_some_and(|id| !id.is_empty());

            if !valid_path {
                return Err(ws_error_response(StatusCode::NOT_FOUND, "Not Found"));
            }

            if let Ok(mut slot) = path_for_cb.lock() {
                *slot = Some(path.to_string());
            }

            Ok(response)
        },
    )
    .await;

    let mut ws_stream = match handshake {
        Ok(ws) => ws,
        Err(err) => {
            debug!(error = %err, "CDP WebSocket handshake did not complete");
            return;
        }
    };

    let path = captured_path
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
        .unwrap_or_default();

    let target_id = resolve_ws_target_id(&backend, &path).await;
    debug!(path = %path, target_id = %target_id, "CDP WebSocket session active");

    while let Some(frame_res) = ws_stream.next().await {
        match frame_res {
            Ok(Message::Text(text)) => {
                let response = match serde_json::from_str::<CdpRequest>(&text) {
                    Ok(req) => dispatch_cdp_method(&backend, &target_id, req).await,
                    Err(err) => CdpResponse::err(
                        0,
                        ERR_PARSE_ERROR,
                        format!("Invalid CDP JSON request: {err}"),
                        None,
                    ),
                };

                let payload = match serde_json::to_string(&response) {
                    Ok(s) => s,
                    Err(err) => {
                        warn!(error = %err, "failed serializing CDP response");
                        continue;
                    }
                };

                if let Err(err) = ws_stream.send(Message::Text(payload)).await {
                    debug!(error = %err, "failed sending CDP WebSocket response");
                    break;
                }
            }
            Ok(Message::Ping(data)) => {
                if ws_stream.send(Message::Pong(data)).await.is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) => {
                let _ = ws_stream.close(None).await;
                break;
            }
            Ok(_) => {}
            Err(err) => {
                debug!(error = %err, "CDP WebSocket stream error");
                break;
            }
        }
    }
}

async fn resolve_ws_target_id(backend: &Arc<dyn CdpBackend>, path: &str) -> String {
    if let Some(id) = path
        .strip_prefix("/devtools/page/")
        .filter(|id| !id.is_empty())
    {
        return id.to_string();
    }
    backend
        .list_targets()
        .await
        .into_iter()
        .next()
        .map(|t| t.target_id)
        .unwrap_or_else(|| "default".to_string())
}

fn ws_error_response(status: StatusCode, body: &str) -> ErrorResponse {
    HttpResponse::builder()
        .status(status)
        .body(Some(body.to_string()))
        .unwrap_or_else(|_| HttpResponse::new(Some(body.to_string())))
}

async fn handle_http(
    mut stream: TcpStream,
    backend: Arc<dyn CdpBackend>,
    local_addr: SocketAddr,
    browser_version: &str,
) {
    let raw = match read_http_headers(&mut stream).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(err) => {
            debug!(error = %err, "failed reading HTTP request");
            return;
        }
    };

    let Some(parsed) = parse_http_request(&raw) else {
        let resp = format_http_response(
            "400 Bad Request",
            "text/plain; charset=UTF-8",
            b"Bad Request",
        );
        let _ = stream.write_all(&resp).await;
        let _ = stream.shutdown().await;
        return;
    };

    let host = parsed.headers.get("host").map(String::as_str);
    let origin = parsed.headers.get("origin").map(String::as_str);

    if let Err(reason) = validate_host_and_origin(
        local_addr.ip().is_loopback(),
        local_addr.port(),
        host,
        origin,
    ) {
        warn!(host = ?host, origin = ?origin, reason, "rejected CDP HTTP request");
        let resp = format_http_response(
            "403 Forbidden",
            "text/plain; charset=UTF-8",
            reason.as_bytes(),
        );
        let _ = stream.write_all(&resp).await;
        let _ = stream.shutdown().await;
        return;
    }

    let response_bytes = route_http_request(&parsed, &backend, local_addr, browser_version).await;
    let _ = stream.write_all(&response_bytes).await;
    let _ = stream.shutdown().await;
}

async fn route_http_request(
    req: &ParsedHttpRequest,
    backend: &Arc<dyn CdpBackend>,
    local_addr: SocketAddr,
    browser_version: &str,
) -> Vec<u8> {
    let method = req.method.as_str();
    let path = req.path.as_str();

    match (method, path) {
        ("GET", "/json/version") => {
            let body = json!({
                "Browser": browser_version,
                "Protocol-Version": "1.3",
                "User-Agent": format!("Mozilla/5.0 (compatible; {browser_version})"),
                "V8-Version": "156.0.0",
                "WebKit-Version": "537.36",
                "webSocketDebuggerUrl": format!("ws://{local_addr}/devtools/browser")
            });
            json_response("200 OK", &body)
        }
        ("GET", "/json") | ("GET", "/json/list") => {
            let targets = backend.list_targets().await;
            let list: Vec<Value> = targets
                .iter()
                .map(|t| target_discovery_json(t, local_addr))
                .collect();
            json_response("200 OK", &Value::Array(list))
        }
        ("PUT", "/json/new") | ("GET", "/json/new") => {
            let url = req
                .query
                .as_deref()
                .filter(|q| !q.is_empty())
                .unwrap_or("about:blank");
            match backend.create_target(url).await {
                Ok(info) => json_response("200 OK", &target_discovery_json(&info, local_addr)),
                Err(err) => json_response("500 Internal Server Error", &json!({ "error": err })),
            }
        }
        ("GET", p) | ("PUT", p) if p.starts_with("/json/close/") => {
            let target_id = p.strip_prefix("/json/close/").unwrap_or("");
            if target_id.is_empty() {
                return format_http_response(
                    "404 Not Found",
                    "text/plain; charset=UTF-8",
                    b"Not Found",
                );
            }
            match backend.close_target(target_id).await {
                Ok(true) => format_http_response(
                    "200 OK",
                    "text/plain; charset=UTF-8",
                    b"Target is closing",
                ),
                Ok(false) => {
                    let msg = format!("No such target id: {target_id}");
                    format_http_response(
                        "404 Not Found",
                        "text/plain; charset=UTF-8",
                        msg.as_bytes(),
                    )
                }
                Err(err) => format_http_response(
                    "500 Internal Server Error",
                    "text/plain; charset=UTF-8",
                    err.as_bytes(),
                ),
            }
        }
        _ => format_http_response("404 Not Found", "text/plain; charset=UTF-8", b"Not Found"),
    }
}

fn target_discovery_json(target: &TargetInfo, local_addr: SocketAddr) -> Value {
    json!({
        "description": "",
        "devtoolsFrontendUrl": format!("/devtools/inspector.html?ws={local_addr}/devtools/page/{}", target.target_id),
        "id": target.target_id,
        "title": target.title,
        "type": target.target_type,
        "url": target.url,
        "webSocketDebuggerUrl": format!("ws://{local_addr}/devtools/page/{}", target.target_id)
    })
}

fn json_response(status: &str, body: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    format_http_response(status, "application/json; charset=UTF-8", &bytes)
}

fn format_http_response(status_line: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

async fn read_http_headers(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(buf));
        }
        buf.extend_from_slice(&tmp[..n]);
        if find_header_end(&buf).is_some() || buf.len() >= MAX_HEADER_BYTES {
            return Ok(Some(buf));
        }
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    query: Option<String>,
    headers: HashMap<String, String>,
}

fn parse_http_request(raw: &[u8]) -> Option<ParsedHttpRequest> {
    let header_end = find_header_end(raw).unwrap_or(raw.len());
    let text = std::str::from_utf8(&raw[..header_end]).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_ascii_uppercase();
    let target = parts.next()?;
    let _version = parts.next()?;

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (target.to_string(), None),
    };

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    Some(ParsedHttpRequest {
        method,
        path,
        query,
        headers,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

fn is_loopback_host(host: &str) -> bool {
    host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "[::1]"
}

fn parse_authority(authority: &str) -> Option<(&str, Option<u16>)> {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('[') {
        let close = trimmed.find(']')?;
        let host = &trimmed[..=close];
        let rest = &trimmed[close + 1..];
        if rest.is_empty() {
            return Some((host, None));
        }
        let port_str = rest.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }

    match trimmed.split_once(':') {
        Some((host, port_str)) => {
            if host.is_empty() {
                return None;
            }
            let port = port_str.parse::<u16>().ok()?;
            Some((host, Some(port)))
        }
        None => Some((trimmed, None)),
    }
}

fn validate_host_and_origin(
    is_loopback: bool,
    server_port: u16,
    host_header: Option<&str>,
    origin_header: Option<&str>,
) -> Result<(), &'static str> {
    if is_loopback {
        let Some(raw_host) = host_header else {
            return Err("Forbidden: missing Host header");
        };
        let Some((host, _port)) = parse_authority(raw_host) else {
            return Err("Forbidden: malformed Host header");
        };
        if !is_loopback_host(host) {
            return Err("Forbidden: DNS-rebinding Host rejected");
        }
    }

    if let Some(raw_origin) = origin_header {
        validate_origin(is_loopback, server_port, host_header, raw_origin)?;
    }

    Ok(())
}

fn validate_origin(
    is_loopback: bool,
    server_port: u16,
    host_header: Option<&str>,
    raw_origin: &str,
) -> Result<(), &'static str> {
    let trimmed = raw_origin.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else {
        return Err("Forbidden: cross-origin request rejected");
    };

    if rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return Err("Forbidden: malformed Origin header");
    }

    let Some((origin_host, origin_port)) = parse_authority(rest) else {
        return Err("Forbidden: malformed Origin header");
    };
    let effective_port = origin_port.unwrap_or(if is_https { 443 } else { 80 });

    if is_loopback {
        if is_https || !is_loopback_host(origin_host) || effective_port != server_port {
            return Err("Forbidden: cross-origin request rejected");
        }
        return Ok(());
    }

    let Some(raw_host) = host_header else {
        return Err("Forbidden: cross-origin request rejected");
    };
    let Some((req_host, req_port)) = parse_authority(raw_host) else {
        return Err("Forbidden: cross-origin request rejected");
    };
    let req_effective_port = req_port.unwrap_or(server_port);
    if is_https
        || !origin_host.eq_ignore_ascii_case(req_host)
        || effective_port != req_effective_port
    {
        return Err("Forbidden: cross-origin request rejected");
    }

    Ok(())
}
