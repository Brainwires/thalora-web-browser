use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Default virtual memory limit for an isolated page worker (512 MiB).
pub const DEFAULT_PAGE_WORKER_MEMORY_LIMIT_BYTES: u64 = 512 * 1024 * 1024;

/// Default CPU time limit for an isolated page worker (120 seconds).
pub const DEFAULT_PAGE_WORKER_CPU_LIMIT_SECS: u64 = 120;

/// Coarse confinement profile describing the baseline capabilities of a sandboxed process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxProfile {
    /// Locked-down worker profile for untrusted web page rendering and script execution:
    /// no network access, no writable filesystem paths, minimal read-only runtime libraries,
    /// core dumps disabled, and resource caps applied.
    PageWorker,
    /// Strictest profile with no filesystem paths beyond minimal process startup libraries
    /// and no network access.
    StrictNoFs,
    /// Profile permitting outbound/inbound network access while still allowing optional
    /// resource limits and path scoping.
    NetworkAllowed,
}

/// Declarative OS sandbox policy for a Thalora worker process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPolicy {
    /// Baseline confinement profile.
    pub profile: SandboxProfile,
    /// Whether network operations are permitted inside the sandbox.
    pub allow_network: bool,
    /// Additional filesystem paths accessible read-only.
    pub read_only_paths: Vec<PathBuf>,
    /// Filesystem paths accessible read-write.
    pub read_write_paths: Vec<PathBuf>,
    /// Optional memory cap in bytes (enforced via `RLIMIT_AS` where supported).
    pub memory_limit_bytes: Option<u64>,
    /// Optional CPU time cap in seconds (enforced via `RLIMIT_CPU` where supported).
    pub cpu_limit_secs: Option<u64>,
}

impl SandboxPolicy {
    /// Sensible locked-down defaults for an isolated page worker process:
    /// no write paths, no raw filesystem access outside minimal read-only runtime libs,
    /// no network access, core dumps disabled, and bounded memory/CPU caps.
    #[must_use]
    pub fn page_worker() -> Self {
        Self {
            profile: SandboxProfile::PageWorker,
            allow_network: false,
            read_only_paths: Vec::new(),
            read_write_paths: Vec::new(),
            memory_limit_bytes: Some(DEFAULT_PAGE_WORKER_MEMORY_LIMIT_BYTES),
            cpu_limit_secs: Some(DEFAULT_PAGE_WORKER_CPU_LIMIT_SECS),
        }
    }

    /// Strictest profile with no configured filesystem paths and no network access.
    #[must_use]
    pub fn strict_no_fs() -> Self {
        Self {
            profile: SandboxProfile::StrictNoFs,
            allow_network: false,
            read_only_paths: Vec::new(),
            read_write_paths: Vec::new(),
            memory_limit_bytes: Some(256 * 1024 * 1024),
            cpu_limit_secs: Some(60),
        }
    }

    /// Profile allowing network access while retaining sensible resource caps.
    #[must_use]
    pub fn network_allowed() -> Self {
        Self {
            profile: SandboxProfile::NetworkAllowed,
            allow_network: true,
            read_only_paths: Vec::new(),
            read_write_paths: Vec::new(),
            memory_limit_bytes: Some(DEFAULT_PAGE_WORKER_MEMORY_LIMIT_BYTES),
            cpu_limit_secs: Some(DEFAULT_PAGE_WORKER_CPU_LIMIT_SECS),
        }
    }

    /// Return a copy of this policy with network access enabled or disabled.
    #[must_use]
    pub fn with_network(mut self, allow_network: bool) -> Self {
        self.allow_network = allow_network;
        self
    }

    /// Return a copy of this policy with an additional read-only path.
    #[must_use]
    pub fn with_read_only_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.read_only_paths.push(path.into());
        self
    }

    /// Return a copy of this policy with an additional read-write path.
    #[must_use]
    pub fn with_read_write_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.read_write_paths.push(path.into());
        self
    }

    /// Return a copy of this policy with an updated memory limit.
    #[must_use]
    pub fn with_memory_limit(mut self, memory_limit_bytes: Option<u64>) -> Self {
        self.memory_limit_bytes = memory_limit_bytes;
        self
    }

    /// Return a copy of this policy with an updated CPU limit.
    #[must_use]
    pub fn with_cpu_limit(mut self, cpu_limit_secs: Option<u64>) -> Self {
        self.cpu_limit_secs = cpu_limit_secs;
        self
    }
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self::page_worker()
    }
}

/// Outcome returned when applying OS sandbox primitives to the current process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxStatus {
    /// `true` if at least one OS-level confinement primitive was actively enforced.
    pub enforced: bool,
    /// Human-readable identifier of the confinement mechanism in effect.
    pub mechanism: String,
    /// Diagnostic notes detailing applied limits, available kernel features, or fallbacks.
    pub notes: Vec<String>,
}
