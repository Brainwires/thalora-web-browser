//! Partitioned on-disk HTTP cache with `Cache-Control` freshness,
//! conditional revalidation (`304 Not Modified`), and bounded storage eviction.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::Url;

/// Default total byte budget for [`DiskHttpCache`] (50 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 50 * 1024 * 1024;

/// Errors returned by [`DiskHttpCache`] operations.
#[derive(Debug, Error)]
pub enum CacheError {
    /// Filesystem I/O failure.
    #[error("cache I/O error: {0}")]
    Io(#[from] io::Error),
    /// Serialization or deserialization failure for a cached entry.
    #[error("cache serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

/// Parsed HTTP `Cache-Control` directives relevant to a private browser cache.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheControl {
    /// Response MUST NOT be stored in any cache.
    pub no_store: bool,
    /// Stored response MUST be revalidated with the origin before reuse.
    pub no_cache: bool,
    /// Freshness lifetime in seconds (`max-age=N`).
    pub max_age: Option<u64>,
    /// Response is intended for a single user (allowed in a private browser cache).
    pub private: bool,
    /// Once stale, the response MUST NOT be reused without successful revalidation.
    pub must_revalidate: bool,
}

impl CacheControl {
    /// Parse a single `Cache-Control` header value.
    pub fn parse(header: &str) -> Self {
        let mut cc = Self::default();
        cc.parse_into(header);
        cc
    }

    /// Parse and merge all `Cache-Control` headers from a header slice.
    pub fn from_headers(headers: &[(String, String)]) -> Self {
        let mut cc = Self::default();
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("cache-control") {
                cc.parse_into(value);
            }
        }
        cc
    }

    fn parse_into(&mut self, header: &str) {
        for directive in split_directives(header) {
            let trimmed = directive.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (name, value) = match trimmed.split_once('=') {
                Some((k, v)) => (k.trim(), Some(v.trim().trim_matches('"'))),
                None => (trimmed, None),
            };
            match name.to_ascii_lowercase().as_str() {
                "no-store" => self.no_store = true,
                "no-cache" => self.no_cache = true,
                "private" => self.private = true,
                "must-revalidate" => self.must_revalidate = true,
                "max-age" => {
                    if let Some(secs) = value.and_then(|v| v.parse::<u64>().ok()) {
                        self.max_age = Some(secs);
                    }
                }
                _ => {}
            }
        }
    }
}

/// A serialized HTTP response stored in [`DiskHttpCache`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedEntry {
    /// Full request URL.
    pub url: String,
    /// Normalized top-level site partition key.
    pub top_level_site: String,
    /// HTTP status code (e.g. `200`).
    pub status: u16,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
    /// Extracted `ETag` validator, if present.
    pub etag: Option<String>,
    /// Extracted `Last-Modified` validator, if present.
    pub last_modified: Option<String>,
    /// Unix epoch timestamp (seconds) when the entry was stored or revalidated.
    pub stored_at_epoch_secs: u64,
    /// Freshness lifetime from `Cache-Control: max-age=N`, if any.
    pub max_age_secs: Option<u64>,
}

/// Result of looking up a `(top_level_site, url)` key in [`DiskHttpCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLookup {
    /// Entry is fresh and can be returned immediately.
    Fresh(CachedEntry),
    /// Entry is stale (or marked `no-cache`) and must be revalidated using the
    /// supplied conditional request headers (`If-None-Match` / `If-Modified-Since`).
    Revalidate(CachedEntry, Vec<(String, String)>),
    /// No usable entry exists in the cache.
    Miss,
}

/// Double-keyed (partitioned by `(top_level_site, url)`) disk HTTP cache.
///
/// Each entry is stored in `<cache_dir>/<sha256(site \0 url)>.json`.
/// Total disk consumption is bounded by `max_bytes`; oldest entries are evicted
/// when a store pushes the cache over budget.
#[derive(Debug, Clone)]
pub struct DiskHttpCache {
    cache_dir: PathBuf,
    max_bytes: u64,
}

impl DiskHttpCache {
    /// Create or open a disk cache at `cache_dir` with the specified byte budget.
    pub fn new(cache_dir: impl Into<PathBuf>, max_bytes: u64) -> Result<Self, CacheError> {
        let cache_dir = cache_dir.into();
        fs::create_dir_all(&cache_dir)?;
        Ok(Self {
            cache_dir,
            max_bytes,
        })
    }

    /// Create or open a disk cache using [`DEFAULT_MAX_CACHE_BYTES`].
    pub fn with_default_budget(cache_dir: impl Into<PathBuf>) -> Result<Self, CacheError> {
        Self::new(cache_dir, DEFAULT_MAX_CACHE_BYTES)
    }

    /// Directory where cache entry files are stored.
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Maximum total byte budget configured for this cache.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Look up `(top_level_site, url)` against the current wall-clock time.
    pub fn lookup(&self, top_level_site: &str, url: &str) -> Result<CacheLookup, CacheError> {
        self.lookup_at(top_level_site, url, current_epoch_secs())
    }

    /// Look up `(top_level_site, url)` at an explicit Unix epoch timestamp.
    pub fn lookup_at(
        &self,
        top_level_site: &str,
        url: &str,
        now_epoch_secs: u64,
    ) -> Result<CacheLookup, CacheError> {
        let site_key = normalize_site(top_level_site);
        let Some(entry) = self.read_entry(&site_key, url)? else {
            return Ok(CacheLookup::Miss);
        };

        let cc = CacheControl::from_headers(&entry.headers);
        if cc.no_store {
            return Ok(CacheLookup::Miss);
        }

        let is_fresh = !cc.no_cache
            && entry.max_age_secs.is_some_and(|max_age| {
                now_epoch_secs < entry.stored_at_epoch_secs.saturating_add(max_age)
            });

        if is_fresh {
            return Ok(CacheLookup::Fresh(entry));
        }

        let mut conditional_headers = Vec::new();
        if let Some(ref etag) = entry.etag {
            conditional_headers.push(("If-None-Match".to_string(), etag.clone()));
        }
        if let Some(ref last_modified) = entry.last_modified {
            conditional_headers.push(("If-Modified-Since".to_string(), last_modified.clone()));
        }

        if conditional_headers.is_empty() {
            Ok(CacheLookup::Miss)
        } else {
            Ok(CacheLookup::Revalidate(entry, conditional_headers))
        }
    }

    /// Store a response under `(top_level_site, url)` at the current wall-clock time.
    ///
    /// Returns `Ok(true)` if the entry was persisted, or `Ok(false)` if storing was
    /// skipped (e.g. `Cache-Control: no-store` or the serialized entry alone exceeds
    /// `max_bytes`).
    pub fn store(
        &self,
        top_level_site: &str,
        url: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<bool, CacheError> {
        self.store_at(
            top_level_site,
            url,
            status,
            headers,
            body,
            current_epoch_secs(),
        )
    }

    /// Store a response under `(top_level_site, url)` with an explicit Unix epoch timestamp.
    pub fn store_at(
        &self,
        top_level_site: &str,
        url: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        now_epoch_secs: u64,
    ) -> Result<bool, CacheError> {
        let site_key = normalize_site(top_level_site);
        let cc = CacheControl::from_headers(&headers);
        let path = self.entry_path(&site_key, url);

        if cc.no_store {
            let _ = remove_if_exists(&path)?;
            return Ok(false);
        }

        let etag = find_header_value(&headers, "etag");
        let last_modified = find_header_value(&headers, "last-modified");

        let entry = CachedEntry {
            url: url.to_string(),
            top_level_site: site_key,
            status,
            headers,
            body,
            etag,
            last_modified,
            stored_at_epoch_secs: now_epoch_secs,
            max_age_secs: cc.max_age,
        };

        let serialized = serde_json::to_vec(&entry)?;
        if serialized.len() as u64 > self.max_bytes {
            return Ok(false);
        }

        write_atomic(&path, &serialized)?;
        self.enforce_budget(Some(&path))?;
        Ok(true)
    }

    /// Refresh an existing cached entry after receiving an HTTP `304 Not Modified`.
    ///
    /// Merges `updated_headers` into the stored headers, updates validators and
    /// `max_age_secs`, refreshes `stored_at_epoch_secs`, and persists the entry.
    pub fn apply_not_modified(
        &self,
        top_level_site: &str,
        url: &str,
        updated_headers: Vec<(String, String)>,
    ) -> Result<Option<CachedEntry>, CacheError> {
        self.apply_not_modified_at(top_level_site, url, updated_headers, current_epoch_secs())
    }

    /// Refresh an existing cached entry for HTTP `304 Not Modified` at an explicit timestamp.
    pub fn apply_not_modified_at(
        &self,
        top_level_site: &str,
        url: &str,
        updated_headers: Vec<(String, String)>,
        now_epoch_secs: u64,
    ) -> Result<Option<CachedEntry>, CacheError> {
        let site_key = normalize_site(top_level_site);
        let Some(mut entry) = self.read_entry(&site_key, url)? else {
            return Ok(None);
        };

        let path = self.entry_path(&site_key, url);
        let updated_cc = CacheControl::from_headers(&updated_headers);
        if updated_cc.no_store {
            let _ = remove_if_exists(&path)?;
            return Ok(None);
        }

        let replaced_names: HashSet<String> = updated_headers
            .iter()
            .map(|(k, _)| k.to_ascii_lowercase())
            .collect();

        entry
            .headers
            .retain(|(k, _)| !replaced_names.contains(&k.to_ascii_lowercase()));
        entry.headers.extend(updated_headers);

        entry.etag = find_header_value(&entry.headers, "etag");
        entry.last_modified = find_header_value(&entry.headers, "last-modified");
        entry.max_age_secs = CacheControl::from_headers(&entry.headers).max_age;
        entry.stored_at_epoch_secs = now_epoch_secs;

        let serialized = serde_json::to_vec(&entry)?;
        if serialized.len() as u64 > self.max_bytes {
            let _ = remove_if_exists(&path)?;
            return Ok(None);
        }

        write_atomic(&path, &serialized)?;
        self.enforce_budget(Some(&path))?;
        Ok(Some(entry))
    }

    /// Remove a single cached entry for `(top_level_site, url)`.
    pub fn remove(&self, top_level_site: &str, url: &str) -> Result<bool, CacheError> {
        let site_key = normalize_site(top_level_site);
        let path = self.entry_path(&site_key, url);
        remove_if_exists(&path)
    }

    /// Remove all entries from the cache directory.
    pub fn clear(&self) -> Result<(), CacheError> {
        for entry in fs::read_dir(&self.cache_dir)? {
            let entry = entry?;
            let path = entry.path();
            if is_cache_json_file(&path) {
                let _ = remove_if_exists(&path)?;
            }
        }
        Ok(())
    }

    /// Total on-disk byte size of all cached entries.
    pub fn total_bytes(&self) -> Result<u64, CacheError> {
        let mut total = 0u64;
        for entry in fs::read_dir(&self.cache_dir)? {
            let entry = entry?;
            let path = entry.path();
            if is_cache_json_file(&path) {
                total = total.saturating_add(entry.metadata()?.len());
            }
        }
        Ok(total)
    }

    /// Number of entries currently stored on disk.
    pub fn entry_count(&self) -> Result<usize, CacheError> {
        let mut count = 0usize;
        for entry in fs::read_dir(&self.cache_dir)? {
            let entry = entry?;
            if is_cache_json_file(&entry.path()) {
                count += 1;
            }
        }
        Ok(count)
    }

    fn entry_path(&self, normalized_site: &str, url: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(normalized_site.as_bytes());
        hasher.update([0u8]);
        hasher.update(url.as_bytes());
        let digest = hasher.finalize();
        let filename = format!("{}.json", hex_encode(digest.as_ref()));
        self.cache_dir.join(filename)
    }

    fn read_entry(
        &self,
        normalized_site: &str,
        url: &str,
    ) -> Result<Option<CachedEntry>, CacheError> {
        let path = self.entry_path(normalized_site, url);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(CacheError::Io(err)),
        };

        let entry: CachedEntry = match serde_json::from_slice(&bytes) {
            Ok(e) => e,
            Err(_) => {
                let _ = remove_if_exists(&path);
                return Ok(None);
            }
        };

        if entry.top_level_site != normalized_site || entry.url != url {
            return Ok(None);
        }

        Ok(Some(entry))
    }

    fn enforce_budget(&self, protected_path: Option<&Path>) -> Result<(), CacheError> {
        let mut items: Vec<(u64, SystemTime, PathBuf, u64)> = Vec::new();
        let mut total_bytes = 0u64;

        for dir_entry in fs::read_dir(&self.cache_dir)? {
            let dir_entry = dir_entry?;
            let path = dir_entry.path();
            if !is_cache_json_file(&path) {
                continue;
            }

            let meta = match dir_entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);

            if protected_path.is_some_and(|p| p == path.as_path()) {
                continue;
            }

            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            let stored_at = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<CachedEntry>(&bytes).ok())
                .map(|entry| entry.stored_at_epoch_secs)
                .unwrap_or(0);

            items.push((stored_at, mtime, path, size));
        }

        if total_bytes <= self.max_bytes {
            return Ok(());
        }

        // Oldest entries first: sort by stored timestamp, then file modification time, then path.
        items.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        for (_, _, path, size) in items {
            if total_bytes <= self.max_bytes {
                break;
            }
            if remove_if_exists(&path)? {
                total_bytes = total_bytes.saturating_sub(size);
            }
        }

        Ok(())
    }
}

fn normalize_site(site: &str) -> String {
    let trimmed = site.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return trimmed.to_ascii_lowercase();
    };
    let Some(host) = parsed.host_str() else {
        return trimmed.to_ascii_lowercase();
    };
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host_lower = host.to_ascii_lowercase();
    match parsed.port() {
        Some(port) => format!("{scheme}://{host_lower}:{port}"),
        None => format!("{scheme}://{host_lower}"),
    }
}

fn find_header_value(headers: &[(String, String)], target: &str) -> Option<String> {
    headers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case(target))
        .map(|(_, value)| value.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn split_directives(header: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in header.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                parts.push(&header[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&header[start..]);
    parts
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_cache_json_file(path: &Path) -> bool {
    path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json")
}

fn remove_if_exists(path: &Path) -> Result<bool, CacheError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CacheError::Io(err)),
    }
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), CacheError> {
    let mut tmp = dest.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    fs::write(&tmp_path, bytes)?;
    fs::rename(&tmp_path, dest)?;
    Ok(())
}
