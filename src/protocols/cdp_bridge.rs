//! Bridge connecting [`thalora_cdp::CdpServer`] to live [`BrowserThread`]
//! sessions (`HeadlessWebBrowser`).

// Jobs sent to a BrowserThread run serially on that single thread, so holding
// the thread-local MutexGuard across .await cannot contend or deadlock.
#![allow(clippy::await_holding_lock)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};
use thalora_cdp::{BoxFuture, CdpBackend, CdpServer, CdpServerConfig, TargetInfo};

use crate::engine::browser::BrowserThread;
use crate::engine::renderer::paint::ScreenshotOptions;

/// Live CDP backend backed by isolated [`BrowserThread`] page targets.
pub struct ThaloraCdpBackend {
    targets: Mutex<HashMap<String, BrowserThread>>,
}

impl ThaloraCdpBackend {
    pub fn new() -> Result<Self, String> {
        let mut targets = HashMap::new();
        let default_id = "page-1".to_string();
        let thread = BrowserThread::spawn(&default_id).map_err(|e| e.to_string())?;
        targets.insert(default_id, thread);
        Ok(Self {
            targets: Mutex::new(targets),
        })
    }

    fn get_target(&self, target_id: &str) -> Result<BrowserThread, String> {
        let map = self
            .targets
            .lock()
            .map_err(|_| "lock poisoned".to_string())?;
        map.get(target_id)
            .cloned()
            .or_else(|| map.values().next().cloned())
            .ok_or_else(|| format!("Target '{target_id}' not found"))
    }
}

impl CdpBackend for ThaloraCdpBackend {
    fn list_targets(&self) -> BoxFuture<'_, Vec<TargetInfo>> {
        Box::pin(async move {
            let entries: Vec<(String, BrowserThread)> = {
                let Ok(map) = self.targets.lock() else {
                    return Vec::new();
                };
                map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            };
            let mut out = Vec::with_capacity(entries.len());
            for (id, thread) in entries {
                let (url, title) = thread
                    .call(|b| {
                        async move {
                            let Ok(g) = b.lock() else {
                                return ("about:blank".to_string(), String::new());
                            };
                            (
                                g.get_current_url().unwrap_or_else(|| "about:blank".into()),
                                g.get_current_title().unwrap_or_default(),
                            )
                        }
                        .boxed_local()
                    })
                    .await
                    .unwrap_or_else(|_| ("about:blank".into(), String::new()));
                out.push(TargetInfo {
                    target_id: id,
                    target_type: "page".to_string(),
                    title,
                    url,
                    attached: false,
                });
            }
            out
        })
    }

    fn create_target(&self, url: &str) -> BoxFuture<'_, Result<TargetInfo, String>> {
        let url = url.to_string();
        Box::pin(async move {
            let id = format!("page-{}", uuid::Uuid::new_v4().simple());
            let thread = BrowserThread::spawn(&id).map_err(|e| e.to_string())?;
            if !url.is_empty() && url != "about:blank" {
                let nav_url = url.clone();
                let _ = thread
                    .call(move |b| {
                        async move {
                            if let Ok(mut g) = b.lock() {
                                let _ = g.navigate_to(&nav_url).await;
                            }
                        }
                        .boxed_local()
                    })
                    .await;
            }
            self.targets
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .insert(id.clone(), thread);
            Ok(TargetInfo {
                target_id: id,
                target_type: "page".to_string(),
                title: String::new(),
                url: if url.is_empty() {
                    "about:blank".to_string()
                } else {
                    url
                },
                attached: false,
            })
        })
    }

    fn close_target(&self, target_id: &str) -> BoxFuture<'_, Result<bool, String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let removed = self
                .targets
                .lock()
                .map_err(|_| "lock poisoned".to_string())?
                .remove(&target_id);
            if let Some(thread) = removed {
                thread.shutdown().await;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    fn navigate(&self, target_id: &str, url: &str) -> BoxFuture<'_, Result<Value, String>> {
        let target_id = target_id.to_string();
        let url = url.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.navigate_to(&url)
                            .await
                            .map(|_| json!({ "frameId": target_id, "loaderId": "1" }))
                            .map_err(|e| e.to_string())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn reload(&self, target_id: &str) -> BoxFuture<'_, Result<(), String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(|b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.reload().await.map(|_| ()).map_err(|e| e.to_string())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn capture_screenshot(
        &self,
        target_id: &str,
        full_page: bool,
    ) -> BoxFuture<'_, Result<Vec<u8>, String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        let media = g.media_context();
                        g.screenshot_png(ScreenshotOptions {
                            width: media.viewport_width as u32,
                            height: media.viewport_height as u32,
                            full_page,
                            annotate_refs: false,
                        })
                        .map_err(|e| e.to_string())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn get_document_html(&self, target_id: &str) -> BoxFuture<'_, Result<String, String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(|b| {
                    async move {
                        let Ok(g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        Ok(g.get_current_content())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn query_selector(
        &self,
        target_id: &str,
        selector: &str,
    ) -> BoxFuture<'_, Result<Option<u64>, String>> {
        let target_id = target_id.to_string();
        let selector = selector.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.page().with_doc(|doc| {
                            doc.query_selector(doc.document(), &selector)
                                .map(|opt| opt.map(|_| 1u64))
                                .map_err(|e| format!("{e:?}"))
                        })
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn query_selector_all(
        &self,
        target_id: &str,
        selector: &str,
    ) -> BoxFuture<'_, Result<Vec<u64>, String>> {
        let target_id = target_id.to_string();
        let selector = selector.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.page().with_doc(|doc| {
                            doc.query_selector_all(doc.document(), &selector)
                                .map(|nodes| (1..=nodes.len() as u64).collect())
                                .map_err(|e| format!("{e:?}"))
                        })
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn evaluate(&self, target_id: &str, expression: &str) -> BoxFuture<'_, Result<Value, String>> {
        let target_id = target_id.to_string();
        let expression = expression.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.evaluate_javascript(&expression)
                            .await
                            .map_err(|e| e.to_string())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn set_blocked_urls(
        &self,
        target_id: &str,
        urls: Vec<String>,
    ) -> BoxFuture<'_, Result<(), String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        let interceptor = g.network_interceptor_mut();
                        interceptor.clear_block_rules();
                        for pat in urls {
                            interceptor.block_url(pat, "Blocked via CDP Network.setBlockedURLs");
                        }
                        Ok(())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn get_response_body(
        &self,
        target_id: &str,
        request_id: &str,
    ) -> BoxFuture<'_, Result<String, String>> {
        let target_id = target_id.to_string();
        let id = request_id.parse::<u64>().unwrap_or(0);
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.network_log()
                            .get_body(id)
                            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                            .ok_or_else(|| format!("No body for request {id}"))
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn get_cookies(&self, target_id: &str) -> BoxFuture<'_, Result<Vec<Value>, String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(|b| {
                    async move {
                        let Ok(g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        let domain = g
                            .get_current_url()
                            .and_then(|u| url::Url::parse(&u).ok())
                            .and_then(|u| u.host_str().map(str::to_string))
                            .unwrap_or_default();
                        let cookies = g
                            .get_cookies(&domain)
                            .into_iter()
                            .map(|pair| {
                                let (name, value) = pair.split_once('=').unwrap_or((&pair, ""));
                                json!({
                                    "name": name,
                                    "value": value,
                                    "domain": domain,
                                    "path": "/",
                                })
                            })
                            .collect();
                        Ok(cookies)
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn dispatch_mouse_event(
        &self,
        target_id: &str,
        params: Value,
    ) -> BoxFuture<'_, Result<(), String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            let x = params.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
            let y = params.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
            let kind = params
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("mousePressed")
                .to_string();
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        if kind == "mousePressed"
                            && let Some(hit) = g.hit_test(x, y)
                        {
                            let sel = g.page().with_doc(|doc| {
                                crate::engine::renderer::css_path_for_node(doc, hit.node)
                            });
                            let _ = g.click_element(&sel).await;
                        }
                        Ok(())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn dispatch_key_event(
        &self,
        target_id: &str,
        params: Value,
    ) -> BoxFuture<'_, Result<(), String>> {
        let target_id = target_id.to_string();
        let key = params
            .get("key")
            .or_else(|| params.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Box::pin(async move {
            if key.is_empty() {
                return Ok(());
            }
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        let key_json =
                            serde_json::to_string(&key).unwrap_or_else(|_| "\"\"".into());
                        let js = format!(
                            "(() => {{ \
                                const target = document.activeElement || document.body || document; \
                                target.dispatchEvent(new KeyboardEvent('keydown', {{ key: {key_json}, bubbles: true }})); \
                                target.dispatchEvent(new KeyboardEvent('keyup', {{ key: {key_json}, bubbles: true }})); \
                                return true; \
                            }})()"
                        );
                        let _ = g.evaluate_javascript(&js).await;
                        Ok(())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn set_viewport(
        &self,
        target_id: &str,
        width: u32,
        height: u32,
        _dpr: f64,
    ) -> BoxFuture<'_, Result<(), String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(move |b| {
                    async move {
                        let Ok(mut g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        g.set_viewport(width as f32, height as f32);
                        Ok(())
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }

    fn get_accessibility_tree(&self, target_id: &str) -> BoxFuture<'_, Result<Value, String>> {
        let target_id = target_id.to_string();
        Box::pin(async move {
            let thread = self.get_target(&target_id)?;
            thread
                .call(|b| {
                    async move {
                        let Ok(g) = b.lock() else {
                            return Err("lock poisoned".to_string());
                        };
                        let tree = g.page().with_doc(|doc| {
                            crate::engine::browser::accessibility::build_accessibility_tree(doc, 10)
                        });
                        Ok(tree)
                    }
                    .boxed_local()
                })
                .await
                .map_err(|e| e.to_string())?
        })
    }
}

/// Start the CDP WebSocket & HTTP discovery server until Ctrl-C.
pub async fn run_cdp_server(host: String, port: u16) -> anyhow::Result<()> {
    let backend: Arc<dyn CdpBackend> =
        Arc::new(ThaloraCdpBackend::new().map_err(|e| anyhow::anyhow!(e))?);
    let config = CdpServerConfig {
        host,
        port,
        browser_version: format!("Thalora/{}", env!("CARGO_PKG_VERSION")),
    };
    let server = CdpServer::bind(config, backend).await?;
    let addr = server.bind_addr();
    eprintln!("Thalora CDP listening on http://{addr}");
    eprintln!("  Discovery: http://{addr}/json/version");
    eprintln!("  WebSocket: ws://{addr}/devtools/browser");
    let handle = server.spawn();
    tokio::signal::ctrl_c().await?;
    handle.shutdown();
    Ok(())
}
