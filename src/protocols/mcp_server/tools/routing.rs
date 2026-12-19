use crate::protocols::mcp::McpResponse;
use crate::protocols::mcp_server::core::McpServer;
use serde_json::Value;

impl McpServer {
    /// Route tool calls to appropriate handlers
    pub(super) async fn route_tool_call(&mut self, name: &str, arguments: Value) -> McpResponse {
        match name {
            // Credential vault tools
            "vault_store_credential" => {
                crate::protocols::credential_tools::handle_store_credential(
                    &arguments,
                    &mut self.vault,
                )
            }
            "vault_list_credentials" => {
                crate::protocols::credential_tools::handle_list_credentials(&arguments, &self.vault)
            }
            "vault_delete_credential" => {
                crate::protocols::credential_tools::handle_delete_credential(
                    &arguments,
                    &mut self.vault,
                )
            }
            "browser_fill_credential" => self.handle_fill_credential(arguments).await,

            // JavaScript evaluation (the tool name predates the removal of the
            // mock CDP layer; a real CDP endpoint is planned)
            "cdp_runtime_evaluate" => {
                self.browser_tools
                    .handle_evaluate_javascript(arguments)
                    .await
            }

            // Unified snapshot tool (captures point-in-time page snapshot)
            "snapshot_url" => self.handle_snapshot_url(arguments).await,

            // Web search tools
            "web_search" => self.web_search(arguments).await,
            "image_search" => self.image_search(arguments).await,

            // Session management tools
            "browser_session_management" => {
                self.browser_tools
                    .handle_session_management(arguments)
                    .await
            }
            "browser_get_page_content" => {
                self.browser_tools.handle_get_page_content(arguments).await
            }
            "browse_readable_content" => self.browse_readable_content(arguments).await,

            // Browser automation tools
            "browser_fill_form" => self.browser_tools.handle_fill_form(arguments).await,
            "browser_click_element" => self.browser_tools.handle_click_element(arguments).await,
            "browser_type_text" => self.browser_tools.handle_type_text(arguments).await,
            "browser_wait_for_element" => {
                self.browser_tools.handle_wait_for_element(arguments).await
            }
            "browser_prepare_form_submission" => {
                self.browser_tools
                    .handle_prepare_form_submission(arguments)
                    .await
            }
            "browser_validate_session" => {
                self.browser_tools.handle_validate_session(arguments).await
            }

            // Navigation tools
            "browser_refresh_page" => self.browser_tools.handle_refresh_page(arguments).await,
            "browser_navigate_forward" => {
                self.browser_tools.handle_navigate_forward(arguments).await
            }
            "browser_navigate_back" => self.browser_tools.handle_navigate_back(arguments).await,
            "browser_navigate_to" => self.browser_tools.handle_navigate_to(arguments).await,
            "browser_snapshot" => self.browser_tools.handle_snapshot(arguments).await,
            "browser_wait" => self.browser_tools.handle_wait(arguments).await,
            "browser_select_option"
            | "browser_check"
            | "browser_press_key"
            | "browser_hover"
            | "browser_scroll" => {
                self.browser_tools
                    .handle_element_action(name, arguments)
                    .await
            }
            "browser_console_messages" => {
                self.browser_tools.handle_console_messages(arguments).await
            }

            // AX (AI Experience) tools: network, downloads, tabs, dialogs, upload, emulation, HITL
            "browser_network_requests" => {
                self.browser_tools.handle_network_requests(arguments).await
            }
            "browser_get_response_body" => {
                self.browser_tools.handle_get_response_body(arguments).await
            }
            "browser_block_urls" => self.browser_tools.handle_block_urls(arguments).await,
            "browser_downloads" => self.browser_tools.handle_downloads(arguments).await,
            "browser_tabs" => self.browser_tools.handle_tabs(arguments).await,
            "browser_handle_dialog" => self.browser_tools.handle_dialog(arguments).await,
            "browser_upload_file" => self.browser_tools.handle_upload_file(arguments).await,
            "browser_emulate" => self.browser_tools.handle_emulate(arguments).await,
            "browser_request_human" => self.browser_tools.handle_request_human(arguments).await,

            // ── BrainClaw agent-friendly aliases ────────────────────────────────
            // One-shot read: navigate + extract markdown in a single call
            "browser_read_url" => self.handle_browser_read_url(arguments).await,
            // Navigation
            "browser_navigate" => self.browser_tools.handle_navigate_to(arguments).await,
            // Interaction
            "browser_click" => self.browser_tools.handle_click_element(arguments).await,
            "browser_fill" => self.browser_tools.handle_fill_field(arguments).await,
            "browser_eval" => {
                self.browser_tools
                    .handle_evaluate_javascript(arguments)
                    .await
            }
            "browser_screenshot" => self.browser_tools.handle_screenshot(arguments).await,
            // Extraction / search
            "browser_extract" => self.handle_snapshot_url(arguments).await,
            "browser_search" => self.web_search(arguments).await,

            // Accessibility tools
            "get_accessibility_tree" => {
                let session_id = arguments
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("default");
                let max_depth = arguments
                    .get("max_depth")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(10) as usize;

                let browser = match self.browser_tools.get_session(session_id) {
                    Ok(browser) => browser,
                    Err(e) => return McpResponse::error(-32602, e),
                };
                // Built from the live document on the browser thread
                let tree =
                    crate::protocols::browser_tools::core::with_page(&browser, move |page| {
                        (!page.is_empty()).then(|| {
                            let tree = page.with_doc(|doc| {
                                crate::engine::browser::accessibility::build_accessibility_tree(
                                    doc, max_depth,
                                )
                            });
                            (page.url().map(str::to_string), tree)
                        })
                    })
                    .await;
                match tree {
                    Ok(None) => McpResponse::error(
                        -1,
                        "No page content available. Navigate to a page first.".to_string(),
                    ),
                    Ok(Some((page_url, tree))) => {
                        McpResponse::page_content(page_url.as_deref(), tree)
                    }
                    Err(e) => McpResponse::error(-1, e),
                }
            }

            // Unknown/Unhandled tool
            _ => McpResponse::error(-32601, format!("Tool not found: {}", name)),
        }
    }

    /// `browser_read_url` — navigate to a URL and return clean markdown in one shot.
    ///
    /// Forwards to `handle_snapshot_url` with `extract_readable=true` and `format="markdown"`
    /// preset, while preserving any extra arguments the caller supplied.
    async fn handle_browser_read_url(&mut self, mut arguments: serde_json::Value) -> McpResponse {
        // Default to readable markdown extraction
        if arguments.get("extract_readable").is_none() {
            arguments["extract_readable"] = serde_json::json!(true);
        }
        if arguments.get("format").is_none() {
            arguments["format"] = serde_json::json!("markdown");
        }
        // extract_basic true by default in snapshot_url already; keep that behaviour
        self.handle_snapshot_url(arguments).await
    }
}
