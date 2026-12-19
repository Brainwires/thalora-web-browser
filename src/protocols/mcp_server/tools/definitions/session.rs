use serde_json::Value;

/// Session management tool definitions for persistent browser sessions
pub(crate) fn get_session_tool_definitions() -> Vec<Value> {
    vec![
        serde_json::json!({
            "name": "browser_session_management",
            "description": "Manage browser sessions for persistent AI interactions",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "Action to perform: 'create', 'info', 'list', 'close', 'cleanup'",
                        "enum": ["create", "info", "list", "close", "cleanup"]
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Session ID (required for info/close actions)"
                    },
                    "persistent": {
                        "type": "boolean",
                        "description": "Whether to make session persistent (for create action)"
                    },
                    "max_age_seconds": {
                        "type": "number",
                        "description": "Maximum age for cleanup action (default: 3600)"
                    }
                },
                "required": ["action"]
            }
        }),
        serde_json::json!({
            "name": "browser_snapshot",
            "description": "Compact outline of the current page for deciding what to do next: interactive elements with refs (e.g. [ref=e12]) plus headings, landmarks and text, within a token budget. Pass a ref instead of a CSS selector to browser_click_element, browser_type_text, browser_fill and browser_wait_for_element. Refs stay valid until the page content changes; a stale ref returns an error asking for a new snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (default: \"default\")"
                    },
                    "max_tokens": {
                        "type": "integer",
                        "description": "Approximate output budget in tokens (default 4000, 200-50000). Text is dropped first, interactive elements last."
                    },
                    "interactive_only": {
                        "type": "boolean",
                        "description": "Only list interactive elements (default false)"
                    },
                    "focus_ref": {
                        "type": "string",
                        "description": "Only snapshot the subtree of this ref"
                    },
                    "diff": {
                        "type": "boolean",
                        "description": "Return only changes since the previous snapshot of the same page and scope (default false; falls back to full snapshot if no prior baseline exists)"
                    },
                    "include_boxes": {
                        "type": "boolean",
                        "description": "Include computed layout bounding boxes [box=x,y,w,h] and [offscreen] markers for elements (default false)"
                    }
                }
            }
        }),
        serde_json::json!({
            "name": "browser_screenshot",
            "description": "PNG screenshot of the current page, rendered by Thalora's own layout engine (approximate: boxes, colours, borders and text; images are shown as placeholders).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (optional)"
                    },
                    "full_page": {
                        "type": "boolean",
                        "description": "Capture the whole page height instead of the viewport (default false)"
                    },
                    "width": {
                        "type": "integer",
                        "description": "Viewport width in px (default 1280, 320-2560)"
                    },
                    "height": {
                        "type": "integer",
                        "description": "Viewport height in px (default 800, 240-4000)"
                    },
                    "annotate_refs": {
                        "type": "boolean",
                        "description": "Overlay Set-of-Mark [eN] ref badges on interactive elements without modifying the DOM (default false)"
                    }
                }
            }
        }),
        serde_json::json!({
            "name": "browser_get_page_content",
            "description": "Get the current page's visible text (scripts, styles and hidden content removed; one block per line) and URL from a browser session. Set include_html for the raw HTML. Output is capped at max_length bytes (default 20000) and reports truncated: true when cut.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (optional, defaults to 'default')"
                    },
                    "include_html": {
                        "type": "boolean",
                        "description": "Whether to include raw HTML (default: false)"
                    },
                    "include_text": {
                        "type": "boolean",
                        "description": "Whether to include extracted text (default: true)"
                    },
                    "max_length": {
                        "type": "integer",
                        "description": "Maximum bytes of text/HTML to return (default: 20000)"
                    }
                }
            }
        }),
        serde_json::json!({
            "name": "browser_navigate_to",
            "description": "Navigate to a specific URL in a browser session with optional JavaScript execution",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "URL to navigate to"
                    },
                    "wait_for_load": {
                        "type": "boolean",
                        "description": "Whether to wait for page to fully load (default: true)"
                    },
                    "wait_for_js": {
                        "type": "boolean",
                        "description": "Page scripts always run; true lets the page's timers and requests run for up to 5 s (instead of 1 s) before returning"
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (optional, defaults to 'default')"
                    }
                },
                "required": ["url"]
            }
        }),
        serde_json::json!({
            "name": "browser_navigate_back",
            "description": "Navigate back in browser history",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (optional, defaults to 'default')"
                    }
                }
            }
        }),
        serde_json::json!({
            "name": "browser_navigate_forward",
            "description": "Navigate forward in browser history",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (optional, defaults to 'default')"
                    }
                }
            }
        }),
        serde_json::json!({
            "name": "browser_refresh_page",
            "description": "Refresh/reload the current page in the browser",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Browser session ID (optional, defaults to 'default')"
                    }
                }
            }
        }),
    ]
}
