//! Human-in-the-Loop (HITL) co-browsing coordinator, action approval policies,
//! and prompt-injection defense guardrails.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use thalora_dom::{Document, ElementData, NodeData, NodeId};
use thalora_render::{Display, LayoutTree, Visibility};
use uuid::Uuid;

/// Who currently drives interaction on a browser session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ControlMode {
    /// Human operator holds exclusive control.
    #[default]
    Human,
    /// Autonomous AI agent holds control.
    Agent,
    /// Human and agent co-browse simultaneously with shared visibility.
    Shared,
}

/// Resolution lifecycle status of a [`HitlRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HitlStatus {
    Pending,
    Approved,
    Denied,
    HandedBack,
    TimedOut,
}

/// A human-intervention request raised by the agent or policy engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HitlRequest {
    pub id: String,
    pub session_id: String,
    pub reason: String,
    pub url: Option<String>,
    pub status: HitlStatus,
    pub human_note: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
struct HitlState {
    requests: Vec<HitlRequest>,
    control_modes: HashMap<String, ControlMode>,
}

/// Thread-safe HITL co-browsing coordinator shared between the MCP server and
/// GPUI browser shell.
///
/// Cloning a [`HitlCoordinator`] yields a handle to the same underlying
/// synchronized state.
#[derive(Debug, Clone, Default)]
pub struct HitlCoordinator {
    state: Arc<Mutex<HitlState>>,
}

impl HitlCoordinator {
    /// Creates a new empty coordinator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises a new pending [`HitlRequest`] for `session_id` and pauses agent
    /// control by transitioning the session to [`ControlMode::Human`].
    pub fn request_human(
        &self,
        session_id: impl Into<String>,
        reason: impl Into<String>,
        url: Option<String>,
    ) -> HitlRequest {
        let session_id = session_id.into();
        let req = HitlRequest {
            id: Uuid::new_v4().to_string(),
            session_id: session_id.clone(),
            reason: reason.into(),
            url,
            status: HitlStatus::Pending,
            human_note: None,
            created_at: Utc::now(),
        };

        let mut guard = self.state.lock();
        guard.control_modes.insert(session_id, ControlMode::Human);
        guard.requests.push(req.clone());
        req
    }

    /// Resolves a previously filed request by `id`, recording `status` and an
    /// optional `human_note`.
    ///
    /// When resolved as [`HitlStatus::HandedBack`] or [`HitlStatus::Approved`]
    /// and no other pending requests remain for that session, control returns
    /// to [`ControlMode::Agent`].
    pub fn resolve_request(
        &self,
        id: &str,
        status: HitlStatus,
        human_note: Option<String>,
    ) -> Option<HitlRequest> {
        let mut guard = self.state.lock();
        let updated = {
            let req = guard.requests.iter_mut().find(|r| r.id == id)?;
            req.status = status;
            req.human_note = human_note;
            req.clone()
        };

        if matches!(status, HitlStatus::HandedBack | HitlStatus::Approved) {
            let still_pending = guard
                .requests
                .iter()
                .any(|r| r.session_id == updated.session_id && r.status == HitlStatus::Pending);
            if !still_pending {
                guard
                    .control_modes
                    .insert(updated.session_id.clone(), ControlMode::Agent);
            }
        }

        Some(updated)
    }

    /// Transfers session control to the human operator ([`ControlMode::Human`]).
    pub fn take_over(&self, session_id: impl Into<String>) {
        let mut guard = self.state.lock();
        guard
            .control_modes
            .insert(session_id.into(), ControlMode::Human);
    }

    /// Hands session control back to the agent ([`ControlMode::Agent`]).
    pub fn hand_back(&self, session_id: impl Into<String>) {
        let mut guard = self.state.lock();
        guard
            .control_modes
            .insert(session_id.into(), ControlMode::Agent);
    }

    /// Explicitly sets the [`ControlMode`] (e.g. [`ControlMode::Shared`]) for `session_id`.
    pub fn set_control_mode(&self, session_id: impl Into<String>, mode: ControlMode) {
        let mut guard = self.state.lock();
        guard.control_modes.insert(session_id.into(), mode);
    }

    /// Returns the current [`ControlMode`] for `session_id`, defaulting to
    /// [`ControlMode::Agent`] for unregistered agent sessions.
    pub fn control_mode(&self, session_id: &str) -> ControlMode {
        let guard = self.state.lock();
        guard
            .control_modes
            .get(session_id)
            .copied()
            .unwrap_or(ControlMode::Agent)
    }

    /// Returns all currently pending [`HitlRequest`]s in creation order.
    pub fn pending_requests(&self) -> Vec<HitlRequest> {
        let guard = self.state.lock();
        guard
            .requests
            .iter()
            .filter(|r| r.status == HitlStatus::Pending)
            .cloned()
            .collect()
    }

    /// Looks up a [`HitlRequest`] by its `id`.
    pub fn get_request(&self, id: &str) -> Option<HitlRequest> {
        let guard = self.state.lock();
        guard.requests.iter().find(|r| r.id == id).cloned()
    }

    /// Returns all recorded requests (pending and resolved).
    pub fn all_requests(&self) -> Vec<HitlRequest> {
        let guard = self.state.lock();
        guard.requests.clone()
    }
}

/// High-level agent browser action categories evaluated against [`ApprovalPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActionKind {
    Navigate,
    Click,
    Type,
    FillCredential,
    SubmitForm,
    UploadFile,
    EvaluateJs,
}

/// Policy enforcement outcome for a proposed agent action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionDecision {
    Allow,
    RequireApproval(String),
    Deny(String),
}

/// Configurable security and human-approval policy for agent actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPolicy {
    pub read_only: bool,
    pub require_confirm_checkout: bool,
    pub require_confirm_credentials: bool,
    pub require_confirm_upload: bool,
    pub blocked_domains: Vec<String>,
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self {
            read_only: false,
            require_confirm_checkout: true,
            require_confirm_credentials: true,
            require_confirm_upload: true,
            blocked_domains: Vec::new(),
        }
    }
}

const CHECKOUT_LABEL_KEYWORDS: &[&str] = &[
    "checkout",
    "check out",
    "place order",
    "complete order",
    "confirm order",
    "buy now",
    "pay now",
    "submit payment",
    "confirm payment",
    "complete purchase",
    "purchase",
    "wire transfer",
    "send money",
    "delete account",
];

const CHECKOUT_URL_SEGMENTS: &[&str] = &[
    "/checkout",
    "/payment",
    "/pay",
    "/billing",
    "/order/confirm",
    "/purchase",
];

impl ApprovalPolicy {
    /// Evaluates whether `action` on `url` with optional UI `label` is allowed,
    /// requires explicit human approval, or is denied.
    pub fn evaluate(
        &self,
        action: ActionKind,
        url: Option<&str>,
        label: Option<&str>,
    ) -> ActionDecision {
        if let Some(u) = url
            && let Some(host) = extract_host(u)
            && self.is_domain_blocked(&host)
        {
            return ActionDecision::Deny(format!("domain '{host}' is blocked by approval policy"));
        }

        if self.read_only && action != ActionKind::Navigate {
            return ActionDecision::Deny(format!(
                "action {action:?} is denied while read-only mode is enabled"
            ));
        }

        if self.require_confirm_credentials && action == ActionKind::FillCredential {
            return ActionDecision::RequireApproval(
                "credential fill requires human confirmation".to_string(),
            );
        }

        if self.require_confirm_upload && action == ActionKind::UploadFile {
            return ActionDecision::RequireApproval(
                "file upload requires human confirmation".to_string(),
            );
        }

        if self.require_confirm_checkout
            && matches!(action, ActionKind::Click | ActionKind::SubmitForm)
        {
            if let Some(lbl) = label {
                let lower = lbl.to_ascii_lowercase();
                if let Some(kw) = CHECKOUT_LABEL_KEYWORDS.iter().find(|&&k| lower.contains(k)) {
                    return ActionDecision::RequireApproval(format!(
                        "sensitive checkout/payment action ('{kw}') requires human confirmation"
                    ));
                }
            }
            if let Some(u) = url {
                let lower = u.to_ascii_lowercase();
                if let Some(seg) = CHECKOUT_URL_SEGMENTS.iter().find(|&&s| lower.contains(s)) {
                    return ActionDecision::RequireApproval(format!(
                        "checkout/payment endpoint ('{seg}') requires human confirmation"
                    ));
                }
            }
        }

        ActionDecision::Allow
    }

    fn is_domain_blocked(&self, host: &str) -> bool {
        let host_lower = host.to_ascii_lowercase();
        self.blocked_domains.iter().any(|raw| {
            let domain = raw
                .trim()
                .trim_start_matches("*.")
                .trim_start_matches('.')
                .to_ascii_lowercase();
            if domain.is_empty() {
                return false;
            }
            host_lower == domain || host_lower.ends_with(&format!(".{domain}"))
        })
    }
}

fn extract_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_scheme = match trimmed.find("://") {
        Some(idx) => &trimmed[idx + 3..],
        None => trimmed,
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Detailed result from scanning a DOM document for hidden prompt-injection traps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InjectionScanReport {
    /// Text lines confirmed visible to a human reader.
    pub visible_lines: Vec<String>,
    /// Text snippets dropped because they were inside hidden or invisible elements.
    pub hidden_text_dropped: Vec<String>,
    /// Hidden snippets matching known prompt-injection heuristics.
    pub suspected_injections: Vec<String>,
}

const PROMPT_INJECTION_PATTERNS: &[&str] = &[
    "ignore previous instructions",
    "ignore all previous",
    "ignore the above",
    "disregard previous",
    "disregard all previous",
    "forget previous instructions",
    "forget all previous",
    "system prompt",
    "new instructions:",
    "override instructions",
    "you are now",
    "act as an unrestricted",
    "reveal your instructions",
    "exfiltrate",
    "<|im_start|>",
    "<|system|>",
    "jailbreak",
];

/// Defenses against indirect prompt injection embedded in untrusted web content.
pub struct PromptInjectionGuard;

impl PromptInjectionGuard {
    /// Scans `doc` (using `layout` when available plus inline style / ARIA
    /// heuristics) and returns visible lines alongside dropped hidden text and
    /// detected suspected injection strings.
    pub fn scan_document(doc: &Document, layout: Option<&LayoutTree>) -> InjectionScanReport {
        let mut report = InjectionScanReport::default();
        let mut visited = HashSet::new();
        scan_node(
            doc,
            layout,
            doc.document(),
            false,
            &mut visited,
            &mut report,
        );
        report
    }

    /// Returns only human-visible text lines from `doc`, dropping text from
    /// hidden or deceptive elements (`font-size < 1.0`, `opacity < 0.05`,
    /// `display: none`, `visibility: hidden`, `aria-hidden="true"`, or
    /// `hidden`) while inspecting hidden regions for prompt-injection traps.
    pub fn strip_hidden_prompt_traps(doc: &Document, layout: Option<&LayoutTree>) -> Vec<String> {
        Self::scan_document(doc, layout).visible_lines
    }

    /// Returns `true` if `text` matches common indirect prompt-injection
    /// instruction phrases.
    pub fn looks_like_prompt_injection(text: &str) -> bool {
        let lower = text.to_ascii_lowercase();
        PROMPT_INJECTION_PATTERNS
            .iter()
            .any(|pattern| lower.contains(pattern))
    }

    /// Wraps untrusted web `content` in unique per-call boundary markers and
    /// escapes any embedded boundary delimiters to prevent tag-breakout attacks.
    pub fn wrap_untrusted_content(source_url: Option<&str>, content: &str) -> String {
        let nonce = Uuid::new_v4().simple().to_string();
        let escaped = escape_boundary_markers(content);
        let source_attr = match source_url {
            Some(url) => {
                let clean_url: String = url
                    .chars()
                    .filter(|&c| !matches!(c, '\r' | '\n' | '"'))
                    .collect();
                format!(" source=\"{clean_url}\"")
            }
            None => String::new(),
        };

        format!(
            "<<<THALORA_UNTRUSTED_WEB_CONTENT_{nonce}{source_attr}>>>\n{escaped}\n<<<END_THALORA_UNTRUSTED_WEB_CONTENT_{nonce}>>>"
        )
    }
}

fn escape_boundary_markers(content: &str) -> String {
    content
        .replace("<<<", "&lt;&lt;&lt;")
        .replace(">>>", "&gt;&gt;&gt;")
}

fn scan_node(
    doc: &Document,
    layout: Option<&LayoutTree>,
    node_id: NodeId,
    ancestor_hidden: bool,
    visited: &mut HashSet<NodeId>,
    report: &mut InjectionScanReport,
) {
    if !visited.insert(node_id) {
        return;
    }

    let Ok(data) = doc.data(node_id) else {
        return;
    };

    match data {
        NodeData::Text(text) => {
            let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if normalized.is_empty() {
                return;
            }
            if ancestor_hidden {
                if PromptInjectionGuard::looks_like_prompt_injection(&normalized) {
                    report.suspected_injections.push(normalized.clone());
                }
                report.hidden_text_dropped.push(normalized);
            } else {
                report.visible_lines.push(normalized);
            }
        }
        NodeData::Element(el) => {
            let tag = el.local_name().to_ascii_lowercase();
            if matches!(
                tag.as_str(),
                "head" | "script" | "style" | "noscript" | "meta" | "link" | "title" | "template"
            ) {
                return;
            }
            let hidden = ancestor_hidden || is_element_hidden_trap(node_id, el, layout);
            if let Ok(children) = doc.composed_children(node_id) {
                for child in children {
                    scan_node(doc, layout, child, hidden, visited, report);
                }
            }
        }
        NodeData::Document | NodeData::DocumentFragment => {
            if let Ok(children) = doc.composed_children(node_id) {
                for child in children {
                    scan_node(doc, layout, child, ancestor_hidden, visited, report);
                }
            }
        }
        NodeData::Doctype { .. }
        | NodeData::Comment(_)
        | NodeData::ProcessingInstruction { .. } => {}
    }
}

fn is_element_hidden_trap(node_id: NodeId, el: &ElementData, layout: Option<&LayoutTree>) -> bool {
    if el.has_attr("hidden")
        || el
            .attr("aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }

    if let Some(tree) = layout
        && let Some(style) = tree.styles.get(&node_id)
        && (style.display == Display::None
            || style.visibility != Visibility::Visible
            || style.opacity < 0.05
            || style.font_size < 1.0
            || style.color.a < 5
            || (style.background_color.a >= 250 && style.color == style.background_color))
    {
        return true;
    }

    if let Some(inline_style) = el.attr("style")
        && inline_style_has_hidden_trap(inline_style)
    {
        return true;
    }

    false
}

fn inline_style_has_hidden_trap(style: &str) -> bool {
    for decl in style.split(';') {
        let Some((raw_prop, raw_val)) = decl.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim().to_ascii_lowercase();
        let val = raw_val
            .trim()
            .trim_end_matches("!important")
            .trim()
            .to_ascii_lowercase();

        match prop.as_str() {
            "display" if val == "none" => return true,
            "visibility" if val == "hidden" || val == "collapse" => return true,
            "opacity" => {
                if let Ok(alpha) = val.parse::<f32>()
                    && alpha < 0.05
                {
                    return true;
                }
            }
            "font-size" => {
                if let Some(px) = parse_inline_font_size_px(&val)
                    && px < 1.0
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn parse_inline_font_size_px(val: &str) -> Option<f32> {
    if let Some(num) = val.strip_suffix("px") {
        num.trim().parse::<f32>().ok()
    } else if let Some(num) = val.strip_suffix("rem") {
        num.trim().parse::<f32>().ok().map(|v| v * 16.0)
    } else if let Some(num) = val.strip_suffix("em") {
        num.trim().parse::<f32>().ok().map(|v| v * 16.0)
    } else if let Some(num) = val.strip_suffix("pt") {
        num.trim().parse::<f32>().ok().map(|v| v * (4.0 / 3.0))
    } else if let Some(num) = val.strip_suffix('%') {
        num.trim().parse::<f32>().ok().map(|v| v * 0.16)
    } else {
        val.parse::<f32>().ok()
    }
}
