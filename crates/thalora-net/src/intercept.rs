//! Request/response interception rules (URL glob blocking & mocking) and a
//! bounded in-memory network activity ring buffer for AX inspection.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Default maximum number of entries retained by [`NetworkLog`].
pub const DEFAULT_MAX_LOG_ENTRIES: usize = 500;

/// Default maximum captured response body size per [`NetworkEntry`] (256 KiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 256 * 1024;

/// High-level browser resource category for a network request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// Top-level or framed HTML/XML document.
    Document,
    /// JavaScript module or classic script.
    Script,
    /// CSS stylesheet.
    Stylesheet,
    /// Image resource (PNG, JPEG, WebP, SVG, etc.).
    Image,
    /// Web font (WOFF2, TTF, etc.).
    Font,
    /// `fetch()` / `XMLHttpRequest` / beacon API request.
    Fetch,
    /// Audio or video media resource.
    Media,
    /// Any other resource type.
    Other,
}

/// URL pattern supporting wildcard globs (`*`, `?`) and plain substring matching.
///
/// Examples:
/// - `*://*.doubleclick.net/*` (matches both subdomains and apex `doubleclick.net`)
/// - `*.png`
/// - `analytics.example.com` (plain substring when no `*` or `?` is present)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrlPattern {
    pattern: String,
}

impl UrlPattern {
    /// Construct a new [`UrlPattern`].
    pub fn new(pattern: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
        }
    }

    /// Underlying pattern string.
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// Return `true` if `url` matches this pattern.
    pub fn matches(&self, url: &str) -> bool {
        if self.pattern.is_empty() {
            return false;
        }

        if !self.pattern.contains('*') && !self.pattern.contains('?') {
            return url
                .to_ascii_lowercase()
                .contains(&self.pattern.to_ascii_lowercase());
        }

        if glob_match(&self.pattern, url) {
            return true;
        }

        // Browser match-pattern ergonomics: `*://*.example.com/*` also matches
        // the apex host `*://example.com/*` without matching `notexample.com`.
        if self.pattern.contains("://*.") {
            let apex_pattern = self.pattern.replacen("://*.", "://", 1);
            return glob_match(&apex_pattern, url);
        }

        false
    }
}

impl From<&str> for UrlPattern {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for UrlPattern {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// Rule that blocks matching requests before they hit the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockRule {
    /// URL pattern to match.
    pub pattern: UrlPattern,
    /// Optional resource kind filter; empty matches all [`ResourceKind`] variants.
    #[serde(default)]
    pub resource_kinds: Vec<ResourceKind>,
    /// Reason string returned in [`InterceptDecision::Block`].
    pub reason: String,
}

impl BlockRule {
    /// Create a block rule applying to all resource kinds.
    pub fn new(pattern: impl Into<UrlPattern>, reason: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            resource_kinds: Vec::new(),
            reason: reason.into(),
        }
    }

    /// Create a block rule restricted to specific [`ResourceKind`]s.
    pub fn for_kinds(
        pattern: impl Into<UrlPattern>,
        resource_kinds: Vec<ResourceKind>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            pattern: pattern.into(),
            resource_kinds,
            reason: reason.into(),
        }
    }

    /// Return `true` if this rule matches `url` and `kind`.
    pub fn matches(&self, url: &str, kind: ResourceKind) -> bool {
        let kind_ok = self.resource_kinds.is_empty() || self.resource_kinds.contains(&kind);
        kind_ok && self.pattern.matches(url)
    }
}

/// Synthetic HTTP response returned by a mock interception rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockResponse {
    /// HTTP status code (e.g. `200`, `404`).
    pub status: u16,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response payload bytes.
    pub body: Vec<u8>,
}

impl MockResponse {
    /// Construct a [`MockResponse`] with explicit status, headers, and body bytes.
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    /// Convenience constructor for a `text/plain; charset=utf-8` mock response.
    pub fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![(
                "content-type".to_string(),
                "text/plain; charset=utf-8".to_string(),
            )],
            body: body.into().into_bytes(),
        }
    }

    /// Convenience constructor for an `application/json` mock response.
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.into().into_bytes(),
        }
    }
}

/// Rule that fulfills matching requests with a synthetic [`MockResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockRule {
    /// URL pattern to match.
    pub pattern: UrlPattern,
    /// Optional resource kind filter; empty matches all [`ResourceKind`] variants.
    #[serde(default)]
    pub resource_kinds: Vec<ResourceKind>,
    /// Synthetic response returned on match.
    pub response: MockResponse,
}

impl MockRule {
    /// Create a mock rule applying to all resource kinds.
    pub fn new(pattern: impl Into<UrlPattern>, response: MockResponse) -> Self {
        Self {
            pattern: pattern.into(),
            resource_kinds: Vec::new(),
            response,
        }
    }

    /// Create a mock rule restricted to specific [`ResourceKind`]s.
    pub fn for_kinds(
        pattern: impl Into<UrlPattern>,
        resource_kinds: Vec<ResourceKind>,
        response: MockResponse,
    ) -> Self {
        Self {
            pattern: pattern.into(),
            resource_kinds,
            response,
        }
    }

    /// Return `true` if this rule matches `url` and `kind`.
    pub fn matches(&self, url: &str, kind: ResourceKind) -> bool {
        let kind_ok = self.resource_kinds.is_empty() || self.resource_kinds.contains(&kind);
        kind_ok && self.pattern.matches(url)
    }
}

/// Outcome of evaluating a request against [`NetworkInterceptor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterceptDecision {
    /// Permit the request to proceed to the network/cache normally.
    Allow,
    /// Abort the request with the supplied human-readable reason.
    Block(String),
    /// Fulfill the request locally with a synthetic [`MockResponse`].
    Mock(MockResponse),
}

/// Evaluates outgoing requests against registered block and mock rules.
///
/// Block rules are evaluated first (in insertion order), followed by mock rules
/// (in insertion order). Unmatched requests return [`InterceptDecision::Allow`].
#[derive(Debug, Clone, Default)]
pub struct NetworkInterceptor {
    block_rules: Vec<BlockRule>,
    mock_rules: Vec<MockRule>,
}

impl NetworkInterceptor {
    /// Create an empty [`NetworkInterceptor`] with no rules.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a [`BlockRule`].
    pub fn add_block_rule(&mut self, rule: BlockRule) {
        self.block_rules.push(rule);
    }

    /// Convenience helper to block any resource matching `pattern`.
    pub fn block_url(&mut self, pattern: impl Into<UrlPattern>, reason: impl Into<String>) {
        self.add_block_rule(BlockRule::new(pattern, reason));
    }

    /// Register a [`MockRule`].
    pub fn add_mock_rule(&mut self, rule: MockRule) {
        self.mock_rules.push(rule);
    }

    /// Convenience helper to mock any resource matching `pattern`.
    pub fn mock_url(&mut self, pattern: impl Into<UrlPattern>, response: MockResponse) {
        self.add_mock_rule(MockRule::new(pattern, response));
    }

    /// Inspect registered block rules.
    pub fn block_rules(&self) -> &[BlockRule] {
        &self.block_rules
    }

    /// Inspect registered mock rules.
    pub fn mock_rules(&self) -> &[MockRule] {
        &self.mock_rules
    }

    /// Remove all registered block rules.
    pub fn clear_block_rules(&mut self) {
        self.block_rules.clear();
    }

    /// Remove all registered mock rules.
    pub fn clear_mock_rules(&mut self) {
        self.mock_rules.clear();
    }

    /// Remove all block and mock rules.
    pub fn clear(&mut self) {
        self.block_rules.clear();
        self.mock_rules.clear();
    }

    /// Decide whether a request for `(url, kind)` should be allowed, blocked, or mocked.
    pub fn decide(&self, url: &str, kind: ResourceKind) -> InterceptDecision {
        for rule in &self.block_rules {
            if rule.matches(url, kind) {
                return InterceptDecision::Block(rule.reason.clone());
            }
        }

        for rule in &self.mock_rules {
            if rule.matches(url, kind) {
                return InterceptDecision::Mock(rule.response.clone());
            }
        }

        InterceptDecision::Allow
    }
}

/// Captured network request/response entry stored inside [`NetworkLog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkEntry {
    /// Monotonically increasing identifier assigned by [`NetworkLog::record`].
    pub id: u64,
    /// HTTP method (e.g. `"GET"`, `"POST"`).
    pub method: String,
    /// Full request URL.
    pub url: String,
    /// Classified resource kind.
    pub resource_kind: ResourceKind,
    /// HTTP status code (`None` when blocked or aborted before a response).
    pub status: Option<u16>,
    /// Outgoing request headers.
    pub request_headers: Vec<(String, String)>,
    /// Incoming response headers.
    pub response_headers: Vec<(String, String)>,
    /// Response MIME type (e.g. `"application/json"`), if known.
    pub mime_type: Option<String>,
    /// Request/response round-trip duration in milliseconds.
    pub duration_ms: u64,
    /// `true` if the request was blocked by interception or policy.
    pub blocked: bool,
    /// Captured response body bytes (capped at `max_body_bytes` by [`NetworkLog`]).
    pub body: Option<Vec<u8>>,
}

/// Bounded ring buffer capturing network activity for inspection and AX tooling.
#[derive(Debug, Clone)]
pub struct NetworkLog {
    entries: VecDeque<NetworkEntry>,
    max_entries: usize,
    max_body_bytes: usize,
    next_id: u64,
}

impl Default for NetworkLog {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkLog {
    /// Create a [`NetworkLog`] with default limits
    /// ([`DEFAULT_MAX_LOG_ENTRIES`] entries, [`DEFAULT_MAX_BODY_BYTES`] body cap).
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_LOG_ENTRIES, DEFAULT_MAX_BODY_BYTES)
    }

    /// Create a [`NetworkLog`] with explicit entry-count and per-body byte caps.
    pub fn with_limits(max_entries: usize, max_body_bytes: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_entries.min(DEFAULT_MAX_LOG_ENTRIES)),
            max_entries,
            max_body_bytes,
            next_id: 1,
        }
    }

    /// Maximum number of entries retained in the ring buffer.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Maximum captured body byte size per entry.
    pub fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    /// Append a [`NetworkEntry`] to the ring buffer, assigning a unique `id` and
    /// truncating `body` to `max_body_bytes`. Evicts the oldest entry when full.
    pub fn record(&mut self, mut entry: NetworkEntry) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        entry.id = id;

        if let Some(ref mut body) = entry.body {
            body.truncate(self.max_body_bytes);
        }

        if self.max_entries == 0 {
            return id;
        }

        while self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
        id
    }

    /// List captured entries matching optional URL substring, HTTP status, and count limit.
    pub fn list(
        &self,
        filter_url_contains: Option<&str>,
        status_filter: Option<u16>,
        limit: Option<usize>,
    ) -> Vec<&NetworkEntry> {
        let needle = filter_url_contains.map(str::to_ascii_lowercase);
        let iter = self.entries.iter().filter(|entry| {
            let url_ok = match &needle {
                Some(n) => entry.url.to_ascii_lowercase().contains(n.as_str()),
                None => true,
            };
            let status_ok = match status_filter {
                Some(code) => entry.status == Some(code),
                None => true,
            };
            url_ok && status_ok
        });

        match limit {
            Some(max) => iter.take(max).collect(),
            None => iter.collect(),
        }
    }

    /// Look up a single captured entry by its `id`.
    pub fn get(&self, id: u64) -> Option<&NetworkEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Return the captured response body bytes for `id`, if present.
    pub fn get_body(&self, id: u64) -> Option<&[u8]> {
        self.get(id).and_then(|entry| entry.body.as_deref())
    }

    /// Number of entries currently retained in the log.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries are currently retained.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Discard all retained entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Linear-time wildcard glob matcher supporting `*` (zero or more chars) and
/// `?` (any single char), comparing ASCII case-insensitively.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}
