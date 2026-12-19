use serde_json::{Value, json};

/// AX (AI Experience) tool definitions: network inspection, URL blocking,
/// downloads, tabs, dialogs, file upload, device emulation, and HITL handoff.
pub(crate) fn get_ax_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "browser_network_requests",
            "description": "Inspect captured HTTP network requests and responses for a browser session (status, URL, MIME type, timing, blocked state). Pass clear=true to reset the log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "url_filter": { "type": "string", "description": "Optional substring filter on request URL" },
                    "status": { "type": "integer", "description": "Optional HTTP status code filter (e.g. 200, 404)" },
                    "limit": { "type": "integer", "description": "Maximum number of recent entries to return (default 50, max 500)" },
                    "clear": { "type": "boolean", "description": "Clear the network log after reading (default false)" }
                }
            }
        }),
        json!({
            "name": "browser_get_response_body",
            "description": "Retrieve the captured response body (UTF-8 text or base64 for binary) of a specific request ID returned by browser_network_requests.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "request_id": { "type": "integer", "description": "Request ID from browser_network_requests" }
                },
                "required": ["request_id"]
            }
        }),
        json!({
            "name": "browser_block_urls",
            "description": "Block or mock matching URL patterns (e.g. ads, images, fonts, analytics) for a browser session. Pass clear=true to remove all block rules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "patterns": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "URL glob patterns to block (e.g. [\"*://*.doubleclick.net/*\", \"*.png\"])"
                    },
                    "resource_kinds": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional resource kinds to restrict blocking to: document, script, stylesheet, image, font, fetch, media, other"
                    },
                    "clear": { "type": "boolean", "description": "Clear all existing block rules first (default false)" }
                }
            }
        }),
        json!({
            "name": "browser_downloads",
            "description": "List files downloaded by the current browser session (from Content-Disposition: attachment responses) with sanitized filenames and byte sizes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" }
                }
            }
        }),
        json!({
            "name": "browser_tabs",
            "description": "Manage browser tabs/sessions: list open sessions, open a new tab session, switch active metadata, or close a tab session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "open", "switch", "close"],
                        "description": "Tab operation to perform"
                    },
                    "tab_id": { "type": "string", "description": "Tab/session ID (for open/switch/close)" },
                    "url": { "type": "string", "description": "Optional URL to navigate to immediately when opening a tab" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "browser_handle_dialog",
            "description": "Configure how JavaScript alert/confirm/prompt dialogs are automatically handled on the current page (accept or dismiss, with optional prompt text).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "action": {
                        "type": "string",
                        "enum": ["accept", "dismiss"],
                        "description": "Whether to accept or dismiss dialogs"
                    },
                    "prompt_text": { "type": "string", "description": "Optional text returned to window.prompt() calls when accepting" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "browser_upload_file",
            "description": "Attach a local file to an <input type=\"file\"> element (validated against THALORA_UPLOAD_ROOT or the current working directory to prevent path traversal).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "ref": { "type": "string", "description": "Element ref from browser_snapshot" },
                    "selector": { "type": "string", "description": "CSS selector for the file input (used if ref is omitted)" },
                    "file_path": { "type": "string", "description": "Path to the file to attach" }
                },
                "required": ["file_path"]
            }
        }),
        json!({
            "name": "browser_emulate",
            "description": "Emulate viewport size and color scheme (prefers-color-scheme: dark/light) for layout, CSS media queries, snapshots, and screenshots.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "width": { "type": "integer", "description": "Viewport width in CSS pixels (320-3840)" },
                    "height": { "type": "integer", "description": "Viewport height in CSS pixels (240-2160)" },
                    "dark_mode": { "type": "boolean", "description": "Enable prefers-color-scheme: dark" }
                }
            }
        }),
        json!({
            "name": "browser_request_human",
            "description": "Human-in-the-Loop (HITL) co-browsing coordination: pause and request human assistance (e.g. CAPTCHA, 2FA, payment confirmation), check status, take over, or hand control back.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Browser session ID (default: \"default\")" },
                    "action": {
                        "type": "string",
                        "enum": ["request", "status", "resolve", "take_over", "hand_back"],
                        "description": "HITL action (default: \"request\")"
                    },
                    "reason": { "type": "string", "description": "Human-readable reason why human assistance is needed" },
                    "request_id": { "type": "string", "description": "HITL request ID (for status/resolve)" },
                    "decision": {
                        "type": "string",
                        "enum": ["approved", "denied", "handed_back"],
                        "description": "Resolution decision (for action=\"resolve\")"
                    },
                    "note": { "type": "string", "description": "Optional note from the human operator" }
                }
            }
        }),
    ]
}
