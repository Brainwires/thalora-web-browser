//! CDP JSON-RPC method dispatcher across all supported DevTools domains.

use std::sync::Arc;

use base64::Engine as _;
use serde_json::{Value, json};
use tracing::debug;

use crate::protocol::{
    CdpBackend, CdpRequest, CdpResponse, ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_SERVER_ERROR,
};

/// Dispatch a single incoming [`CdpRequest`] to the appropriate [`CdpBackend`]
/// operation and format the resulting [`CdpResponse`].
///
/// Supported domains:
/// `Browser`, `Target`, `Page`, `DOM`, `Runtime`, `Network`, `Input`,
/// `Emulation`, `Accessibility`, and `Storage`.
pub async fn dispatch_cdp_method(
    backend: &Arc<dyn CdpBackend>,
    target_id: &str,
    req: CdpRequest,
) -> CdpResponse {
    let id = req.id;
    let session_id = req.session_id;
    let params = req.params;

    debug!(method = %req.method, target_id = %target_id, id, "dispatching CDP method");

    match req.method.as_str() {
        // ------------------------------------------------------------------
        // Lifecycle enable / disable no-ops across all supported domains
        // ------------------------------------------------------------------
        "Browser.enable"
        | "Browser.disable"
        | "Target.enable"
        | "Target.disable"
        | "Target.detachFromTarget"
        | "Target.setDiscoverTargets"
        | "Target.setAutoAttach"
        | "Target.activateTarget"
        | "Page.enable"
        | "Page.disable"
        | "Page.bringToFront"
        | "Page.setLifecycleEventsEnabled"
        | "Page.setBypassCSP"
        | "DOM.enable"
        | "DOM.disable"
        | "Runtime.enable"
        | "Runtime.disable"
        | "Runtime.runIfWaitingForDebugger"
        | "Runtime.releaseObject"
        | "Runtime.releaseObjectGroup"
        | "Network.enable"
        | "Network.disable"
        | "Network.setExtraHTTPHeaders"
        | "Network.setUserAgentOverride"
        | "Network.setCacheDisabled"
        | "Input.enable"
        | "Input.disable"
        | "Emulation.enable"
        | "Emulation.disable"
        | "Emulation.clearDeviceMetricsOverride"
        | "Emulation.setUserAgentOverride"
        | "Accessibility.enable"
        | "Accessibility.disable"
        | "Storage.enable"
        | "Storage.disable"
        | "Storage.clearCookies"
        | "Storage.clearDataForOrigin" => CdpResponse::ok(id, json!({}), session_id),

        // ------------------------------------------------------------------
        // Browser domain
        // ------------------------------------------------------------------
        "Browser.getVersion" => CdpResponse::ok(
            id,
            json!({
                "protocolVersion": "1.3",
                "product": "Thalora/0.2.0",
                "revision": "thalora",
                "userAgent": "Mozilla/5.0 (compatible; Thalora/0.2.0)",
                "jsVersion": "V8"
            }),
            session_id,
        ),
        "Browser.close" => CdpResponse::ok(id, json!({}), session_id),
        "Browser.getWindowForTarget" => CdpResponse::ok(
            id,
            json!({
                "windowId": 1,
                "bounds": {
                    "left": 0,
                    "top": 0,
                    "width": 1280,
                    "height": 720,
                    "windowState": "normal"
                }
            }),
            session_id,
        ),

        // ------------------------------------------------------------------
        // Target domain
        // ------------------------------------------------------------------
        "Target.getTargets" => {
            let targets = backend.list_targets().await;
            CdpResponse::ok(id, json!({ "targetInfos": targets }), session_id)
        }
        "Target.createTarget" => {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank");
            match backend.create_target(url).await {
                Ok(info) => CdpResponse::ok(id, json!({ "targetId": info.target_id }), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "Target.closeTarget" => {
            let Some(close_id) = required_str(&params, "targetId") else {
                return missing_param(id, "targetId", session_id);
            };
            match backend.close_target(close_id).await {
                Ok(success) => CdpResponse::ok(id, json!({ "success": success }), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "Target.attachToTarget" => {
            let new_session = format!("session-{}", uuid::Uuid::new_v4());
            CdpResponse::ok(id, json!({ "sessionId": new_session }), session_id)
        }
        "Target.getTargetInfo" => {
            let lookup_id = params
                .get("targetId")
                .and_then(Value::as_str)
                .unwrap_or(target_id);
            let targets = backend.list_targets().await;
            match targets.into_iter().find(|t| t.target_id == lookup_id) {
                Some(info) => CdpResponse::ok(id, json!({ "targetInfo": info }), session_id),
                None => CdpResponse::err(
                    id,
                    ERR_SERVER_ERROR,
                    format!("No target with given id: {lookup_id}"),
                    session_id,
                ),
            }
        }

        // ------------------------------------------------------------------
        // Page domain
        // ------------------------------------------------------------------
        "Page.navigate" => {
            let Some(url) = required_str(&params, "url") else {
                return missing_param(id, "url", session_id);
            };
            match backend.navigate(target_id, url).await {
                Ok(val) => CdpResponse::ok(id, val, session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "Page.reload" => match backend.reload(target_id).await {
            Ok(()) => CdpResponse::ok(id, json!({}), session_id),
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },
        "Page.captureScreenshot" => {
            let full_page = params
                .get("captureBeyondViewport")
                .and_then(Value::as_bool)
                .or_else(|| params.get("fullPage").and_then(Value::as_bool))
                .unwrap_or(false);
            match backend.capture_screenshot(target_id, full_page).await {
                Ok(bytes) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    CdpResponse::ok(id, json!({ "data": encoded }), session_id)
                }
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "Page.getFrameTree" => {
            let targets = backend.list_targets().await;
            let url = targets
                .into_iter()
                .find(|t| t.target_id == target_id)
                .map(|t| t.url)
                .unwrap_or_else(|| "about:blank".to_string());
            CdpResponse::ok(
                id,
                json!({
                    "frameTree": {
                        "frame": {
                            "id": target_id,
                            "loaderId": target_id,
                            "url": url,
                            "securityOrigin": "",
                            "mimeType": "text/html"
                        }
                    }
                }),
                session_id,
            )
        }
        "Page.addScriptToEvaluateOnNewDocument" => CdpResponse::ok(
            id,
            json!({ "identifier": uuid::Uuid::new_v4().to_string() }),
            session_id,
        ),

        // ------------------------------------------------------------------
        // DOM domain
        // ------------------------------------------------------------------
        "DOM.getDocument" => match backend.get_document_html(target_id).await {
            Ok(html) => {
                let targets = backend.list_targets().await;
                let doc_url = targets
                    .into_iter()
                    .find(|t| t.target_id == target_id)
                    .map(|t| t.url)
                    .unwrap_or_else(|| "about:blank".to_string());
                CdpResponse::ok(
                    id,
                    json!({
                        "root": {
                            "nodeId": 1,
                            "backendNodeId": 1,
                            "nodeType": 9,
                            "nodeName": "#document",
                            "localName": "",
                            "nodeValue": "",
                            "childNodeCount": 1,
                            "documentURL": doc_url,
                            "outerHTML": html
                        }
                    }),
                    session_id,
                )
            }
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },
        "DOM.getOuterHTML" => match backend.get_document_html(target_id).await {
            Ok(html) => CdpResponse::ok(id, json!({ "outerHTML": html }), session_id),
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },
        "DOM.querySelector" => {
            let Some(selector) = required_str(&params, "selector") else {
                return missing_param(id, "selector", session_id);
            };
            match backend.query_selector(target_id, selector).await {
                Ok(node_id) => {
                    CdpResponse::ok(id, json!({ "nodeId": node_id.unwrap_or(0) }), session_id)
                }
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "DOM.querySelectorAll" => {
            let Some(selector) = required_str(&params, "selector") else {
                return missing_param(id, "selector", session_id);
            };
            match backend.query_selector_all(target_id, selector).await {
                Ok(node_ids) => CdpResponse::ok(id, json!({ "nodeIds": node_ids }), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }

        // ------------------------------------------------------------------
        // Runtime domain
        // ------------------------------------------------------------------
        "Runtime.evaluate" => {
            let Some(expression) = required_str(&params, "expression") else {
                return missing_param(id, "expression", session_id);
            };
            match backend.evaluate(target_id, expression).await {
                Ok(val) => CdpResponse::ok(id, format_runtime_evaluate_result(val), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }

        // ------------------------------------------------------------------
        // Network domain
        // ------------------------------------------------------------------
        "Network.setBlockedURLs" => {
            let Some(urls) = extract_blocked_urls(&params) else {
                return missing_param(id, "urls", session_id);
            };
            match backend.set_blocked_urls(target_id, urls).await {
                Ok(()) => CdpResponse::ok(id, json!({}), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "Network.getResponseBody" => {
            let Some(request_id) = required_str(&params, "requestId") else {
                return missing_param(id, "requestId", session_id);
            };
            match backend.get_response_body(target_id, request_id).await {
                Ok(body) => CdpResponse::ok(
                    id,
                    json!({ "body": body, "base64Encoded": false }),
                    session_id,
                ),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }
        "Network.getCookies" | "Network.getAllCookies" => {
            match backend.get_cookies(target_id).await {
                Ok(cookies) => CdpResponse::ok(id, json!({ "cookies": cookies }), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }

        // ------------------------------------------------------------------
        // Input domain
        // ------------------------------------------------------------------
        "Input.dispatchMouseEvent" => match backend.dispatch_mouse_event(target_id, params).await {
            Ok(()) => CdpResponse::ok(id, json!({}), session_id),
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },
        "Input.dispatchKeyEvent" => match backend.dispatch_key_event(target_id, params).await {
            Ok(()) => CdpResponse::ok(id, json!({}), session_id),
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },
        "Input.insertText" => {
            let Some(text) = required_str(&params, "text") else {
                return missing_param(id, "text", session_id);
            };
            let key_params = json!({ "type": "char", "text": text });
            match backend.dispatch_key_event(target_id, key_params).await {
                Ok(()) => CdpResponse::ok(id, json!({}), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }

        // ------------------------------------------------------------------
        // Emulation domain
        // ------------------------------------------------------------------
        "Emulation.setDeviceMetricsOverride" => {
            let Some(width) = params
                .get("width")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return missing_param(id, "width", session_id);
            };
            let Some(height) = params
                .get("height")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return missing_param(id, "height", session_id);
            };
            let dpr = params
                .get("deviceScaleFactor")
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            match backend.set_viewport(target_id, width, height, dpr).await {
                Ok(()) => CdpResponse::ok(id, json!({}), session_id),
                Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
            }
        }

        // ------------------------------------------------------------------
        // Accessibility domain
        // ------------------------------------------------------------------
        "Accessibility.getFullAXTree" => match backend.get_accessibility_tree(target_id).await {
            Ok(val) => {
                let result = match val {
                    Value::Object(ref map) if map.contains_key("nodes") => val,
                    Value::Array(nodes) => json!({ "nodes": nodes }),
                    other => json!({ "nodes": [other] }),
                };
                CdpResponse::ok(id, result, session_id)
            }
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },

        // ------------------------------------------------------------------
        // Storage domain
        // ------------------------------------------------------------------
        "Storage.getCookies" => match backend.get_cookies(target_id).await {
            Ok(cookies) => CdpResponse::ok(id, json!({ "cookies": cookies }), session_id),
            Err(err) => CdpResponse::err(id, ERR_SERVER_ERROR, err, session_id),
        },

        // ------------------------------------------------------------------
        // Unknown method
        // ------------------------------------------------------------------
        other => CdpResponse::err(
            id,
            ERR_METHOD_NOT_FOUND,
            format!("'{other}' wasn't found"),
            session_id,
        ),
    }
}

fn required_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn missing_param(id: u64, name: &str, session_id: Option<String>) -> CdpResponse {
    CdpResponse::err(
        id,
        ERR_INVALID_PARAMS,
        format!("Missing or invalid required parameter '{name}'"),
        session_id,
    )
}

fn extract_blocked_urls(params: &Value) -> Option<Vec<String>> {
    if let Some(arr) = params.get("urls").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            out.push(item.as_str()?.to_string());
        }
        return Some(out);
    }

    if let Some(arr) = params.get("urlPatterns").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let pattern = item
                .as_str()
                .or_else(|| item.get("urlPattern").and_then(Value::as_str))?;
            out.push(pattern.to_string());
        }
        return Some(out);
    }

    None
}

fn format_runtime_evaluate_result(val: Value) -> Value {
    if let Value::Object(ref map) = val {
        if map.contains_key("result") {
            return val;
        }
        let has_cdp_type = map.get("type").and_then(Value::as_str).is_some_and(|t| {
            matches!(
                t,
                "undefined"
                    | "object"
                    | "boolean"
                    | "number"
                    | "string"
                    | "symbol"
                    | "bigint"
                    | "function"
            )
        });
        let has_value_field = map.contains_key("value")
            || map.contains_key("description")
            || map.contains_key("objectId");
        if has_cdp_type && has_value_field {
            return json!({ "result": val });
        }
    }

    let remote_object = match val {
        Value::Null => json!({
            "type": "object",
            "subtype": "null",
            "value": null
        }),
        Value::Bool(b) => json!({
            "type": "boolean",
            "value": b
        }),
        Value::Number(n) => {
            let desc = n.to_string();
            json!({
                "type": "number",
                "value": n,
                "description": desc
            })
        }
        Value::String(s) => json!({
            "type": "string",
            "value": s
        }),
        Value::Array(_) => json!({
            "type": "object",
            "subtype": "array",
            "value": val
        }),
        Value::Object(_) => json!({
            "type": "object",
            "value": val
        }),
    };

    json!({ "result": remote_object })
}
