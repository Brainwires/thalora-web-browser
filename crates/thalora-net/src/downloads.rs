//! Safe download manager with RFC 6266/5987 `Content-Disposition` parsing,
//! path-traversal filename sanitization, atomic deduplication, and download tracking.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::Url;

/// Fallback filename when input cannot be sanitized into a safe name.
pub const FALLBACK_FILENAME: &str = "download.bin";

const MAX_FILENAME_BYTES: usize = 200;

/// Errors returned by [`DownloadManager`] operations.
#[derive(Debug, Error)]
pub enum DownloadError {
    /// Filesystem I/O failure.
    #[error("download I/O error: {0}")]
    Io(#[from] io::Error),
    /// Defense-in-depth guard triggered because a target path escaped `download_dir`.
    #[error("refusing to write download outside download directory: {0}")]
    PathEscape(PathBuf),
}

/// Terminal or current status of a tracked download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    /// Download bytes were written successfully to disk.
    Completed,
    /// Download failed before completion.
    Failed,
}

/// Metadata for a download managed by [`DownloadManager`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    /// Monotonically increasing download identifier.
    pub id: u64,
    /// Source URL of the downloaded resource.
    pub url: String,
    /// Final sanitized (and deduplicated) filename on disk.
    pub filename: String,
    /// Absolute or configured path where the file was written.
    pub path: PathBuf,
    /// Number of bytes written.
    pub bytes: u64,
    /// Download completion status.
    pub status: DownloadStatus,
    /// UTC timestamp when the download completed.
    pub created_at: DateTime<Utc>,
}

/// Manages safe writing and tracking of browser downloads inside a configured directory.
#[derive(Debug)]
pub struct DownloadManager {
    download_dir: PathBuf,
    next_id: u64,
    records: Vec<DownloadRecord>,
}

impl DownloadManager {
    /// Create a [`DownloadManager`] writing into `download_dir` (creating it if needed).
    pub fn new(download_dir: impl Into<PathBuf>) -> Result<Self, DownloadError> {
        let download_dir = download_dir.into();
        fs::create_dir_all(&download_dir)?;
        Ok(Self {
            download_dir,
            next_id: 1,
            records: Vec::new(),
        })
    }

    /// Configured download directory.
    pub fn download_dir(&self) -> &Path {
        &self.download_dir
    }

    /// Persist `bytes` safely inside `download_dir` with filename derivation,
    /// sanitization, and automatic deduplication (`file (1).pdf`, etc.).
    ///
    /// Filename priority:
    /// 1. `Content-Disposition` header (`filename*=` takes precedence over `filename=`)
    /// 2. `suggested_name`
    /// 3. Last path segment of `url`
    /// 4. [`FALLBACK_FILENAME`] (`"download.bin"`)
    pub fn save_bytes(
        &mut self,
        url: &str,
        suggested_name: Option<&str>,
        content_disposition: Option<&str>,
        bytes: &[u8],
    ) -> Result<DownloadRecord, DownloadError> {
        let raw_name = content_disposition
            .and_then(parse_content_disposition_filename)
            .or_else(|| {
                suggested_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| extract_url_filename(url))
            .unwrap_or_else(|| FALLBACK_FILENAME.to_string());

        let base_name = sanitize_filename(&raw_name);
        let (stem, ext) = split_stem_and_ext(&base_name);

        let mut attempt: u64 = 0;
        let (filename, path) = loop {
            let candidate_name = if attempt == 0 {
                base_name.clone()
            } else {
                match ext {
                    Some(extension) => format!("{stem} ({attempt}).{extension}"),
                    None => format!("{stem} ({attempt})"),
                }
            };

            let candidate_path = self.download_dir.join(&candidate_name);
            if candidate_path.parent() != Some(self.download_dir.as_path()) {
                return Err(DownloadError::PathEscape(candidate_path));
            }

            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate_path)
            {
                Ok(mut file) => {
                    file.write_all(bytes)?;
                    file.flush()?;
                    break (candidate_name, candidate_path);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    attempt = attempt.saturating_add(1);
                }
                Err(err) => return Err(DownloadError::Io(err)),
            }
        };

        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let record = DownloadRecord {
            id,
            url: url.to_string(),
            filename,
            path,
            bytes: bytes.len() as u64,
            status: DownloadStatus::Completed,
            created_at: Utc::now(),
        };

        self.records.push(record.clone());
        Ok(record)
    }

    /// List all tracked download records in creation order.
    pub fn list(&self) -> &[DownloadRecord] {
        &self.records
    }

    /// Look up a tracked download record by its `id`.
    pub fn get(&self, id: u64) -> Option<&DownloadRecord> {
        self.records.iter().find(|r| r.id == id)
    }
}

/// Parse a filename from an HTTP `Content-Disposition` header value.
///
/// Supports both RFC 5987 extended `filename*=UTF-8''...` parameters (preferred
/// per RFC 6266) and classic `filename="..."` / `filename=...` parameters.
pub fn parse_content_disposition_filename(header: &str) -> Option<String> {
    let mut ext_filename: Option<String> = None;
    let mut plain_filename: Option<String> = None;

    for param in split_semicolon_params(header) {
        let Some((raw_key, raw_value)) = param.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = raw_value.trim();

        if key == "filename*" {
            if let Some(decoded) = parse_rfc5987_value(value).filter(|d| !d.trim().is_empty()) {
                ext_filename = Some(decoded);
            }
        } else if key == "filename" && plain_filename.is_none() {
            let unquoted = unquote_http_string(value);
            if !unquoted.trim().is_empty() {
                plain_filename = Some(unquoted);
            }
        }
    }

    ext_filename.or(plain_filename)
}

/// Sanitize an untrusted filename into a safe single-component filename.
///
/// Strips directory traversal (`../`), forward/back slashes, null and control
/// bytes, Unicode bidi overrides, forbidden filesystem punctuation, leading/trailing
/// dots, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
/// `LPT1`–`LPT9`). Falls back to [`FALLBACK_FILENAME`] (`"download.bin"`) if no
/// safe name remains.
pub fn sanitize_filename(raw: &str) -> String {
    // 1. Strip null/control characters and Unicode bidirectional override characters.
    let stripped_controls: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_control(c))
        .collect();

    // 2. Drop directory prefixes (both POSIX '/' and Windows '\').
    let trimmed_slashes = stripped_controls.trim().trim_end_matches(['/', '\\']);
    let basename = match trimmed_slashes.rsplit_once(['/', '\\']) {
        Some((_, tail)) => tail,
        None => trimmed_slashes,
    };

    // 3. Replace remaining filesystem-unsafe punctuation.
    let mut cleaned = String::with_capacity(basename.len());
    for ch in basename.chars() {
        match ch {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => cleaned.push('_'),
            _ => cleaned.push(ch),
        }
    }

    // 4. Trim leading dots & whitespace (prevents hidden dotfiles and `..`),
    //    and trailing dots & whitespace (invalid on Windows).
    let trimmed = cleaned
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());

    if trimmed.is_empty() {
        return FALLBACK_FILENAME.to_string();
    }

    // 5. Reject Windows reserved device names (including with extensions like `CON.txt`).
    let first_stem = trimmed.split('.').next().unwrap_or("");
    if is_windows_reserved_name(first_stem) {
        return FALLBACK_FILENAME.to_string();
    }

    // 6. Cap length safely on a UTF-8 character boundary.
    truncate_filename(trimmed, MAX_FILENAME_BYTES)
}

fn split_stem_and_ext(filename: &str) -> (&str, Option<&str>) {
    match filename.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (filename, None),
    }
}

fn extract_url_filename(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let segment = parsed.path_segments()?.rfind(|seg| !seg.is_empty())?;
    let decoded = percent_decode_utf8(segment);
    if decoded.trim().is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn split_semicolon_params(header: &str) -> Vec<&str> {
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
            ';' if !in_quotes => {
                parts.push(&header[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&header[start..]);
    parts
}

fn unquote_http_string(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut escaped = false;
        for ch in inner.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                out.push(ch);
            }
        }
        if escaped {
            out.push('\\');
        }
        out
    } else {
        trimmed.to_string()
    }
}

fn parse_rfc5987_value(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_matches('"');
    let (charset, rest) = trimmed.split_once('\'')?;
    let (_language, encoded) = rest.split_once('\'')?;
    let raw_bytes = percent_decode_bytes(encoded);
    match charset.trim().to_ascii_lowercase().as_str() {
        "iso-8859-1" | "latin1" => Some(raw_bytes.into_iter().map(char::from).collect()),
        _ => Some(String::from_utf8_lossy(&raw_bytes).into_owned()),
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = percent_decode_bytes(input);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let decoded = if bytes[i] == b'%' && i + 2 < bytes.len() {
            hex_nibble(bytes[i + 1]).zip(hex_nibble(bytes[i + 2]))
        } else {
            None
        };
        if let Some((hi, lo)) = decoded {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let upper = stem.trim().to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
}

fn truncate_filename(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }

    let (stem, ext) = split_stem_and_ext(name);
    if let Some(ext) = ext.filter(|e| e.len() + 1 < max_bytes) {
        let budget = max_bytes - ext.len() - 1;
        let truncated_stem = truncate_utf8_prefix(stem, budget)
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
        if !truncated_stem.is_empty() {
            return format!("{truncated_stem}.{ext}");
        }
    }

    let truncated = truncate_utf8_prefix(name, max_bytes)
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if truncated.is_empty() {
        FALLBACK_FILENAME.to_string()
    } else {
        truncated.to_string()
    }
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
