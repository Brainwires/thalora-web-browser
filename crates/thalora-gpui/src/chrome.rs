//! GPUI browser chrome and multi-tab window state.
//!
//! Manages tab lifecycle, omnibox URL/search resolution, history/bookmark
//! autocomplete, zoom clamping, find-in-page navigation, and browser UI panel
//! toggles (reader mode, DevTools drawer, downloads shelf, bookmarks bar).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thalora_net::{Bookmark, HistoryItem};

/// Minimum allowed page zoom factor (50%).
pub const MIN_ZOOM: f32 = 0.5;
/// Maximum allowed page zoom factor (300%).
pub const MAX_ZOOM: f32 = 3.0;
/// Default zoom increment/decrement step (10%).
pub const ZOOM_STEP: f32 = 0.1;
/// Default search engine URL template used when none is provided.
pub const DEFAULT_SEARCH_ENGINE_TEMPLATE: &str = "https://duckduckgo.com/?q={query}";

/// Unique identifier for a browser tab within a [`BrowserWindowState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// Live state for a single browser tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    pub id: TabId,
    pub title: String,
    pub url: String,
    pub is_loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom: f32,
    pub pinned: bool,
    pub reader_mode: bool,
    pub find_query: Option<String>,
    pub find_matches: usize,
    pub active_match_index: usize,
    pub agent_active: bool,
}

impl TabState {
    fn new(id: TabId, url: String) -> Self {
        let title = if url.is_empty() || url == "about:blank" {
            "New Tab".to_string()
        } else {
            url.clone()
        };
        Self {
            id,
            title,
            url,
            is_loading: false,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            pinned: false,
            reader_mode: false,
            find_query: None,
            find_matches: 0,
            active_match_index: 0,
            agent_active: false,
        }
    }
}

/// Source classification for an [`OmniboxSuggestion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SuggestionKind {
    History,
    Bookmark,
    Search,
}

/// A single omnibox dropdown suggestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OmniboxSuggestion {
    pub title: String,
    pub url: String,
    pub kind: SuggestionKind,
}

/// Top-level browser window chrome state (tabs, omnibox, panels, zoom, find).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BrowserWindowState {
    tabs: Vec<TabState>,
    active_tab_id: Option<TabId>,
    next_tab_id: u64,
    pub search_engine_template: String,
    pub devtools_open: bool,
    pub downloads_shelf_open: bool,
    pub bookmarks_bar_visible: bool,
}

impl Default for BrowserWindowState {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserWindowState {
    /// Creates an empty browser window state with default chrome settings.
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab_id: None,
            next_tab_id: 1,
            search_engine_template: DEFAULT_SEARCH_ENGINE_TEMPLATE.to_string(),
            devtools_open: false,
            downloads_shelf_open: false,
            bookmarks_bar_visible: true,
        }
    }

    /// Opens a new tab navigated to `url`, activates it, and returns its [`TabId`].
    pub fn open_tab(&mut self, url: impl Into<String>) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        let tab = TabState::new(id, url.into());
        self.tabs.push(tab);
        self.active_tab_id = Some(id);
        id
    }

    /// Closes the tab with `id`, returning `true` if it existed.
    ///
    /// If the closed tab was active, focus moves to an adjacent remaining tab
    /// (or `None` when the last tab is closed).
    pub fn close_tab(&mut self, id: TabId) -> bool {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        self.tabs.remove(pos);
        if self.active_tab_id == Some(id) {
            if self.tabs.is_empty() {
                self.active_tab_id = None;
            } else {
                let next_pos = pos.min(self.tabs.len() - 1);
                self.active_tab_id = Some(self.tabs[next_pos].id);
            }
        }
        true
    }

    /// Switches active focus to `id`, returning `true` if the tab exists.
    pub fn switch_tab(&mut self, id: TabId) -> bool {
        if self.tabs.iter().any(|t| t.id == id) {
            self.active_tab_id = Some(id);
            true
        } else {
            false
        }
    }

    /// Duplicates `id` immediately after the original tab and activates the copy.
    pub fn duplicate_tab(&mut self, id: TabId) -> Option<TabId> {
        let pos = self.tabs.iter().position(|t| t.id == id)?;
        let original = self.tabs[pos].clone();
        let new_id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        let mut copy = original;
        copy.id = new_id;
        copy.pinned = false;
        copy.agent_active = false;
        self.tabs.insert(pos + 1, copy);
        self.active_tab_id = Some(new_id);
        Some(new_id)
    }

    /// Toggles the pinned state of `id`, keeping pinned tabs grouped at the
    /// start of the tab strip. Returns the new pinned state if found.
    pub fn toggle_pin(&mut self, id: TabId) -> Option<bool> {
        let tab = self.tabs.iter_mut().find(|t| t.id == id)?;
        tab.pinned = !tab.pinned;
        let new_state = tab.pinned;
        self.tabs.sort_by_key(|t| !t.pinned);
        Some(new_state)
    }

    /// Returns the currently active tab, if any.
    pub fn active_tab(&self) -> Option<&TabState> {
        let active = self.active_tab_id?;
        self.tabs.iter().find(|t| t.id == active)
    }

    /// Returns a mutable reference to the currently active tab, if any.
    pub fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        let active = self.active_tab_id?;
        self.tabs.iter_mut().find(|t| t.id == active)
    }

    /// Returns the active [`TabId`], if any.
    pub fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab_id
    }

    /// Returns all open tabs in tab-strip order.
    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    /// Looks up a tab by [`TabId`].
    pub fn tab(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// Looks up a mutable tab by [`TabId`].
    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Resolves raw omnibox user input into a navigable URL or search query URL.
    pub fn resolve_omnibox_input(input: &str, search_engine_template: &str) -> String {
        resolve_omnibox_input(input, search_engine_template)
    }

    /// Produces ranked omnibox autocomplete suggestions from `history` and
    /// `bookmarks` (plus a search fallback), capped at `limit`.
    pub fn autocomplete(
        query: &str,
        history: &[HistoryItem],
        bookmarks: &[Bookmark],
        limit: usize,
    ) -> Vec<OmniboxSuggestion> {
        autocomplete(query, history, bookmarks, limit)
    }

    /// Sets the active tab's zoom factor, clamped to `0.5..=3.0`.
    pub fn set_zoom(&mut self, zoom: f32) -> Option<f32> {
        let tab = self.active_tab_mut()?;
        let clamped = if zoom.is_finite() {
            zoom.clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            1.0
        };
        tab.zoom = clamped;
        Some(clamped)
    }

    /// Increases the active tab's zoom by one step (`0.1`), clamped to `3.0`.
    pub fn zoom_in(&mut self) -> Option<f32> {
        let current = self.active_tab()?.zoom;
        let next = ((current + ZOOM_STEP) * 100.0).round() / 100.0;
        self.set_zoom(next)
    }

    /// Decreases the active tab's zoom by one step (`0.1`), clamped to `0.5`.
    pub fn zoom_out(&mut self) -> Option<f32> {
        let current = self.active_tab()?.zoom;
        let next = ((current - ZOOM_STEP) * 100.0).round() / 100.0;
        self.set_zoom(next)
    }

    /// Resets the active tab's zoom to `1.0` (100%).
    pub fn reset_zoom(&mut self) -> Option<f32> {
        self.set_zoom(1.0)
    }

    /// Runs a case-insensitive find-in-page search against `text` for the active
    /// tab and returns the total number of non-overlapping matches.
    pub fn find_in_page(&mut self, query: &str, text: &str) -> usize {
        if query.is_empty() {
            self.clear_find();
            return 0;
        }
        let needle = query.to_lowercase();
        let haystack = text.to_lowercase();
        let count = haystack.matches(&needle).count();

        if let Some(tab) = self.active_tab_mut() {
            tab.find_query = Some(query.to_string());
            tab.find_matches = count;
            tab.active_match_index = 0;
        }
        count
    }

    /// Advances to the next find-in-page match on the active tab (wrapping around).
    pub fn find_next(&mut self) -> Option<usize> {
        let tab = self.active_tab_mut()?;
        if tab.find_matches == 0 {
            return None;
        }
        tab.active_match_index = (tab.active_match_index + 1) % tab.find_matches;
        Some(tab.active_match_index)
    }

    /// Moves to the previous find-in-page match on the active tab (wrapping around).
    pub fn find_prev(&mut self) -> Option<usize> {
        let tab = self.active_tab_mut()?;
        if tab.find_matches == 0 {
            return None;
        }
        tab.active_match_index = (tab.active_match_index + tab.find_matches - 1) % tab.find_matches;
        Some(tab.active_match_index)
    }

    /// Clears the active tab's find-in-page query and match counters.
    pub fn clear_find(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            tab.find_query = None;
            tab.find_matches = 0;
            tab.active_match_index = 0;
        }
    }

    /// Toggles reader mode on the active tab, returning the new state.
    pub fn toggle_reader_mode(&mut self) -> Option<bool> {
        let tab = self.active_tab_mut()?;
        tab.reader_mode = !tab.reader_mode;
        Some(tab.reader_mode)
    }

    /// Toggles the DevTools drawer open/closed and returns the new state.
    pub fn toggle_devtools(&mut self) -> bool {
        self.devtools_open = !self.devtools_open;
        self.devtools_open
    }

    /// Toggles the downloads shelf open/closed and returns the new state.
    pub fn toggle_downloads_shelf(&mut self) -> bool {
        self.downloads_shelf_open = !self.downloads_shelf_open;
        self.downloads_shelf_open
    }

    /// Toggles bookmarks bar visibility and returns the new state.
    pub fn toggle_bookmarks_bar(&mut self) -> bool {
        self.bookmarks_bar_visible = !self.bookmarks_bar_visible;
        self.bookmarks_bar_visible
    }
}

/// Resolves raw omnibox input into a navigable URL:
/// - Full URLs (`https://...`, `http://...`, `about:...`, `file://...`, etc.) are kept intact.
/// - `localhost`, IPv4, and bracketed IPv6 hosts default to `http://`.
/// - Domain-like inputs (`example.com`, `docs.rs/serde`) default to `https://`.
/// - Everything else is percent-encoded into `search_engine_template`.
pub fn resolve_omnibox_input(input: &str, search_engine_template: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return "about:blank".to_string();
    }

    if has_explicit_scheme(trimmed) {
        return trimmed.to_string();
    }

    if !trimmed.chars().any(char::is_whitespace) {
        if is_localhost_or_ip(trimmed) {
            return format!("http://{trimmed}");
        }
        if is_domain_like(trimmed) {
            return format!("https://{trimmed}");
        }
    }

    let template = if search_engine_template.trim().is_empty() {
        DEFAULT_SEARCH_ENGINE_TEMPLATE
    } else {
        search_engine_template
    };
    let encoded = percent_encode_query(trimmed);
    if template.contains("{query}") {
        template.replace("{query}", &encoded)
    } else if template.contains("%s") {
        template.replace("%s", &encoded)
    } else {
        format!("{template}{encoded}")
    }
}

/// Generates ranked omnibox autocomplete suggestions from `bookmarks` and
/// `history`, plus a fallback search suggestion when space permits.
pub fn autocomplete(
    query: &str,
    history: &[HistoryItem],
    bookmarks: &[Bookmark],
    limit: usize,
) -> Vec<OmniboxSuggestion> {
    if limit == 0 {
        return Vec::new();
    }

    let trimmed = query.trim();
    let needle = trimmed.to_ascii_lowercase();

    struct Scored {
        score: u64,
        suggestion: OmniboxSuggestion,
    }

    let mut candidates: Vec<Scored> = Vec::new();

    for bm in bookmarks {
        if let Some(base) = match_score(&needle, &bm.title, &bm.url) {
            candidates.push(Scored {
                score: base + 1_000,
                suggestion: OmniboxSuggestion {
                    title: bm.title.clone(),
                    url: bm.url.clone(),
                    kind: SuggestionKind::Bookmark,
                },
            });
        }
    }

    for item in history {
        if let Some(base) = match_score(&needle, &item.title, &item.url) {
            let visits_bonus = item.visit_count.min(500);
            candidates.push(Scored {
                score: base + visits_bonus,
                suggestion: OmniboxSuggestion {
                    title: item.title.clone(),
                    url: item.url.clone(),
                    kind: SuggestionKind::History,
                },
            });
        }
    }

    candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.suggestion.url.cmp(&b.suggestion.url))
    });

    let mut seen_urls = HashSet::new();
    let mut results = Vec::with_capacity(limit);
    for c in candidates {
        if results.len() >= limit {
            break;
        }
        if seen_urls.insert(c.suggestion.url.clone()) {
            results.push(c.suggestion);
        }
    }

    if !trimmed.is_empty() && results.len() < limit {
        let search_url = resolve_omnibox_input(trimmed, DEFAULT_SEARCH_ENGINE_TEMPLATE);
        if seen_urls.insert(search_url.clone()) {
            results.push(OmniboxSuggestion {
                title: format!("Search for \"{trimmed}\""),
                url: search_url,
                kind: SuggestionKind::Search,
            });
        }
    }

    results
}

fn match_score(needle: &str, title: &str, url: &str) -> Option<u64> {
    if needle.is_empty() {
        return Some(10);
    }
    let title_lower = title.to_ascii_lowercase();
    let url_lower = url.to_ascii_lowercase();
    let stripped_url = url_lower
        .strip_prefix("https://")
        .or_else(|| url_lower.strip_prefix("http://"))
        .unwrap_or(&url_lower);

    if stripped_url.starts_with(needle) || url_lower.starts_with(needle) {
        Some(400)
    } else if title_lower.starts_with(needle) {
        Some(300)
    } else if url_lower.contains(needle) {
        Some(200)
    } else if title_lower.contains(needle) {
        Some(100)
    } else {
        None
    }
}

fn has_explicit_scheme(s: &str) -> bool {
    if let Some(idx) = s.find("://") {
        let scheme = &s[..idx];
        return !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    }
    let lower = s.to_ascii_lowercase();
    lower.starts_with("about:")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
        || lower.starts_with("javascript:")
        || lower.starts_with("blob:")
}

fn extract_host_authority(s: &str) -> &str {
    let end = s.find(['/', '?', '#']).unwrap_or(s.len());
    &s[..end]
}

fn is_localhost_or_ip(s: &str) -> bool {
    let authority = extract_host_authority(s);
    if authority.is_empty() {
        return false;
    }

    // Bracketed IPv6 literal, e.g. [::1] or [::1]:8080
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            let after = &rest[close + 1..];
            return after.is_empty()
                || after
                    .strip_prefix(':')
                    .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        }
        return false;
    }

    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }

    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }

    // IPv4 address check (4 decimal octets 0..=255)
    let octets: Vec<&str> = host.split('.').collect();
    octets.len() == 4 && octets.iter().all(|o| o.parse::<u8>().is_ok())
}

fn is_domain_like(s: &str) -> bool {
    let authority = extract_host_authority(s);
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }

    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }

    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }

    let all_labels_valid = labels.iter().all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !all_labels_valid {
        return false;
    }

    let tld = labels[labels.len() - 1];
    tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push(hex_digit(byte >> 4));
                out.push(hex_digit(byte & 0x0f));
            }
        }
    }
    out
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'A' + (nibble - 10)) as char,
    }
}
