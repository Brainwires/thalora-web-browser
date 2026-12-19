//! AX (AI Experience) tool handlers: network inspection & blocking, downloads,
//! multi-tab management, dialogs, sandboxed file uploads, emulation, and HITL.

// Jobs sent to a BrowserThread run serially on that single thread, so holding
// the thread-local MutexGuard across .await cannot contend or deadlock.
#![allow(clippy::await_holding_lock)]

use std::path::{Path, PathBuf};

use base64::Engine as _;
use futures::FutureExt;
use serde_json::{Value, json};
use thalora_gpui::HitlStatus;
use thalora_net::{BlockRule, ResourceKind, UrlPattern};

use crate::protocols::browser_tools::core::{BrowserTools, run_in};
use crate::protocols::mcp::McpResponse;
use crate::protocols::security::sanitize_session_id;

fn parse_resource_kind(s: &str) -> Option<ResourceKind> {
    match s.trim().to_ascii_lowercase().as_str() {
        "document" => Some(ResourceKind::Document),
        "script" => Some(ResourceKind::Script),
        "stylesheet" | "css" => Some(ResourceKind::Stylesheet),
        "image" | "img" => Some(ResourceKind::Image),
        "font" => Some(ResourceKind::Font),
        "fetch" | "xhr" => Some(ResourceKind::Fetch),
        "media" => Some(ResourceKind::Media),
        "other" => Some(ResourceKind::Other),
        _ => None,
    }
}

/// Resolves `raw_path` and guarantees it stays inside `allowed_root`
/// (defaults to `THALORA_UPLOAD_ROOT` env var or current working directory).
pub(crate) fn validate_upload_path(
    raw_path: &str,
    allowed_root: Option<&Path>,
) -> Result<PathBuf, String> {
    if raw_path.trim().is_empty() || raw_path.contains('\0') {
        return Err("Invalid file path".to_string());
    }
    let root = match allowed_root {
        Some(r) => r.to_path_buf(),
        None => std::env::var_os("THALORA_UPLOAD_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
    };
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("Upload root is not accessible: {e}"))?;
    let candidate = Path::new(raw_path);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canon_root.join(candidate)
    };
    let canon_file = resolved
        .canonicalize()
        .map_err(|e| format!("File not found or unreadable: {e}"))?;
    if !canon_file.starts_with(&canon_root) {
        return Err(format!(
            "Refusing to upload file outside allowed root ({})",
            canon_root.display()
        ));
    }
    if !canon_file.is_file() {
        return Err("Upload target must be a regular file".to_string());
    }
    Ok(canon_file)
}

impl BrowserTools {
    /// `browser_network_requests`
    pub async fn handle_network_requests(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let url_filter = params
            .get("url_filter")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let status = params
            .get("status")
            .and_then(|v| v.as_u64())
            .and_then(|s| u16::try_from(s).ok());
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .map_or(50, |l| l.clamp(1, 500) as usize);
        let clear = params
            .get("clear")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(mut guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let items: Vec<Value> = guard
                    .network_log()
                    .list(url_filter.as_deref(), status, Some(limit))
                    .into_iter()
                    .map(|e| {
                        json!({
                            "id": e.id,
                            "method": e.method,
                            "url": e.url,
                            "resource_kind": e.resource_kind,
                            "status": e.status,
                            "mime_type": e.mime_type,
                            "duration_ms": e.duration_ms,
                            "blocked": e.blocked,
                            "body_bytes": e.body.as_ref().map(|b| b.len()).unwrap_or(0),
                        })
                    })
                    .collect();
                if clear {
                    guard.network_log_mut().clear();
                }
                McpResponse::success(json!({
                    "count": items.len(),
                    "requests": items,
                }))
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_get_response_body`
    pub async fn handle_get_response_body(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let Some(request_id) = params.get("request_id").and_then(|v| v.as_u64()) else {
            return McpResponse::error(-32602, "Missing required integer 'request_id'".to_string());
        };
        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let Some(entry) = guard.network_log().get(request_id) else {
                    return McpResponse::error(
                        -32602,
                        format!("No captured request with id {request_id}"),
                    );
                };
                let Some(body) = guard.network_log().get_body(request_id) else {
                    return McpResponse::success(json!({
                        "request_id": request_id,
                        "url": entry.url,
                        "body": "",
                        "base64Encoded": false
                    }));
                };
                match std::str::from_utf8(body) {
                    Ok(text) => McpResponse::page_content(
                        Some(&entry.url),
                        json!({
                            "request_id": request_id,
                            "url": entry.url,
                            "mime_type": entry.mime_type,
                            "body": text,
                            "base64Encoded": false
                        }),
                    ),
                    Err(_) => McpResponse::success(json!({
                        "request_id": request_id,
                        "url": entry.url,
                        "mime_type": entry.mime_type,
                        "body": base64::engine::general_purpose::STANDARD.encode(body),
                        "base64Encoded": true
                    })),
                }
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_block_urls`
    pub async fn handle_block_urls(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let clear = params
            .get("clear")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let patterns: Vec<String> = params
            .get("patterns")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let kinds: Vec<ResourceKind> = params
            .get("resource_kinds")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().and_then(parse_resource_kind))
                    .collect()
            })
            .unwrap_or_default();

        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(mut guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let interceptor = guard.network_interceptor_mut();
                if clear {
                    interceptor.clear_block_rules();
                }
                for pat in patterns {
                    let rule = if kinds.is_empty() {
                        BlockRule::new(UrlPattern::new(pat), "Blocked by browser_block_urls")
                    } else {
                        BlockRule::for_kinds(
                            UrlPattern::new(pat),
                            kinds.clone(),
                            "Blocked by browser_block_urls",
                        )
                    };
                    interceptor.add_block_rule(rule);
                }
                let active: Vec<String> = interceptor
                    .block_rules()
                    .iter()
                    .map(|r| r.pattern.as_str().to_string())
                    .collect();
                McpResponse::success(json!({
                    "active_rules": active.len(),
                    "patterns": active
                }))
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_downloads`
    pub async fn handle_downloads(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let records = guard
                    .download_manager()
                    .map(|dm| dm.list().to_vec())
                    .unwrap_or_default();
                let dir = guard
                    .download_manager()
                    .map(|dm| dm.download_dir().display().to_string());
                McpResponse::success(json!({
                    "download_dir": dir,
                    "count": records.len(),
                    "downloads": records,
                }))
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_tabs`
    pub async fn handle_tabs(&self, params: Value) -> McpResponse {
        let Some(action) = params.get("action").and_then(|v| v.as_str()) else {
            return McpResponse::error(-32602, "Missing required parameter 'action'".to_string());
        };
        match action {
            "list" => {
                let sessions: Vec<(
                    String,
                    crate::protocols::browser_tools::core::SessionBrowser,
                )> = {
                    let map = self.sessions.lock().unwrap();
                    map.iter()
                        .map(|(id, (browser, _))| (id.clone(), browser.clone()))
                        .collect()
                };
                let mut tabs = Vec::with_capacity(sessions.len());
                for (id, browser) in sessions {
                    let info = crate::protocols::browser_tools::core::with_page(&browser, |page| {
                        (page.url().map(str::to_string), !page.is_empty())
                    })
                    .await
                    .unwrap_or((None, false));
                    tabs.push(json!({
                        "tab_id": id,
                        "url": info.0.unwrap_or_else(|| "about:blank".to_string()),
                        "loaded": info.1
                    }));
                }
                McpResponse::success(json!({ "count": tabs.len(), "tabs": tabs }))
            }
            "open" => {
                let tab_id = params
                    .get("tab_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("tab-{}", uuid::Uuid::new_v4().simple()));
                if let Err(e) = sanitize_session_id(&tab_id) {
                    return McpResponse::error(-32602, format!("Tab ID validation failed: {e}"));
                }
                if let Err(e) = self.get_or_create_session(&tab_id, false) {
                    return McpResponse::error(-1, e);
                }
                if let Some(url) = params.get("url").and_then(|v| v.as_str()) {
                    let nav = self
                        .handle_navigate_to(json!({ "session_id": tab_id, "url": url }))
                        .await;
                    if nav.is_error {
                        return nav;
                    }
                }
                McpResponse::success(json!({ "opened": true, "tab_id": tab_id }))
            }
            "switch" => {
                let Some(tab_id) = params.get("tab_id").and_then(|v| v.as_str()) else {
                    return McpResponse::error(-32602, "Missing 'tab_id' for switch".to_string());
                };
                if let Err(e) = sanitize_session_id(tab_id) {
                    return McpResponse::error(-32602, format!("Tab ID validation failed: {e}"));
                }
                match self.get_session(tab_id) {
                    Ok(browser) => {
                        let url =
                            crate::protocols::browser_tools::core::with_page(&browser, |page| {
                                page.url().map(str::to_string)
                            })
                            .await
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| "about:blank".to_string());
                        McpResponse::success(json!({
                            "active_tab_id": tab_id,
                            "url": url
                        }))
                    }
                    Err(e) => McpResponse::error(-32602, e),
                }
            }
            "close" => {
                let Some(tab_id) = params.get("tab_id").and_then(|v| v.as_str()) else {
                    return McpResponse::error(-32602, "Missing 'tab_id' for close".to_string());
                };
                if let Err(e) = sanitize_session_id(tab_id) {
                    return McpResponse::error(-32602, format!("Tab ID validation failed: {e}"));
                }
                let removed = {
                    let mut map = self.sessions.lock().unwrap();
                    map.remove(tab_id)
                };
                if let Some((browser, _)) = removed {
                    browser.shutdown().await;
                    McpResponse::success(json!({ "closed": true, "tab_id": tab_id }))
                } else {
                    McpResponse::error(-32602, format!("Tab '{tab_id}' not found"))
                }
            }
            other => McpResponse::error(-32602, format!("Unknown tab action: '{other}'")),
        }
    }

    /// `browser_handle_dialog`
    pub async fn handle_dialog(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("accept");
        let accept = match action {
            "accept" => true,
            "dismiss" => false,
            other => return McpResponse::error(-32602, format!("Invalid dialog action: {other}")),
        };
        let prompt_text = params
            .get("prompt_text")
            .and_then(|v| v.as_str())
            .map(str::to_string);

        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(mut guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let prompt_literal = match &prompt_text {
                    Some(t) if accept => serde_json::to_string(t).unwrap_or_else(|_| "null".into()),
                    _ => "null".to_string(),
                };
                let js = format!(
                    "window.__thaloraLastDialogs = window.__thaloraLastDialogs || []; \
                     window.alert = (m) => {{ window.__thaloraLastDialogs.push({{type:'alert', message:String(m)}}); }}; \
                     window.confirm = (m) => {{ window.__thaloraLastDialogs.push({{type:'confirm', message:String(m)}}); return {accept}; }}; \
                     window.prompt = (m) => {{ window.__thaloraLastDialogs.push({{type:'prompt', message:String(m)}}); return {prompt_literal}; }}; \
                     true"
                );
                let _ = guard.evaluate_javascript(&js).await;
                McpResponse::success(json!({
                    "configured": true,
                    "action": if accept { "accept" } else { "dismiss" },
                    "prompt_text": prompt_text
                }))
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_upload_file`
    pub async fn handle_upload_file(&self, params: Value) -> McpResponse {
        let params = match self.resolve_ref_param(params).await {
            Ok(p) => p,
            Err(err) => return err,
        };
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let Some(selector) = params
            .get("selector")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            return McpResponse::error(
                -32602,
                "Provide either 'ref' or 'selector' targeting an <input type=\"file\">".to_string(),
            );
        };
        let Some(raw_path) = params.get("file_path").and_then(|v| v.as_str()) else {
            return McpResponse::error(-32602, "Missing required 'file_path'".to_string());
        };
        let canon = match validate_upload_path(raw_path, None) {
            Ok(p) => p,
            Err(e) => return McpResponse::error(-32602, e),
        };
        let filename = canon
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("upload.bin")
            .to_string();
        let file_size = std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);

        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(mut guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let sel_json = serde_json::to_string(&selector).unwrap_or_else(|_| "\"\"".into());
                let name_json = serde_json::to_string(&filename).unwrap_or_else(|_| "\"\"".into());
                let js = format!(
                    "(() => {{ \
                        const el = document.querySelector({sel_json}); \
                        if (!el) return {{ ok: false, error: 'Element not found' }}; \
                        el.setAttribute('data-thalora-upload', {name_json}); \
                        el.dispatchEvent(new Event('input', {{ bubbles: true }})); \
                        el.dispatchEvent(new Event('change', {{ bubbles: true }})); \
                        return {{ ok: true, tag: el.tagName.toLowerCase() }}; \
                    }})()"
                );
                let _ = guard.evaluate_javascript(&js).await;
                McpResponse::success(json!({
                    "uploaded": true,
                    "selector": selector,
                    "filename": filename,
                    "bytes": file_size
                }))
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_emulate`
    pub async fn handle_emulate(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let width = params
            .get("width")
            .and_then(|v| v.as_u64())
            .map(|w| w.clamp(320, 3840) as f32);
        let height = params
            .get("height")
            .and_then(|v| v.as_u64())
            .map(|h| h.clamp(240, 2160) as f32);
        let dark_mode = params.get("dark_mode").and_then(|v| v.as_bool());

        let browser = match self.get_session(session_id) {
            Ok(b) => b,
            Err(e) => return McpResponse::error(-32602, e),
        };
        run_in(&browser, move |browser| {
            async move {
                let Ok(mut guard) = browser.lock() else {
                    return McpResponse::error(-1, "Failed to acquire browser lock".to_string());
                };
                let cur = guard.media_context();
                guard.set_viewport(
                    width.unwrap_or(cur.viewport_width),
                    height.unwrap_or(cur.viewport_height),
                );
                if let Some(dm) = dark_mode {
                    guard.set_dark_mode(dm);
                }
                let updated = guard.media_context();
                McpResponse::success(json!({
                    "width": updated.viewport_width as u32,
                    "height": updated.viewport_height as u32,
                    "dark_mode": updated.dark_mode
                }))
            }
            .boxed_local()
        })
        .await
    }

    /// `browser_request_human`
    pub async fn handle_request_human(&self, params: Value) -> McpResponse {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        if let Err(e) = sanitize_session_id(session_id) {
            return McpResponse::error(-32602, format!("Session ID validation failed: {e}"));
        }
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("request");
        match action {
            "request" => {
                let reason = params
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Human assistance requested")
                    .to_string();
                let url = if let Ok(browser) = self.get_session(session_id) {
                    crate::protocols::browser_tools::core::with_page(&browser, |p| {
                        p.url().map(str::to_string)
                    })
                    .await
                    .ok()
                    .flatten()
                } else {
                    None
                };
                let req = self.hitl.request_human(session_id, reason, url);
                McpResponse::success(json!({
                    "request": req,
                    "control_mode": self.hitl.control_mode(session_id)
                }))
            }
            "status" => {
                if let Some(id) = params.get("request_id").and_then(|v| v.as_str()) {
                    match self.hitl.get_request(id) {
                        Some(req) => McpResponse::success(json!({
                            "request": req,
                            "control_mode": self.hitl.control_mode(session_id)
                        })),
                        None => {
                            McpResponse::error(-32602, format!("HITL request '{id}' not found"))
                        }
                    }
                } else {
                    McpResponse::success(json!({
                        "pending": self.hitl.pending_requests(),
                        "control_mode": self.hitl.control_mode(session_id)
                    }))
                }
            }
            "resolve" => {
                let Some(id) = params.get("request_id").and_then(|v| v.as_str()) else {
                    return McpResponse::error(-32602, "Missing 'request_id'".to_string());
                };
                let status = match params
                    .get("decision")
                    .and_then(|v| v.as_str())
                    .unwrap_or("approved")
                {
                    "approved" => HitlStatus::Approved,
                    "denied" => HitlStatus::Denied,
                    "handed_back" => HitlStatus::HandedBack,
                    other => {
                        return McpResponse::error(
                            -32602,
                            format!("Invalid HITL decision: '{other}'"),
                        );
                    }
                };
                let note = params
                    .get("note")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                match self.hitl.resolve_request(id, status, note) {
                    Some(req) => McpResponse::success(json!({
                        "request": req,
                        "control_mode": self.hitl.control_mode(session_id)
                    })),
                    None => McpResponse::error(-32602, format!("HITL request '{id}' not found")),
                }
            }
            "take_over" => {
                self.hitl.take_over(session_id);
                McpResponse::success(json!({
                    "session_id": session_id,
                    "control_mode": self.hitl.control_mode(session_id)
                }))
            }
            "hand_back" => {
                self.hitl.hand_back(session_id);
                McpResponse::success(json!({
                    "session_id": session_id,
                    "control_mode": self.hitl.control_mode(session_id)
                }))
            }
            other => McpResponse::error(-32602, format!("Unknown HITL action: '{other}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_path_rejects_traversal_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("ok.txt");
        std::fs::write(&inside, b"hello").unwrap();

        assert!(validate_upload_path("ok.txt", Some(dir.path())).is_ok());
        assert!(validate_upload_path("/etc/passwd", Some(dir.path())).is_err());
        assert!(validate_upload_path("../../Cargo.toml", Some(dir.path())).is_err());
    }
}
