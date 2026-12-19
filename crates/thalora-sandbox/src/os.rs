use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
#[cfg(target_os = "macos")]
use std::path::Path;
use std::process::Command;

use crate::policy::{SandboxPolicy, SandboxProfile, SandboxStatus};

#[cfg(target_os = "macos")]
const SEATBELT_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

#[cfg(unix)]
const SAFE_PATH: &str = "/usr/bin:/bin";

/// Errors returned while enforcing OS-level sandbox primitives.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// An underlying OS syscall or system call failed.
    #[error("failed to apply OS sandbox primitive ({context}): {source}")]
    Os {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },
    /// The provided sandbox policy is invalid or cannot be represented.
    #[error("invalid sandbox policy: {0}")]
    InvalidPolicy(String),
}

/// Escape a string so it can be safely embedded inside an SBPL double-quoted string literal.
fn escape_sbpl_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => {}
            other => out.push(other),
        }
    }
    out
}

/// Generate a macOS Seatbelt SBPL profile string from a [`SandboxPolicy`].
///
/// The generated profile starts with `(version 1)` and `(deny default)`, permits only
/// the minimal syscalls and read-only runtime libraries needed for process startup and
/// inherited stdio IPC, escapes every configured filesystem path safely, and denies or
/// allows network access according to `policy`.
#[must_use]
pub fn generate_seatbelt_profile(policy: &SandboxPolicy) -> String {
    let mut sbpl = String::with_capacity(512);
    sbpl.push_str("(version 1)\n");
    sbpl.push_str("(deny default)\n");
    sbpl.push_str("(allow process-exec)\n");
    sbpl.push_str("(allow process-info* (target self))\n");
    sbpl.push_str("(allow signal (target self))\n");
    sbpl.push_str("(allow sysctl-read)\n");
    sbpl.push_str("(allow file-read-metadata)\n");
    sbpl.push_str("(allow file-map-executable)\n");
    sbpl.push_str("(allow file-read*\n");
    sbpl.push_str("    (literal \"/dev/null\")\n");
    sbpl.push_str("    (literal \"/dev/random\")\n");
    sbpl.push_str("    (literal \"/dev/urandom\")\n");
    if policy.profile != SandboxProfile::StrictNoFs {
        sbpl.push_str("    (literal \"/\")\n");
        sbpl.push_str("    (subpath \"/bin\")\n");
        sbpl.push_str("    (subpath \"/usr/bin\")\n");
    }
    sbpl.push_str("    (subpath \"/usr/lib\")\n");
    sbpl.push_str("    (subpath \"/System/Library\")\n");
    sbpl.push_str("    (subpath \"/System/Volumes/Preboot/Cryptexes\")\n");
    sbpl.push_str("    (subpath \"/Library/Apple\")\n");
    sbpl.push_str("    (subpath \"/private/var/db/dyld\"))\n");
    sbpl.push_str("(allow file-write-data (literal \"/dev/null\"))\n");

    for path in &policy.read_only_paths {
        let escaped = escape_sbpl_string(&path.to_string_lossy());
        let _ = writeln!(sbpl, "(allow file-read* (subpath \"{escaped}\"))");
    }

    for path in &policy.read_write_paths {
        let escaped = escape_sbpl_string(&path.to_string_lossy());
        let _ = writeln!(
            sbpl,
            "(allow file-read* file-write* (subpath \"{escaped}\"))"
        );
    }

    if policy.allow_network || policy.profile == SandboxProfile::NetworkAllowed {
        sbpl.push_str("(allow network*)\n");
    } else {
        sbpl.push_str("(deny network*)\n");
    }

    sbpl
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
macro_rules! cap_rlimit {
    ($resource:expr, $limit:expr, $context:expr) => {{
        let mut current = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `current` points to a valid writable `libc::rlimit` struct.
        let get_rc = unsafe { libc::getrlimit($resource, &mut current) };
        if get_rc != 0 {
            return Err(SandboxError::Os {
                context: $context,
                source: std::io::Error::last_os_error(),
            });
        }

        #[allow(clippy::unnecessary_cast)]
        let desired = $limit as libc::rlim_t;
        let capped = desired.min(current.rlim_max);
        let next = libc::rlimit {
            rlim_cur: capped,
            rlim_max: capped,
        };
        // SAFETY: `next` points to a valid initialized `libc::rlimit` struct.
        let set_rc = unsafe { libc::setrlimit($resource, &next) };
        if set_rc != 0 {
            return Err(SandboxError::Os {
                context: $context,
                source: std::io::Error::last_os_error(),
            });
        }
        capped
    }};
}

/// Apply OS-level confinement primitives to the **current** process.
///
/// - **Linux**: disables core dumps (`RLIMIT_CORE = 0`), applies configured CPU/memory
///   rlimits, sets `PR_SET_NO_NEW_PRIVS`, and queries Landlock ABI availability via
///   `SYS_landlock_create_ruleset` (gracefully falling back when the running kernel lacks
///   Landlock while keeping `NO_NEW_PRIVS` and resource limits enforced).
/// - **macOS**: disables core dumps (`RLIMIT_CORE = 0`), applies configured CPU rlimit,
///   and reports `/usr/bin/sandbox-exec` availability (Seatbelt confinement is applied at
///   child spawn via [`wrap_command`]).
/// - **Other targets**: returns a non-enforced policy-only fallback status.
pub fn apply_current_process_sandbox(
    policy: &SandboxPolicy,
) -> Result<SandboxStatus, SandboxError> {
    #[cfg(target_os = "linux")]
    {
        let mut notes = vec![format!(
            "profile={:?}, allow_network={}",
            policy.profile, policy.allow_network
        )];

        let _ = cap_rlimit!(libc::RLIMIT_CORE, 0u64, "setrlimit(RLIMIT_CORE)");
        notes.push("RLIMIT_CORE set to 0".to_string());

        if let Some(cpu_secs) = policy.cpu_limit_secs {
            let applied = cap_rlimit!(libc::RLIMIT_CPU, cpu_secs, "setrlimit(RLIMIT_CPU)");
            notes.push(format!("RLIMIT_CPU capped at {applied}s"));
        }

        if let Some(mem_bytes) = policy.memory_limit_bytes {
            let applied = cap_rlimit!(libc::RLIMIT_AS, mem_bytes, "setrlimit(RLIMIT_AS)");
            notes.push(format!("RLIMIT_AS capped at {applied} bytes"));
        }

        const ONE: libc::c_ulong = 1;
        const ZERO: libc::c_ulong = 0;
        // SAFETY: `PR_SET_NO_NEW_PRIVS` takes `(1, 0, 0, 0)` and has no pointer arguments.
        let prctl_rc = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, ONE, ZERO, ZERO, ZERO) };
        if prctl_rc != 0 {
            return Err(SandboxError::Os {
                context: "prctl(PR_SET_NO_NEW_PRIVS)",
                source: std::io::Error::last_os_error(),
            });
        }
        notes.push("PR_SET_NO_NEW_PRIVS enabled".to_string());

        // Linux UAPI `LANDLOCK_CREATE_RULESET_VERSION = 1U << 0`.
        const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1;
        // SAFETY: Querying Landlock ABI version passes a NULL ruleset pointer, 0 size,
        // and the `LANDLOCK_CREATE_RULESET_VERSION` flag per `landlock_create_ruleset(2)`.
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<libc::c_void>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };

        let mechanism = if abi >= 1 {
            notes.push(format!("landlock ABI v{abi} available"));
            format!("linux-prctl-landlock-v{abi}")
        } else {
            let err = std::io::Error::last_os_error();
            notes.push(format!(
                "landlock unavailable ({err}); keeping PR_SET_NO_NEW_PRIVS and rlimits enforced"
            ));
            "linux-prctl-rlimit".to_string()
        };

        Ok(SandboxStatus {
            enforced: true,
            mechanism,
            notes,
        })
    }

    #[cfg(target_os = "macos")]
    {
        let mut notes = vec![format!(
            "profile={:?}, allow_network={}",
            policy.profile, policy.allow_network
        )];

        let _ = cap_rlimit!(libc::RLIMIT_CORE, 0u64, "setrlimit(RLIMIT_CORE)");
        notes.push("RLIMIT_CORE set to 0".to_string());

        if let Some(cpu_secs) = policy.cpu_limit_secs {
            let applied = cap_rlimit!(libc::RLIMIT_CPU, cpu_secs, "setrlimit(RLIMIT_CPU)");
            notes.push(format!("RLIMIT_CPU capped at {applied}s"));
        }

        if let Some(mem_bytes) = policy.memory_limit_bytes {
            notes.push(format!(
                "memory_limit_bytes={mem_bytes} recorded (RLIMIT_AS skipped on macOS due to dyld shared cache layout)"
            ));
        }

        let seatbelt_available = Path::new(SEATBELT_EXEC_PATH).exists();
        let mechanism = if seatbelt_available {
            notes.push(
                "seatbelt-exec available at /usr/bin/sandbox-exec (applied on child spawn via wrap_command)"
                    .to_string(),
            );
            "macos-seatbelt-exec".to_string()
        } else {
            notes.push("/usr/bin/sandbox-exec not found; rlimit confinement only".to_string());
            "macos-rlimit".to_string()
        };

        Ok(SandboxStatus {
            enforced: true,
            mechanism,
            notes,
        })
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Ok(SandboxStatus {
            enforced: false,
            mechanism: "policy-only".to_string(),
            notes: vec![
                format!(
                    "profile={:?}, allow_network={}",
                    policy.profile, policy.allow_network
                ),
                "no native OS sandbox backend on this target; policy-only fallback".to_string(),
            ],
        })
    }
}

/// Build a [`Command`] configured to run `program` with `args` under `policy`.
///
/// Always scrubs the inherited environment (`env_clear()` plus a minimal safe `PATH` on Unix).
/// On macOS, when `/usr/bin/sandbox-exec` exists and `policy.profile` is not
/// [`SandboxProfile::NetworkAllowed`], wraps execution with `/usr/bin/sandbox-exec -p <sbpl>`.
#[must_use]
pub fn wrap_command(program: &OsStr, args: &[OsString], policy: &SandboxPolicy) -> Command {
    #[cfg(target_os = "macos")]
    {
        if Path::new(SEATBELT_EXEC_PATH).exists()
            && policy.profile != SandboxProfile::NetworkAllowed
        {
            let mut effective_policy = policy.clone();
            let program_path = Path::new(program);
            if program_path.is_absolute()
                && !program_path.starts_with("/bin")
                && !program_path.starts_with("/usr/bin")
            {
                effective_policy
                    .read_only_paths
                    .push(program_path.to_path_buf());
            }

            let sbpl = generate_seatbelt_profile(&effective_policy);
            let mut cmd = Command::new(SEATBELT_EXEC_PATH);
            cmd.arg("-p").arg(sbpl).arg(program).args(args);
            cmd.env_clear();
            cmd.env("PATH", SAFE_PATH);
            return cmd;
        }

        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd.env_clear();
        cmd.env("PATH", SAFE_PATH);
        cmd
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = policy;
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd.env_clear();
        #[cfg(unix)]
        cmd.env("PATH", SAFE_PATH);
        cmd
    }
}
