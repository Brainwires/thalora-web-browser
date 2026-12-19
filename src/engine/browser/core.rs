use crate::engine::browser::scraper::WebScraper;
use crate::engine::browser::types::{
    AuthContext, BrowserStorage, HistoryEntry, NavigationHistory, NavigationMode, ResourceCache,
};
use crate::engine::browser::{FormAnalyzer, FormInfo, PageDom};
use anyhow::Result;
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, HeaderMap, HeaderValue, REFERER,
    UPGRADE_INSECURE_REQUESTS, USER_AGENT,
};
use reqwest_cookie_store::CookieStoreMutex;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[allow(dead_code)]
pub struct HeadlessWebBrowser {
    pub(super) client: reqwest::Client,
    pub(super) cookie_store: Arc<CookieStoreMutex>,
    /// The current page: its live document and URL.
    pub(super) page: PageDom,
    pub(super) auth_context: AuthContext,
    pub(super) storage: BrowserStorage,
    pub(super) history: NavigationHistory,
    pub(super) scraper: WebScraper,
    pub(super) form_analyzer: FormAnalyzer,
    pub(super) analyzed_forms: Vec<FormInfo>,
    /// External stylesheets fetched from <link rel="stylesheet"> tags
    pub(super) external_stylesheets: Vec<String>,
    /// Controls whether artificial anti-bot delays are applied during navigation
    pub(super) navigation_mode: NavigationMode,
    /// In-memory cache for fetched stylesheets and scripts
    pub(super) resource_cache: ResourceCache,
    /// When true, bypass the resource cache (used during reload)
    pub(super) bypass_cache: bool,
    /// Parsed Content-Security-Policy for the current page
    pub(super) csp_policy: Option<super::navigation::csp::CspPolicy>,
    /// Parsed Permissions-Policy for the current page
    pub(super) permissions_policy: Option<super::navigation::csp::PermissionsPolicy>,
    /// HSTS store for upgrading HTTP to HTTPS
    pub(super) hsts_store: super::navigation::hsts::HstsStore,
    /// Referrer-Policy for the current page (e.g., "strict-origin-when-cross-origin")
    pub(super) referrer_policy: Option<String>,
    /// X-Content-Type-Options nosniff flag for the current page
    pub(super) nosniff: bool,
    /// Element refs issued by the last `snapshot()` of this page.
    pub(super) snapshot_refs: super::snapshot::RefTable,
    /// Nested `<iframe>` child documents for the current page.
    pub(super) frames: super::frames::FrameTree,
    /// Whether pages run JavaScript, and with which limits.
    pub(super) js_settings: super::page_js::JsSettings,
    /// Live DOM rendering engine (CSS Cascade 5, Taffy layout, DisplayList, rasterizer).
    pub(super) render_engine: thalora_render::RenderEngine,
    /// Current viewport dimensions and color scheme for media queries & layout.
    pub(super) viewport_width: f32,
    pub(super) viewport_height: f32,
    pub(super) dark_mode: bool,
    /// Network request/response ring buffer for AX inspection and CDP.
    pub(super) network_log: thalora_net::NetworkLog,
    /// URL block/mock rules for ads, images, fonts, and deterministic testing.
    pub(super) network_interceptor: thalora_net::NetworkInterceptor,
    /// Safe download manager for `Content-Disposition: attachment` responses.
    pub(super) download_manager: Option<thalora_net::DownloadManager>,
    /// Active OS sandbox policy for page worker processes.
    pub(super) sandbox_policy: thalora_sandbox::SandboxPolicy,
}

impl HeadlessWebBrowser {
    pub fn new() -> Rc<Mutex<Self>> {
        // Create shared cookie store for cookie management
        let cookie_store = Arc::new(CookieStoreMutex::new(
            reqwest_cookie_store::CookieStore::default(),
        ));

        // Configure client with enhanced stealth capabilities
        // Use centralized USER_AGENT constant for consistency
        let client = reqwest::Client::builder()
            // SSRF: only connect to public addresses, re-check redirects
            .dns_resolver(Arc::new(
                crate::engine::security::ssrf::http::PublicOnlyResolver,
            ))
            .redirect(crate::engine::security::ssrf::http::redirect_policy())
            .cookie_provider(Arc::clone(&cookie_store))
            .timeout(std::time::Duration::from_secs(30))
            .user_agent(super::USER_AGENT)
            .gzip(true)
            .brotli(true)
            .deflate(true)
            // Let reqwest negotiate HTTP/2 via ALPN naturally - http2_prior_knowledge() can cause connection failures
            .http2_adaptive_window(true)
            .tcp_keepalive(std::time::Duration::from_secs(60))
            .tcp_nodelay(true)
            .build()
            .expect("Failed to create HTTP client");

        let auth_context = AuthContext {
            cookies: HashMap::new(),
            auth_headers: HashMap::new(),
            csrf_tokens: HashMap::new(),
        };

        let storage = BrowserStorage::default();

        let history = NavigationHistory {
            entries: Vec::new(),
            current_index: 0,
        };

        let scraper = WebScraper::new();
        let form_analyzer = FormAnalyzer::new();

        let browser = Self {
            client,
            cookie_store,
            page: PageDom::new(),
            auth_context,
            storage,
            history,
            scraper,
            form_analyzer,
            analyzed_forms: Vec::new(),
            external_stylesheets: Vec::new(),
            navigation_mode: NavigationMode::default(),
            resource_cache: ResourceCache::default(),
            bypass_cache: false,
            csp_policy: None,
            permissions_policy: None,
            hsts_store: super::navigation::hsts::HstsStore::new(),
            referrer_policy: None,
            nosniff: false,
            snapshot_refs: Default::default(),
            frames: super::frames::FrameTree::new(),
            js_settings: super::page_js::JsSettings::from_env(),
            render_engine: thalora_render::RenderEngine::new(),
            viewport_width: 1280.0,
            viewport_height: 800.0,
            dark_mode: false,
            network_log: thalora_net::NetworkLog::new(),
            network_interceptor: thalora_net::NetworkInterceptor::new(),
            download_manager: thalora_net::DownloadManager::new(
                std::env::temp_dir().join("thalora-downloads"),
            )
            .ok(),
            sandbox_policy: thalora_sandbox::SandboxPolicy::page_worker(),
        };

        Rc::new(Mutex::new(browser))
    }

    pub fn get_current_url(&self) -> Option<String> {
        self.page.url().map(str::to_string)
    }

    /// The current page serialized as HTML (empty if no page is loaded).
    /// Reflects what page scripts did to the document and, on a static
    /// page, form interaction (typed values, checked boxes, selected
    /// options); on a page running JavaScript, typed values are the
    /// controls' live state, not markup. Never includes filled secrets.
    pub fn get_current_content(&self) -> String {
        self.page.to_html()
    }

    /// The current page's live document. Read it on the browser thread with
    /// [`PageDom::with_doc`] instead of serializing it where possible.
    pub fn page(&self) -> &PageDom {
        &self.page
    }

    pub fn get_history(&self) -> &NavigationHistory {
        &self.history
    }

    pub fn get_storage_data(&self) -> (HashMap<String, String>, HashMap<String, String>) {
        (
            self.storage.local_storage.clone(),
            self.storage.session_storage.clone(),
        )
    }

    pub fn get_chrome_headers(&self, url: &str) -> reqwest::header::HeaderMap {
        self.create_standard_browser_headers(url)
    }

    pub fn get_storage_mut(&mut self) -> &mut BrowserStorage {
        &mut self.storage
    }

    /// Get analyzed forms from the current page
    pub fn get_analyzed_forms(&self) -> &[FormInfo] {
        &self.analyzed_forms
    }

    /// Get forms that open new windows
    pub fn get_new_window_forms(&self) -> Vec<&FormInfo> {
        self.analyzed_forms
            .iter()
            .filter(|f| f.opens_new_window)
            .collect()
    }

    /// Get external stylesheets fetched from <link rel="stylesheet"> tags
    pub fn get_external_stylesheets(&self) -> &[String] {
        &self.external_stylesheets
    }

    /// Set the navigation mode (Interactive for GUI, Stealth for MCP/headless)
    pub fn set_navigation_mode(&mut self, mode: NavigationMode) {
        self.navigation_mode = mode;
    }

    /// Get the current navigation mode
    pub fn get_navigation_mode(&self) -> NavigationMode {
        self.navigation_mode
    }

    /// Find form information by submit button selector
    pub fn find_form_by_submit_button(&self, button_selector: &str) -> Option<FormInfo> {
        self.page
            .with_doc(|doc| {
                self.form_analyzer
                    .find_form_by_submit_button(doc, button_selector)
            })
            .ok()
            .flatten()
    }

    pub(super) fn add_to_history(&mut self, url: String, title: String) {
        let entry = HistoryEntry {
            url,
            title,
            timestamp: Instant::now(),
        };

        // Remove any entries after current index (when navigating back then to a new page)
        self.history
            .entries
            .truncate(self.history.current_index + 1);
        self.history.entries.push(entry);
        self.history.current_index = self.history.entries.len() - 1;
    }

    pub fn can_go_back(&self) -> bool {
        self.history.current_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.current_index < self.history.entries.len().saturating_sub(1)
    }

    /// Whether pages run JavaScript, and with which limits (from the
    /// environment by default, see [`JsSettings`](super::page_js::JsSettings)).
    pub fn js_settings(&self) -> &super::page_js::JsSettings {
        &self.js_settings
    }

    /// Change the JavaScript settings. They apply from the next page load.
    pub fn js_settings_mut(&mut self) -> &mut super::page_js::JsSettings {
        &mut self.js_settings
    }

    /// Run page scripts or not, from the next page load. Off, pages are the
    /// static HTML the server sent.
    pub fn set_javascript_enabled(&mut self, enabled: bool) {
        self.js_settings.enabled = enabled;
    }

    /// Execute JavaScript in the page and return the result as a string: a
    /// string result as it is, anything else as JSON text (see
    /// [`evaluate_javascript`](Self::evaluate_javascript)).
    pub async fn execute_javascript(&mut self, js_code: &str) -> Result<String> {
        Ok(match self.evaluate_javascript(js_code).await? {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        })
    }

    /// Current media context for CSS cascade & layout.
    pub fn media_context(&self) -> thalora_render::MediaContext {
        thalora_render::MediaContext {
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
            dark_mode: self.dark_mode,
            device_pixel_ratio: 1.0,
        }
    }

    /// Update viewport dimensions (CSS pixels).
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.viewport_width = width.max(1.0);
        self.viewport_height = height.max(1.0);
    }

    /// Toggle `prefers-color-scheme: dark`.
    pub fn set_dark_mode(&mut self, dark: bool) {
        self.dark_mode = dark;
    }

    /// Access child `<iframe>` documents tracked for the current page.
    pub fn frames(&self) -> &super::frames::FrameTree {
        &self.frames
    }

    /// Mutable access to child `<iframe>` documents tracked for the current page.
    pub fn frames_mut(&mut self) -> &mut super::frames::FrameTree {
        &mut self.frames
    }

    /// Re-discover `<iframe>` elements from the current live document.
    pub fn refresh_frames(&mut self) {
        let base_url = self.get_current_url();
        let frames = &mut self.frames;
        self.page.with_doc(|doc| {
            frames.discover_from_document(doc, base_url.as_deref());
        });
    }

    /// Access captured network activity for this session.
    pub fn network_log(&self) -> &thalora_net::NetworkLog {
        &self.network_log
    }

    /// Mutable access to captured network activity.
    pub fn network_log_mut(&mut self) -> &mut thalora_net::NetworkLog {
        &mut self.network_log
    }

    /// Access URL block/mock interception rules.
    pub fn network_interceptor(&self) -> &thalora_net::NetworkInterceptor {
        &self.network_interceptor
    }

    /// Mutable access to URL block/mock interception rules.
    pub fn network_interceptor_mut(&mut self) -> &mut thalora_net::NetworkInterceptor {
        &mut self.network_interceptor
    }

    /// Access the download manager, if initialized.
    pub fn download_manager(&self) -> Option<&thalora_net::DownloadManager> {
        self.download_manager.as_ref()
    }

    /// Mutable access to the download manager.
    pub fn download_manager_mut(&mut self) -> Option<&mut thalora_net::DownloadManager> {
        self.download_manager.as_mut()
    }

    /// Active sandbox policy for isolated page workers.
    pub fn sandbox_policy(&self) -> &thalora_sandbox::SandboxPolicy {
        &self.sandbox_policy
    }

    /// Mutable access to the render engine (e.g. decoded image cache or scroll offsets).
    pub fn render_engine_mut(&mut self) -> &mut thalora_render::RenderEngine {
        &mut self.render_engine
    }

    /// Compute layout directly over the live `thalora_dom::Document` and hit-test `(x, y)`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<thalora_render::HitResult> {
        if self.page.is_empty() {
            return None;
        }
        let media = self.media_context();
        self.page.with_doc(|doc| {
            let tree = self
                .render_engine
                .layout(doc, &self.external_stylesheets, media);
            thalora_render::hit_test(&tree, x, y)
        })
    }

    /// Render the current page directly from the live `thalora_dom::Document` to PNG
    /// (with decoded images and optional Set-of-Mark `[eN]` ref annotations).
    pub fn screenshot_png(
        &mut self,
        options: crate::engine::renderer::paint::ScreenshotOptions,
    ) -> Result<Vec<u8>> {
        if self.page.is_empty() {
            return Err(anyhow::anyhow!("No page loaded. Navigate to a page first."));
        }
        let page_key = self.page.version_key();
        if options.annotate_refs && self.snapshot_refs.entries(&page_key).is_empty() {
            let _ = self.snapshot(super::snapshot::SnapshotOptions::default(), None);
        }
        let media = thalora_render::MediaContext {
            viewport_width: options.width as f32,
            viewport_height: options.height as f32,
            dark_mode: self.dark_mode,
            device_pixel_ratio: 1.0,
        };
        let ref_entries = if options.annotate_refs {
            self.snapshot_refs.entries(&page_key)
        } else {
            Vec::new()
        };
        let render_engine = &self.render_engine;
        let external_css = &self.external_stylesheets;
        self.page.with_doc(|doc| {
            let layout = render_engine.layout(doc, external_css, media);
            let annotations: Vec<thalora_render::RefAnnotation> = ref_entries
                .into_iter()
                .filter_map(|(label, node)| {
                    layout
                        .rect_of(node)
                        .map(|rect| thalora_render::RefAnnotation { label, rect })
                })
                .collect();
            crate::engine::renderer::paint::render_png(
                &layout,
                render_engine.images(),
                &annotations,
                options,
            )
        })
    }

    pub fn create_standard_browser_headers(&self, url: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();

        // Use shared Chrome USER_AGENT constant - single source of truth!
        headers.insert(USER_AGENT, HeaderValue::from_static(super::USER_AGENT));

        // Chrome-style Accept header
        headers.insert(ACCEPT, HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"
        ));

        // Chrome language preferences
        headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));

        // Chrome compression support
        headers.insert(
            ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br"),
        );

        // Chrome sends client hints - add them for Chrome fingerprint consistency
        headers.insert(
            "sec-ch-ua",
            HeaderValue::from_static("\"Chromium\";v=\"120\", \"Not A(Brand\";v=\"99\""),
        );
        headers.insert("sec-ch-ua-mobile", HeaderValue::from_static("?0"));
        headers.insert(
            "sec-ch-ua-platform",
            HeaderValue::from_static("\"Windows\""),
        );

        // Proper fetch metadata for Chrome
        if url.starts_with("https://www.google.com") || url.starts_with("https://www.bing.com") {
            headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
            headers.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
            headers.insert("sec-fetch-site", HeaderValue::from_static("none"));
            headers.insert("sec-fetch-user", HeaderValue::from_static("?1"));
        } else {
            headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
            headers.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
            headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
            headers.insert("sec-fetch-user", HeaderValue::from_static("?1"));
        }

        headers.insert(UPGRADE_INSECURE_REQUESTS, HeaderValue::from_static("1"));

        // Add DNT header that Firefox sends
        headers.insert("dnt", HeaderValue::from_static("1"));

        // Add TE header for Firefox (important fingerprint!)
        headers.insert("te", HeaderValue::from_static("trailers"));

        // Apply Referrer-Policy when setting Referer header
        if let Some(current_url) = self.page.url() {
            let referer = match self.referrer_policy.as_deref() {
                Some("no-referrer") => None,
                Some("origin") => {
                    // Send only the origin (scheme + host + port)
                    url::Url::parse(current_url)
                        .ok()
                        .map(|u| format!("{}://{}/", u.scheme(), u.host_str().unwrap_or("")))
                }
                Some("same-origin") => {
                    // Only send referrer for same-origin requests
                    let same_origin = url::Url::parse(current_url)
                        .ok()
                        .and_then(|curr| {
                            url::Url::parse(url).ok().map(|target| {
                                curr.scheme() == target.scheme()
                                    && curr.host_str() == target.host_str()
                            })
                        })
                        .unwrap_or(false);
                    if same_origin {
                        Some(current_url.to_string())
                    } else {
                        None
                    }
                }
                Some("strict-origin") => {
                    // Send origin only, and only if HTTPS->HTTPS (not HTTPS->HTTP)
                    let is_downgrade = current_url.starts_with("https://")
                        && url.starts_with("http://")
                        && !url.starts_with("https://");
                    if is_downgrade {
                        None
                    } else {
                        url::Url::parse(current_url)
                            .ok()
                            .map(|u| format!("{}://{}/", u.scheme(), u.host_str().unwrap_or("")))
                    }
                }
                Some("strict-origin-when-cross-origin") | None => {
                    // Default policy: full URL for same-origin, origin for cross-origin,
                    // nothing for HTTPS→HTTP downgrade
                    let is_downgrade = current_url.starts_with("https://")
                        && url.starts_with("http://")
                        && !url.starts_with("https://");
                    if is_downgrade {
                        None
                    } else {
                        let same_origin = url::Url::parse(current_url)
                            .ok()
                            .and_then(|curr| {
                                url::Url::parse(url).ok().map(|target| {
                                    curr.scheme() == target.scheme()
                                        && curr.host_str() == target.host_str()
                                })
                            })
                            .unwrap_or(false);
                        if same_origin {
                            Some(current_url.to_string())
                        } else {
                            url::Url::parse(current_url).ok().map(|u| {
                                format!("{}://{}/", u.scheme(), u.host_str().unwrap_or(""))
                            })
                        }
                    }
                }
                _ => Some(current_url.to_string()), // unsafe-url or unknown: send full URL
            };

            if let Some(ref referer_value) = referer
                && let Ok(hv) = HeaderValue::from_str(referer_value)
            {
                headers.insert(REFERER, hv);
            }
        }

        headers
    }
}

impl Drop for HeadlessWebBrowser {
    fn drop(&mut self) {
        // Log cleanup for debugging
        if let Some(url) = self.page.url() {
            eprintln!("🧹 Cleaning up browser for URL: {}", url);
        } else {
            eprintln!("🧹 Cleaning up unused browser instance");
        }

        // Clear storage
        self.storage.local_storage.clear();
        self.storage.session_storage.clear();

        // Clear history
        self.history.entries.clear();

        // Clear auth context
        self.auth_context.cookies.clear();
        self.auth_context.auth_headers.clear();
        self.auth_context.csrf_tokens.clear();

        // Clear content
        self.page.clear();
        self.external_stylesheets.clear();
        self.resource_cache.clear();

        // Note: reqwest::Client will be dropped automatically
        // It will close connection pools when the last reference is dropped
    }
}
