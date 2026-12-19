//! Chrome DevTools Protocol (CDP) HTTP discovery and WebSocket JSON-RPC server
//! for Playwright, Puppeteer, and Chrome DevTools compatibility.

pub mod dispatch;
pub mod protocol;
pub mod server;

pub use dispatch::dispatch_cdp_method;
pub use protocol::{
    BoxFuture, CdpBackend, CdpError, CdpErrorObject, CdpEvent, CdpRequest, CdpResponse,
    ERR_INTERNAL_ERROR, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND,
    ERR_PARSE_ERROR, ERR_SERVER_ERROR, TargetInfo,
};
pub use server::{CdpServer, CdpServerConfig, CdpServerHandle};

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    use base64::Engine as _;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tungstenite::client::IntoClientRequest as _;
    use tungstenite::http::{HeaderValue, StatusCode, header};

    use super::*;

    struct MockState {
        targets: Vec<TargetInfo>,
        blocked_urls: Vec<String>,
        mouse_events: Vec<Value>,
        key_events: Vec<Value>,
        viewport: Option<(u32, u32, f64)>,
        reloads: usize,
        next_target_num: usize,
    }

    struct MockCdpBackend {
        state: Mutex<MockState>,
    }

    impl MockCdpBackend {
        fn new() -> Self {
            Self {
                state: Mutex::new(MockState {
                    targets: vec![TargetInfo {
                        target_id: "target-1".to_string(),
                        target_type: "page".to_string(),
                        title: "Initial Page".to_string(),
                        url: "about:blank".to_string(),
                        attached: false,
                    }],
                    blocked_urls: Vec::new(),
                    mouse_events: Vec::new(),
                    key_events: Vec::new(),
                    viewport: None,
                    reloads: 0,
                    next_target_num: 2,
                }),
            }
        }
    }

    impl CdpBackend for MockCdpBackend {
        fn list_targets(&self) -> BoxFuture<'_, Vec<TargetInfo>> {
            let targets = self.state.lock().expect("lock").targets.clone();
            Box::pin(async move { targets })
        }

        fn create_target<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<TargetInfo, String>> {
            let url = url.to_string();
            let info = {
                let mut guard = self.state.lock().expect("lock");
                let id = format!("target-{}", guard.next_target_num);
                guard.next_target_num += 1;
                let info = TargetInfo {
                    target_id: id,
                    target_type: "page".to_string(),
                    title: String::new(),
                    url,
                    attached: false,
                };
                guard.targets.push(info.clone());
                info
            };
            Box::pin(async move { Ok(info) })
        }

        fn close_target<'a>(&'a self, target_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            let removed = {
                let mut guard = self.state.lock().expect("lock");
                let before = guard.targets.len();
                guard.targets.retain(|t| t.target_id != target_id);
                guard.targets.len() < before
            };
            Box::pin(async move { Ok(removed) })
        }

        fn navigate<'a>(
            &'a self,
            target_id: &'a str,
            url: &'a str,
        ) -> BoxFuture<'a, Result<Value, String>> {
            let target_id = target_id.to_string();
            let url = url.to_string();
            {
                let mut guard = self.state.lock().expect("lock");
                if let Some(target) = guard.targets.iter_mut().find(|t| t.target_id == target_id) {
                    target.url = url.clone();
                    target.title = format!("Title for {url}");
                }
            }
            Box::pin(async move {
                Ok(json!({
                    "frameId": target_id,
                    "loaderId": "loader-1"
                }))
            })
        }

        fn reload<'a>(&'a self, _target_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
            self.state.lock().expect("lock").reloads += 1;
            Box::pin(async { Ok(()) })
        }

        fn capture_screenshot<'a>(
            &'a self,
            _target_id: &'a str,
            full_page: bool,
        ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
            let bytes = if full_page {
                b"\x89PNG\r\n\x1a\nFULL".to_vec()
            } else {
                b"\x89PNG\r\n\x1a\nVIEW".to_vec()
            };
            Box::pin(async move { Ok(bytes) })
        }

        fn get_document_html<'a>(
            &'a self,
            _target_id: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async {
                Ok(
                    "<!doctype html><html><body><h1 id=\"title\">Hello CDP</h1></body></html>"
                        .to_string(),
                )
            })
        }

        fn query_selector<'a>(
            &'a self,
            _target_id: &'a str,
            selector: &'a str,
        ) -> BoxFuture<'a, Result<Option<u64>, String>> {
            let result = if selector == "#title" { Some(42) } else { None };
            Box::pin(async move { Ok(result) })
        }

        fn query_selector_all<'a>(
            &'a self,
            _target_id: &'a str,
            selector: &'a str,
        ) -> BoxFuture<'a, Result<Vec<u64>, String>> {
            let result = if selector == "h1" {
                vec![42, 43]
            } else {
                Vec::new()
            };
            Box::pin(async move { Ok(result) })
        }

        fn evaluate<'a>(
            &'a self,
            _target_id: &'a str,
            expression: &'a str,
        ) -> BoxFuture<'a, Result<Value, String>> {
            let value = match expression {
                "1 + 1" => json!(2),
                "document.title" => json!("Hello CDP"),
                other => json!(other),
            };
            Box::pin(async move { Ok(value) })
        }

        fn set_blocked_urls<'a>(
            &'a self,
            _target_id: &'a str,
            urls: Vec<String>,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.state.lock().expect("lock").blocked_urls = urls;
            Box::pin(async { Ok(()) })
        }

        fn get_response_body<'a>(
            &'a self,
            _target_id: &'a str,
            request_id: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            let body = format!("body-for-{request_id}");
            Box::pin(async move { Ok(body) })
        }

        fn get_cookies<'a>(
            &'a self,
            _target_id: &'a str,
        ) -> BoxFuture<'a, Result<Vec<Value>, String>> {
            Box::pin(async {
                Ok(vec![json!({
                    "name": "session",
                    "value": "abc123",
                    "domain": "example.com"
                })])
            })
        }

        fn dispatch_mouse_event<'a>(
            &'a self,
            _target_id: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.state.lock().expect("lock").mouse_events.push(params);
            Box::pin(async { Ok(()) })
        }

        fn dispatch_key_event<'a>(
            &'a self,
            _target_id: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.state.lock().expect("lock").key_events.push(params);
            Box::pin(async { Ok(()) })
        }

        fn set_viewport<'a>(
            &'a self,
            _target_id: &'a str,
            width: u32,
            height: u32,
            dpr: f64,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.state.lock().expect("lock").viewport = Some((width, height, dpr));
            Box::pin(async { Ok(()) })
        }

        fn get_accessibility_tree<'a>(
            &'a self,
            _target_id: &'a str,
        ) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(async {
                Ok(json!({
                    "nodes": [
                        {
                            "nodeId": "1",
                            "role": { "type": "role", "value": "RootWebArea" },
                            "name": { "type": "computedString", "value": "Hello CDP" }
                        }
                    ]
                }))
            })
        }
    }

    async fn start_test_server() -> (Arc<MockCdpBackend>, CdpServerHandle) {
        let backend = Arc::new(MockCdpBackend::new());
        let dyn_backend: Arc<dyn CdpBackend> = backend.clone();
        let config = CdpServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            browser_version: "Thalora/0.2.0-test".to_string(),
        };
        let handle = CdpServer::start(config, dyn_backend)
            .await
            .expect("bind test CDP server");
        (backend, handle)
    }

    async fn send_raw_http(addr: SocketAddr, raw_request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).await.expect("tcp connect");
        stream
            .write_all(raw_request.as_bytes())
            .await
            .expect("write http request");
        let mut buf = Vec::new();
        stream
            .read_to_end(&mut buf)
            .await
            .expect("read http response");
        let text = String::from_utf8_lossy(&buf).into_owned();
        let (head, body) = text
            .split_once("\r\n\r\n")
            .expect("valid HTTP response with header separator");
        let status_line = head.lines().next().expect("status line");
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .expect("status code")
            .parse::<u16>()
            .expect("numeric status code");
        (status_code, body.to_string())
    }

    async fn ws_call<S>(
        ws: &mut tokio_tungstenite::WebSocketStream<S>,
        id: u64,
        method: &str,
        params: Value,
    ) -> CdpResponse
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let req = CdpRequest {
            id,
            method: method.to_string(),
            params,
            session_id: None,
        };
        let payload = serde_json::to_string(&req).expect("serialize CdpRequest");
        ws.send(tungstenite::Message::Text(payload))
            .await
            .expect("send ws text");
        let msg = ws
            .next()
            .await
            .expect("ws stream remained open")
            .expect("ws frame ok");
        let text = match msg {
            tungstenite::Message::Text(t) => t,
            other => panic!("expected text frame, got {other:?}"),
        };
        serde_json::from_str::<CdpResponse>(&text).expect("parse CdpResponse")
    }

    #[tokio::test]
    async fn test_http_discovery_version_and_list() {
        let (_backend, handle) = start_test_server().await;
        let addr = handle.bind_addr();

        // GET /json/version
        let (status, body) = send_raw_http(
            addr,
            &format!("GET /json/version HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 200);
        let version: Value = serde_json::from_str(&body).expect("version json");
        assert_eq!(version["Browser"], "Thalora/0.2.0-test");
        assert_eq!(version["Protocol-Version"], "1.3");
        assert!(version["User-Agent"].as_str().is_some());
        assert_eq!(
            version["webSocketDebuggerUrl"],
            format!("ws://{addr}/devtools/browser")
        );

        // GET /json/list
        let (status, body) = send_raw_http(
            addr,
            &format!("GET /json/list HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 200);
        let targets: Vec<Value> = serde_json::from_str(&body).expect("list json");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0]["id"], "target-1");
        assert_eq!(targets[0]["type"], "page");
        assert_eq!(targets[0]["title"], "Initial Page");
        assert_eq!(targets[0]["url"], "about:blank");
        assert_eq!(
            targets[0]["webSocketDebuggerUrl"],
            format!("ws://{addr}/devtools/page/target-1")
        );

        // PUT /json/new?https://example.org
        let (status, body) = send_raw_http(
            addr,
            &format!(
                "PUT /json/new?https://example.org HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let created: Value = serde_json::from_str(&body).expect("created target json");
        let new_id = created["id"].as_str().expect("created id").to_string();
        assert_eq!(created["url"], "https://example.org");

        // GET /json/close/{id}
        let (status, body) = send_raw_http(
            addr,
            &format!(
                "GET /json/close/{new_id} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body, "Target is closing");

        // Unknown route -> 404
        let (status, _) = send_raw_http(
            addr,
            &format!("GET /does-not-exist HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(status, 404);

        handle.shutdown().await;
    }

    #[tokio::test]
    async fn test_websocket_cdp_session_end_to_end() {
        let (backend, handle) = start_test_server().await;
        let addr = handle.bind_addr();

        let ws_url = format!("ws://{addr}/devtools/page/target-1");
        let (mut ws, _resp) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect CDP WebSocket");

        // Target.getTargets
        let resp = ws_call(&mut ws, 1, "Target.getTargets", json!({})).await;
        assert_eq!(resp.id, 1);
        assert!(resp.error.is_none());
        let infos = resp.result.expect("result")["targetInfos"]
            .as_array()
            .expect("targetInfos array")
            .clone();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0]["targetId"], "target-1");

        // Page.enable
        let resp = ws_call(&mut ws, 2, "Page.enable", json!({})).await;
        assert_eq!(resp.result, Some(json!({})));

        // Page.navigate
        let resp = ws_call(
            &mut ws,
            3,
            "Page.navigate",
            json!({ "url": "https://example.com" }),
        )
        .await;
        assert!(resp.error.is_none());
        assert_eq!(resp.result.expect("navigate result")["frameId"], "target-1");

        // Runtime.evaluate
        let resp = ws_call(
            &mut ws,
            4,
            "Runtime.evaluate",
            json!({ "expression": "1 + 1" }),
        )
        .await;
        assert!(resp.error.is_none());
        let eval_res = resp.result.expect("evaluate result");
        assert_eq!(eval_res["result"]["type"], "number");
        assert_eq!(eval_res["result"]["value"], 2);

        // DOM.getDocument
        let resp = ws_call(&mut ws, 5, "DOM.getDocument", json!({})).await;
        assert!(resp.error.is_none());
        let doc = resp.result.expect("document result");
        assert_eq!(doc["root"]["nodeName"], "#document");
        assert!(
            doc["root"]["outerHTML"]
                .as_str()
                .expect("outerHTML")
                .contains("Hello CDP")
        );

        // DOM.querySelector & DOM.querySelectorAll
        let resp = ws_call(
            &mut ws,
            6,
            "DOM.querySelector",
            json!({ "nodeId": 1, "selector": "#title" }),
        )
        .await;
        assert_eq!(resp.result.expect("qs")["nodeId"], 42);

        let resp = ws_call(
            &mut ws,
            7,
            "DOM.querySelectorAll",
            json!({ "nodeId": 1, "selector": "h1" }),
        )
        .await;
        assert_eq!(resp.result.expect("qsa")["nodeIds"], json!([42, 43]));

        // Page.captureScreenshot
        let resp = ws_call(
            &mut ws,
            8,
            "Page.captureScreenshot",
            json!({ "captureBeyondViewport": true }),
        )
        .await;
        assert!(resp.error.is_none());
        let encoded = resp.result.expect("screenshot result")["data"]
            .as_str()
            .expect("base64 string")
            .to_string();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&encoded)
            .expect("valid base64");
        assert_eq!(decoded, b"\x89PNG\r\n\x1a\nFULL");

        // Network.setBlockedURLs
        let resp = ws_call(
            &mut ws,
            9,
            "Network.setBlockedURLs",
            json!({ "urls": ["*.ads.example/*", "*tracker.js"] }),
        )
        .await;
        assert_eq!(resp.result, Some(json!({})));
        assert_eq!(
            backend.state.lock().expect("lock").blocked_urls,
            vec!["*.ads.example/*".to_string(), "*tracker.js".to_string()]
        );

        // Accessibility.getFullAXTree
        let resp = ws_call(&mut ws, 10, "Accessibility.getFullAXTree", json!({})).await;
        assert!(resp.error.is_none());
        let ax = resp.result.expect("ax tree");
        assert_eq!(ax["nodes"][0]["role"]["value"], "RootWebArea");

        // Input, Emulation, Storage, Network.getResponseBody
        let resp = ws_call(
            &mut ws,
            11,
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 1440, "height": 900, "deviceScaleFactor": 2.0, "mobile": false }),
        )
        .await;
        assert_eq!(resp.result, Some(json!({})));
        let vp = backend
            .state
            .lock()
            .expect("lock")
            .viewport
            .expect("viewport set");
        assert_eq!((vp.0, vp.1), (1440, 900));
        assert!((vp.2 - 2.0).abs() < f64::EPSILON);

        let resp = ws_call(
            &mut ws,
            12,
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": 10, "y": 20 }),
        )
        .await;
        assert_eq!(resp.result, Some(json!({})));
        assert_eq!(backend.state.lock().expect("lock").mouse_events.len(), 1);

        let resp = ws_call(
            &mut ws,
            13,
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": "Enter" }),
        )
        .await;
        assert_eq!(resp.result, Some(json!({})));
        assert_eq!(backend.state.lock().expect("lock").key_events.len(), 1);

        let resp = ws_call(&mut ws, 14, "Storage.getCookies", json!({})).await;
        assert_eq!(
            resp.result.expect("cookies")["cookies"][0]["name"],
            "session"
        );

        let resp = ws_call(
            &mut ws,
            15,
            "Network.getResponseBody",
            json!({ "requestId": "req-99" }),
        )
        .await;
        assert_eq!(resp.result.expect("body")["body"], "body-for-req-99");

        // Page.reload
        let resp = ws_call(&mut ws, 17, "Page.reload", json!({})).await;
        assert_eq!(resp.result, Some(json!({})));
        assert_eq!(backend.state.lock().expect("lock").reloads, 1);

        // Unknown method -> -32601
        let resp = ws_call(&mut ws, 16, "NoSuchDomain.unknownMethod", json!({})).await;
        assert!(resp.result.is_none());
        let err = resp.error.expect("expected error object");
        assert_eq!(err.code, ERR_METHOD_NOT_FOUND);

        let _ = ws.close(None).await;
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn test_security_dns_rebinding_and_cross_origin_rejected() {
        let (_backend, handle) = start_test_server().await;
        let addr = handle.bind_addr();

        // HTTP: DNS-rebinding Host: evil.com -> 403
        let (status, _) = send_raw_http(
            addr,
            "GET /json/version HTTP/1.1\r\nHost: evil.com\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(status, 403);

        // HTTP: Cross-origin Origin: https://evil.com -> 403
        let (status, _) = send_raw_http(
            addr,
            &format!(
                "GET /json/version HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.com\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 403);

        // HTTP: Valid Host: localhost:<port> and same-origin Origin -> 200
        let (status, _) = send_raw_http(
            addr,
            &format!(
                "GET /json/version HTTP/1.1\r\nHost: localhost:{}\r\nOrigin: http://127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                addr.port(),
                addr.port()
            ),
        )
        .await;
        assert_eq!(status, 200);

        let ws_url = format!("ws://{addr}/devtools/browser");

        // WebSocket: DNS-rebinding Host: evil.com -> 403
        let mut bad_host_req = ws_url
            .as_str()
            .into_client_request()
            .expect("ws client request");
        bad_host_req
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("evil.com"));
        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let err = tokio_tungstenite::client_async(bad_host_req, tcp)
            .await
            .expect_err("WS DNS-rebinding must be rejected");
        match err {
            tungstenite::Error::Http(resp) => assert_eq!(resp.status(), StatusCode::FORBIDDEN),
            other => panic!("expected HTTP 403 for bad Host, got {other:?}"),
        }

        // WebSocket: Cross-origin Origin: https://evil.com -> 403
        let mut bad_origin_req = ws_url
            .as_str()
            .into_client_request()
            .expect("ws client request");
        bad_origin_req
            .headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("https://evil.com"));
        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let err = tokio_tungstenite::client_async(bad_origin_req, tcp)
            .await
            .expect_err("WS cross-origin must be rejected");
        match err {
            tungstenite::Error::Http(resp) => assert_eq!(resp.status(), StatusCode::FORBIDDEN),
            other => panic!("expected HTTP 403 for bad Origin, got {other:?}"),
        }

        // WebSocket: Valid Host + same-origin loopback Origin -> succeeds
        let mut ok_req = ws_url
            .as_str()
            .into_client_request()
            .expect("ws client request");
        let same_origin = format!("http://127.0.0.1:{}", addr.port());
        ok_req.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_str(&same_origin).expect("valid header value"),
        );
        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let (mut ws, _resp) = tokio_tungstenite::client_async(ok_req, tcp)
            .await
            .expect("same-origin WS handshake should succeed");
        let resp = ws_call(&mut ws, 1, "Browser.getVersion", json!({})).await;
        assert!(resp.error.is_none());
        let _ = ws.close(None).await;

        handle.shutdown().await;
    }
}
