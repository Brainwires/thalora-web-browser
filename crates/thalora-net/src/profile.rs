//! Persistent and ephemeral (incognito) browser profile storage with optional
//! AES-256-GCM encryption backed by Argon2id key derivation.

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use argon2::{Algorithm, Argon2, ParamsBuilder, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Utc};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;
use zeroize::Zeroizing;

const PROFILE_FILENAME: &str = "profile.json";
const ENCRYPTED_FORMAT_TAG: &str = "thalora-profile-v1-aes256gcm";

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

// OWASP-recommended Argon2id baseline parameters (19 MiB, 2 iterations, 1 lane).
const ARGON2_M_COST_KIB: u32 = 19_456;
const ARGON2_T_COST: u32 = 2;
const ARGON2_P_COST: u32 = 1;

/// Errors returned by [`ProfileStore`] operations.
#[derive(Debug, Error)]
pub enum ProfileError {
    /// Filesystem I/O failure.
    #[error("profile I/O error: {0}")]
    Io(#[from] io::Error),
    /// JSON serialization or deserialization failure.
    #[error("profile serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// Encryption, decryption, or key derivation error.
    #[error("profile crypto error: {0}")]
    Crypto(String),
    /// Attempted to open an encrypted profile without supplying a passphrase.
    #[error("passphrase required to decrypt profile")]
    PassphraseRequired,
    /// Encrypted profile envelope failed structural validation.
    #[error("invalid profile format: {0}")]
    InvalidFormat(String),
}

/// Storage mode for [`ProfileStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileMode {
    /// Persist profile data inside the given directory on disk.
    Persistent(PathBuf),
    /// Keep all profile state strictly in memory (incognito mode).
    Ephemeral,
}

/// A saved bookmark entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    /// Target URL.
    pub url: String,
    /// Display title.
    pub title: String,
    /// Optional bookmark folder name.
    #[serde(default)]
    pub folder: Option<String>,
    /// Optional tags associated with the bookmark.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Creation timestamp (UTC).
    pub created_at: DateTime<Utc>,
}

/// A navigation history record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    /// Visited URL.
    pub url: String,
    /// Page title observed on the most recent visit.
    pub title: String,
    /// Timestamp of the most recent visit (UTC).
    pub visited_at: DateTime<Utc>,
    /// Total number of recorded visits to this URL.
    pub visit_count: u64,
}

/// Tri-state site permission setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    /// Ask the user or apply default policy.
    #[default]
    Prompt,
    /// Explicitly allow the capability.
    Allow,
    /// Explicitly deny the capability.
    Deny,
}

/// Per-origin capability permissions stored in [`ProfileData`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePermissions {
    /// Geolocation API permission.
    #[serde(default)]
    pub geolocation: PermissionState,
    /// Web Notifications API permission.
    #[serde(default)]
    pub notifications: PermissionState,
    /// Camera capture permission.
    #[serde(default)]
    pub camera: PermissionState,
    /// Microphone capture permission.
    #[serde(default)]
    pub microphone: PermissionState,
    /// Clipboard read permission.
    #[serde(default)]
    pub clipboard_read: PermissionState,
    /// Clipboard write permission.
    #[serde(default)]
    pub clipboard_write: PermissionState,
    /// Third-party storage access permission.
    #[serde(default)]
    pub storage_access: PermissionState,
}

/// Serializable state of a browser user profile.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileData {
    /// Saved bookmarks.
    #[serde(default)]
    pub bookmarks: Vec<Bookmark>,
    /// Browsing history items.
    #[serde(default)]
    pub history: Vec<HistoryItem>,
    /// Per-origin site permissions keyed by origin (e.g. `https://example.com`).
    #[serde(default)]
    pub permissions: HashMap<String, SitePermissions>,
    /// Per-origin page zoom levels keyed by origin (1.0 = 100%).
    #[serde(default)]
    pub zoom_levels: HashMap<String, f32>,
}

#[derive(Debug, Serialize, Deserialize)]
struct EncryptedProfileEnvelope {
    format: String,
    kdf: String,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    salt_b64: String,
    nonce_b64: String,
    ciphertext_b64: String,
}

/// Manages persistent or ephemeral browser profile data with optional
/// Argon2id + AES-256-GCM encryption at rest.
pub struct ProfileStore {
    mode: ProfileMode,
    passphrase: Option<Zeroizing<String>>,
    data: ProfileData,
}

impl fmt::Debug for ProfileStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileStore")
            .field("mode", &self.mode)
            .field("encrypted", &self.passphrase.is_some())
            .field("bookmarks", &self.data.bookmarks.len())
            .field("history", &self.data.history.len())
            .field("permissions", &self.data.permissions.len())
            .field("zoom_levels", &self.data.zoom_levels.len())
            .finish()
    }
}

impl ProfileStore {
    /// Open a profile store in the requested [`ProfileMode`].
    ///
    /// In [`ProfileMode::Persistent`] mode, creates the directory if needed and loads
    /// any existing `profile.json` file (decrypting it if encrypted). In
    /// [`ProfileMode::Ephemeral`] mode, no filesystem access occurs.
    pub fn open(mode: ProfileMode, passphrase: Option<String>) -> Result<Self, ProfileError> {
        let passphrase = passphrase.map(Zeroizing::new);
        let data = match &mode {
            ProfileMode::Ephemeral => ProfileData::default(),
            ProfileMode::Persistent(dir) => {
                fs::create_dir_all(dir)?;
                load_profile_from_disk(
                    &dir.join(PROFILE_FILENAME),
                    passphrase.as_deref().map(String::as_str),
                )?
            }
        };

        Ok(Self {
            mode,
            passphrase,
            data,
        })
    }

    /// Create an ephemeral (incognito) in-memory profile store.
    pub fn ephemeral() -> Self {
        Self {
            mode: ProfileMode::Ephemeral,
            passphrase: None,
            data: ProfileData::default(),
        }
    }

    /// Open a persistent on-disk profile store at `dir`.
    pub fn persistent(
        dir: impl Into<PathBuf>,
        passphrase: Option<String>,
    ) -> Result<Self, ProfileError> {
        Self::open(ProfileMode::Persistent(dir.into()), passphrase)
    }

    /// Storage mode for this profile.
    pub fn mode(&self) -> &ProfileMode {
        &self.mode
    }

    /// Returns `true` when running in ephemeral (incognito) mode.
    pub fn is_ephemeral(&self) -> bool {
        matches!(self.mode, ProfileMode::Ephemeral)
    }

    /// Returns `true` if a passphrase is configured to encrypt data at rest.
    pub fn is_encrypted(&self) -> bool {
        self.passphrase.is_some()
    }

    /// Path to `profile.json` if running in persistent mode.
    pub fn profile_file_path(&self) -> Option<PathBuf> {
        match &self.mode {
            ProfileMode::Persistent(dir) => Some(dir.join(PROFILE_FILENAME)),
            ProfileMode::Ephemeral => None,
        }
    }

    /// Borrow the in-memory [`ProfileData`].
    pub fn data(&self) -> &ProfileData {
        &self.data
    }

    /// Mutably borrow the in-memory [`ProfileData`].
    pub fn data_mut(&mut self) -> &mut ProfileData {
        &mut self.data
    }

    /// Persist profile state to disk.
    ///
    /// In [`ProfileMode::Ephemeral`] mode this is a no-op. In
    /// [`ProfileMode::Persistent`] mode, writes atomically to `profile.json`
    /// (encrypting with AES-256-GCM + Argon2id when a passphrase is set) and
    /// sets `0600` file permissions on Unix.
    pub fn save(&self) -> Result<(), ProfileError> {
        let ProfileMode::Persistent(dir) = &self.mode else {
            return Ok(());
        };

        fs::create_dir_all(dir)?;
        let path = dir.join(PROFILE_FILENAME);

        let bytes_to_write = match &self.passphrase {
            Some(passphrase) => encrypt_profile(&self.data, passphrase)?,
            None => serde_json::to_vec_pretty(&self.data)?,
        };

        write_profile_file(&path, &bytes_to_write)
    }

    /// Reload profile state from disk (no-op in ephemeral mode).
    pub fn reload(&mut self) -> Result<(), ProfileError> {
        let ProfileMode::Persistent(dir) = &self.mode else {
            return Ok(());
        };
        self.data = load_profile_from_disk(
            &dir.join(PROFILE_FILENAME),
            self.passphrase.as_deref().map(String::as_str),
        )?;
        Ok(())
    }

    /// Add a bookmark to the profile.
    pub fn add_bookmark(
        &mut self,
        url: impl Into<String>,
        title: impl Into<String>,
        folder: Option<String>,
        tags: Vec<String>,
    ) {
        self.data.bookmarks.push(Bookmark {
            url: url.into(),
            title: title.into(),
            folder,
            tags,
            created_at: Utc::now(),
        });
    }

    /// Remove all bookmarks matching `url`. Returns `true` if any were removed.
    pub fn remove_bookmark(&mut self, url: &str) -> bool {
        let before = self.data.bookmarks.len();
        self.data.bookmarks.retain(|b| b.url != url);
        self.data.bookmarks.len() != before
    }

    /// Record a visit to `url`, incrementing `visit_count` if already present.
    pub fn record_visit(&mut self, url: impl Into<String>, title: impl Into<String>) {
        let url = url.into();
        let title = title.into();
        let now = Utc::now();

        if let Some(existing) = self.data.history.iter_mut().find(|item| item.url == url) {
            existing.title = title;
            existing.visited_at = now;
            existing.visit_count = existing.visit_count.saturating_add(1);
        } else {
            self.data.history.push(HistoryItem {
                url,
                title,
                visited_at: now,
                visit_count: 1,
            });
        }
    }

    /// Set permissions for `origin`.
    pub fn set_permissions(&mut self, origin: impl Into<String>, permissions: SitePermissions) {
        self.data.permissions.insert(origin.into(), permissions);
    }

    /// Return stored permissions for `origin`, or defaults if none are saved.
    pub fn permissions_for(&self, origin: &str) -> SitePermissions {
        self.data
            .permissions
            .get(origin)
            .cloned()
            .unwrap_or_default()
    }

    /// Set the page zoom factor for `origin`.
    pub fn set_zoom(&mut self, origin: impl Into<String>, zoom: f32) {
        self.data.zoom_levels.insert(origin.into(), zoom);
    }

    /// Return the page zoom factor for `origin` (defaults to `1.0`).
    pub fn zoom_for(&self, origin: &str) -> f32 {
        self.data.zoom_levels.get(origin).copied().unwrap_or(1.0)
    }
}

fn load_profile_from_disk(
    path: &Path,
    passphrase: Option<&str>,
) -> Result<ProfileData, ProfileError> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ProfileData::default()),
        Err(err) => return Err(ProfileError::Io(err)),
    };

    let value: serde_json::Value = serde_json::from_slice(&raw)?;
    let is_encrypted_envelope = value
        .get("format")
        .and_then(|v| v.as_str())
        .is_some_and(|tag| tag == ENCRYPTED_FORMAT_TAG);

    if is_encrypted_envelope {
        let Some(passphrase) = passphrase else {
            return Err(ProfileError::PassphraseRequired);
        };
        let envelope: EncryptedProfileEnvelope = serde_json::from_value(value)?;
        decrypt_profile(&envelope, passphrase)
    } else {
        let data: ProfileData = serde_json::from_value(value)?;
        Ok(data)
    }
}

fn derive_key(
    passphrase: &str,
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Zeroizing<[u8; KEY_LEN]>, ProfileError> {
    if salt.len() != SALT_LEN {
        return Err(ProfileError::InvalidFormat(format!(
            "invalid salt length: expected {SALT_LEN}, got {}",
            salt.len()
        )));
    }

    let params = ParamsBuilder::new()
        .m_cost(m_cost)
        .t_cost(t_cost)
        .p_cost(p_cost)
        .output_len(KEY_LEN)
        .build()
        .map_err(|e| ProfileError::Crypto(format!("invalid Argon2id parameters: {e}")))?;

    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut key[..])
        .map_err(|e| ProfileError::Crypto(format!("Argon2id key derivation failed: {e}")))?;

    Ok(key)
}

fn encrypt_profile(data: &ProfileData, passphrase: &str) -> Result<Vec<u8>, ProfileError> {
    let plaintext = Zeroizing::new(serde_json::to_vec(data)?);

    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);

    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);

    let key = derive_key(
        passphrase,
        &salt,
        ARGON2_M_COST_KIB,
        ARGON2_T_COST,
        ARGON2_P_COST,
    )?;

    let cipher = Aes256Gcm::new_from_slice(&key[..])
        .map_err(|e| ProfileError::Crypto(format!("failed to initialize AES-256-GCM: {e}")))?;

    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext.as_slice())
        .map_err(|e| ProfileError::Crypto(format!("profile encryption failed: {e}")))?;

    let envelope = EncryptedProfileEnvelope {
        format: ENCRYPTED_FORMAT_TAG.to_string(),
        kdf: "argon2id".to_string(),
        m_cost: ARGON2_M_COST_KIB,
        t_cost: ARGON2_T_COST,
        p_cost: ARGON2_P_COST,
        salt_b64: BASE64.encode(salt),
        nonce_b64: BASE64.encode(nonce_bytes),
        ciphertext_b64: BASE64.encode(ciphertext),
    };

    Ok(serde_json::to_vec_pretty(&envelope)?)
}

fn decrypt_profile(
    envelope: &EncryptedProfileEnvelope,
    passphrase: &str,
) -> Result<ProfileData, ProfileError> {
    if envelope.format != ENCRYPTED_FORMAT_TAG {
        return Err(ProfileError::InvalidFormat(format!(
            "unsupported profile format: {}",
            envelope.format
        )));
    }
    if envelope.kdf != "argon2id" {
        return Err(ProfileError::InvalidFormat(format!(
            "unsupported KDF: {}",
            envelope.kdf
        )));
    }

    let salt = BASE64
        .decode(&envelope.salt_b64)
        .map_err(|e| ProfileError::InvalidFormat(format!("invalid base64 salt: {e}")))?;
    let nonce_bytes = BASE64
        .decode(&envelope.nonce_b64)
        .map_err(|e| ProfileError::InvalidFormat(format!("invalid base64 nonce: {e}")))?;
    if nonce_bytes.len() != NONCE_LEN {
        return Err(ProfileError::InvalidFormat(format!(
            "invalid nonce length: expected {NONCE_LEN}, got {}",
            nonce_bytes.len()
        )));
    }
    let ciphertext = BASE64
        .decode(&envelope.ciphertext_b64)
        .map_err(|e| ProfileError::InvalidFormat(format!("invalid base64 ciphertext: {e}")))?;

    let key = derive_key(
        passphrase,
        &salt,
        envelope.m_cost,
        envelope.t_cost,
        envelope.p_cost,
    )?;

    let cipher = Aes256Gcm::new_from_slice(&key[..])
        .map_err(|e| ProfileError::Crypto(format!("failed to initialize AES-256-GCM: {e}")))?;

    let nonce = Nonce::from_slice(&nonce_bytes);
    let plaintext = Zeroizing::new(cipher.decrypt(nonce, ciphertext.as_slice()).map_err(|_| {
        ProfileError::Crypto(
            "profile decryption failed: incorrect passphrase or tampered ciphertext".to_string(),
        )
    })?);

    let data: ProfileData = serde_json::from_slice(plaintext.as_slice())?;
    Ok(data)
}

fn write_profile_file(path: &Path, bytes: &[u8]) -> Result<(), ProfileError> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);

    write_file_restricted(&tmp_path, bytes)?;
    fs::rename(&tmp_path, path)?;
    enforce_owner_only_permissions(path)?;
    Ok(())
}

#[cfg(unix)]
fn write_file_restricted(path: &Path, bytes: &[u8]) -> Result<(), ProfileError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_file_restricted(path: &Path, bytes: &[u8]) -> Result<(), ProfileError> {
    fs::write(path, bytes)?;
    Ok(())
}

#[cfg(unix)]
fn enforce_owner_only_permissions(path: &Path) -> Result<(), ProfileError> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn enforce_owner_only_permissions(_path: &Path) -> Result<(), ProfileError> {
    Ok(())
}
