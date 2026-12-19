//! Cross-platform OS sandboxing, framed IPC, and crash-isolated worker supervision
//! for Thalora page processes.

pub mod ipc;
pub mod os;
pub mod policy;
pub mod supervisor;

pub use ipc::{IpcError, MAX_FRAME_BYTES, WorkerRequest, WorkerResponse, read_frame, write_frame};
pub use os::{
    SandboxError, apply_current_process_sandbox, generate_seatbelt_profile, wrap_command,
};
pub use policy::{
    DEFAULT_PAGE_WORKER_CPU_LIMIT_SECS, DEFAULT_PAGE_WORKER_MEMORY_LIMIT_BYTES, SandboxPolicy,
    SandboxProfile, SandboxStatus,
};
pub use supervisor::{WorkerError, WorkerSupervisor};

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    #[test]
    fn seatbelt_profile_page_worker_defaults() {
        let policy = SandboxPolicy::page_worker();
        assert_eq!(policy.profile, SandboxProfile::PageWorker);
        assert!(!policy.allow_network);
        assert!(policy.read_write_paths.is_empty());
        assert_eq!(
            policy.memory_limit_bytes,
            Some(DEFAULT_PAGE_WORKER_MEMORY_LIMIT_BYTES)
        );
        assert_eq!(
            policy.cpu_limit_secs,
            Some(DEFAULT_PAGE_WORKER_CPU_LIMIT_SECS)
        );

        let sbpl = generate_seatbelt_profile(&policy);
        assert!(sbpl.starts_with("(version 1)\n(deny default)\n"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(!sbpl.contains("(allow network*)"));
        assert!(sbpl.contains("(subpath \"/usr/lib\")"));
    }

    #[test]
    fn seatbelt_profile_network_allowed_and_strict_no_fs() {
        let net_sbpl = generate_seatbelt_profile(&SandboxPolicy::network_allowed());
        assert!(net_sbpl.contains("(allow network*)"));
        assert!(!net_sbpl.contains("(deny network*)"));

        let strict_sbpl = generate_seatbelt_profile(&SandboxPolicy::strict_no_fs());
        assert!(strict_sbpl.contains("(deny network*)"));
        assert!(!strict_sbpl.contains("(subpath \"/bin\")"));
        assert!(!strict_sbpl.contains("(subpath \"/usr/bin\")"));
    }

    #[test]
    fn seatbelt_profile_escapes_special_characters_and_temp_paths() {
        let temp_ro = tempfile::tempdir().expect("create read-only tempdir");
        let temp_rw = tempfile::tempdir().expect("create read-write tempdir");

        let adversarial = PathBuf::from("/tmp/evil \"quote\"\\slash\n(allow default)\r\t\0tail");
        let policy = SandboxPolicy::page_worker()
            .with_read_only_path(temp_ro.path())
            .with_read_only_path(&adversarial)
            .with_read_write_path(temp_rw.path());

        let sbpl = generate_seatbelt_profile(&policy);

        // Adversarial path must be safely escaped inside a single SBPL string literal
        // so it cannot break out and inject a top-level `(allow default)` rule.
        assert!(sbpl.contains(
            "(allow file-read* (subpath \"/tmp/evil \\\"quote\\\"\\\\slash\\n(allow default)\\r\\ttail\"))"
        ));
        assert!(
            !sbpl.lines().any(|line| line.trim() == "(allow default)"),
            "escaped path must never inject a standalone (allow default) directive"
        );
        let ro_escaped = temp_ro.path().to_string_lossy().replace('\\', "\\\\");
        let rw_escaped = temp_rw.path().to_string_lossy().replace('\\', "\\\\");
        assert!(sbpl.contains(&format!("(allow file-read* (subpath \"{ro_escaped}\"))")));
        assert!(sbpl.contains(&format!(
            "(allow file-read* file-write* (subpath \"{rw_escaped}\"))"
        )));
    }

    #[test]
    fn ipc_round_trip_all_request_and_response_variants() {
        let requests = vec![
            WorkerRequest::Ping,
            WorkerRequest::Navigate {
                url: "https://example.com/page".to_string(),
                html: "<html><body><h1>Hello</h1></body></html>".to_string(),
            },
            WorkerRequest::Eval {
                script: "document.title".to_string(),
            },
            WorkerRequest::Shutdown,
        ];

        let mut wire = Vec::new();
        for req in &requests {
            write_frame(&mut wire, req).expect("write request frame");
        }

        let mut cursor = Cursor::new(wire);
        for expected in &requests {
            let decoded: WorkerRequest = read_frame(&mut cursor).expect("read request frame");
            assert_eq!(&decoded, expected);
        }
        assert!(matches!(
            read_frame::<_, WorkerRequest>(&mut cursor),
            Err(IpcError::Eof)
        ));

        let responses = vec![
            WorkerResponse::Pong,
            WorkerResponse::Ok {
                payload: json!({ "title": "Example", "count": 3 }),
            },
            WorkerResponse::Err {
                message: "script threw ReferenceError".to_string(),
            },
        ];

        let mut resp_wire = Vec::new();
        for resp in &responses {
            write_frame(&mut resp_wire, resp).expect("write response frame");
        }

        let mut resp_cursor = Cursor::new(resp_wire);
        for expected in &responses {
            let decoded: WorkerResponse = read_frame(&mut resp_cursor).expect("read response");
            assert_eq!(&decoded, expected);
        }
        assert!(matches!(
            read_frame::<_, WorkerResponse>(&mut resp_cursor),
            Err(IpcError::Eof)
        ));
    }

    #[test]
    fn ipc_rejects_oversized_frame_on_read_and_write() {
        let oversized_len = u32::try_from(MAX_FRAME_BYTES + 1).expect("fits in u32");
        let mut reader = Cursor::new(oversized_len.to_be_bytes());
        let read_err = read_frame::<_, WorkerResponse>(&mut reader).unwrap_err();
        assert!(matches!(
            read_err,
            IpcError::FrameTooLarge { size, max }
                if size == MAX_FRAME_BYTES + 1 && max == MAX_FRAME_BYTES
        ));

        let huge_request = WorkerRequest::Eval {
            script: "a".repeat(MAX_FRAME_BYTES + 16),
        };
        let mut sink = Vec::new();
        let write_err = write_frame(&mut sink, &huge_request).unwrap_err();
        assert!(matches!(
            write_err,
            IpcError::FrameTooLarge { size, max }
                if size > MAX_FRAME_BYTES && max == MAX_FRAME_BYTES
        ));
        assert!(sink.is_empty());
    }

    #[test]
    fn ipc_rejects_truncated_eof() {
        // Empty stream -> clean EOF
        let mut empty = Cursor::new(Vec::<u8>::new());
        assert!(matches!(
            read_frame::<_, WorkerResponse>(&mut empty),
            Err(IpcError::Eof)
        ));

        // Partial 4-byte length prefix -> UnexpectedEof
        let mut partial_header = Cursor::new(vec![0u8, 0u8]);
        assert!(matches!(
            read_frame::<_, WorkerResponse>(&mut partial_header),
            Err(IpcError::UnexpectedEof)
        ));

        // Complete length prefix claiming 64 bytes, but only 5 payload bytes present -> UnexpectedEof
        let mut partial_body = Vec::new();
        partial_body.extend_from_slice(&64u32.to_be_bytes());
        partial_body.extend_from_slice(b"{\"typ");
        let mut body_cursor = Cursor::new(partial_body);
        assert!(matches!(
            read_frame::<_, WorkerResponse>(&mut body_cursor),
            Err(IpcError::UnexpectedEof)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn supervisor_detects_subprocess_crash_without_panicking() {
        let mut supervisor =
            WorkerSupervisor::spawn("/bin/sh", ["-c", "exit 42"], SandboxPolicy::page_worker())
                .expect("spawn crashing worker");

        let err = supervisor.request(&WorkerRequest::Ping).unwrap_err();
        match err {
            WorkerError::Crashed {
                exit_code: Some(42),
                signal: None,
            } => {}
            other => panic!(
                "expected WorkerError::Crashed {{ exit_code: Some(42), signal: None }}, got {other:?}"
            ),
        }
    }

    #[cfg(unix)]
    #[test]
    fn supervisor_receives_framed_response_from_subprocess() {
        // `{"type":"pong"}` is 15 bytes (0x0f == octal 017).
        let script = r#"printf '\000\000\000\017{"type":"pong"}'"#;
        let mut supervisor =
            WorkerSupervisor::spawn("/bin/sh", ["-c", script], SandboxPolicy::page_worker())
                .expect("spawn framed response worker");

        let response = supervisor.recv().expect("receive framed Pong");
        assert_eq!(response, WorkerResponse::Pong);

        let status = supervisor.wait().expect("wait for worker exit");
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_framed_echo_under_sandbox() {
        use std::ffi::OsStr;
        use std::process::Stdio;

        let mut cmd = wrap_command(OsStr::new("/bin/cat"), &[], &SandboxPolicy::page_worker());
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().expect("spawn /bin/cat echo worker");
        let mut stdin = child.stdin.take().expect("child stdin");
        let mut stdout = child.stdout.take().expect("child stdout");

        let msg1 = WorkerResponse::Pong;
        let msg2 = WorkerResponse::Ok {
            payload: json!({ "status": "ok", "nested": [1, 2, 3] }),
        };

        write_frame(&mut stdin, &msg1).expect("write first frame");
        let echoed1: WorkerResponse = read_frame(&mut stdout).expect("read first echoed frame");
        assert_eq!(echoed1, msg1);

        write_frame(&mut stdin, &msg2).expect("write second frame");
        let echoed2: WorkerResponse = read_frame(&mut stdout).expect("read second echoed frame");
        assert_eq!(echoed2, msg2);

        drop(stdin);
        assert!(matches!(
            read_frame::<_, WorkerResponse>(&mut stdout),
            Err(IpcError::Eof)
        ));

        let status = child.wait().expect("wait for /bin/cat");
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn supervisor_drop_cleans_up_running_worker() {
        let supervisor = WorkerSupervisor::spawn(
            "/bin/cat",
            std::iter::empty::<&str>(),
            SandboxPolicy::page_worker(),
        )
        .expect("spawn lingering /bin/cat worker");
        assert!(supervisor.id() > 0);
        drop(supervisor);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn apply_current_process_sandbox_in_isolated_child() {
        const CHILD_ENV: &str = "THALORA_SANDBOX_CHILD_TEST";

        if std::env::var_os(CHILD_ENV).is_some() {
            let status = apply_current_process_sandbox(&SandboxPolicy::page_worker())
                .expect("apply_current_process_sandbox should succeed in child");
            assert!(status.enforced, "expected sandbox enforcement: {status:?}");
            assert!(!status.mechanism.is_empty());

            let mut core_limit = libc::rlimit {
                rlim_cur: 1,
                rlim_max: 1,
            };
            // SAFETY: `core_limit` is a valid writable `libc::rlimit`.
            let rc = unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut core_limit) };
            assert_eq!(rc, 0);
            assert_eq!(core_limit.rlim_cur, 0);
            assert_eq!(core_limit.rlim_max, 0);

            #[cfg(target_os = "linux")]
            {
                const ZERO: libc::c_ulong = 0;
                // SAFETY: `PR_GET_NO_NEW_PRIVS` queries the process flag with zero args.
                let nnp = unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, ZERO, ZERO, ZERO, ZERO) };
                assert_eq!(nnp, 1, "PR_SET_NO_NEW_PRIVS should be active on Linux");
            }
            return;
        }

        let current_exe = std::env::current_exe().expect("locate current test executable");
        let output = std::process::Command::new(current_exe)
            .arg("--exact")
            .arg("tests::apply_current_process_sandbox_in_isolated_child")
            .arg("--test-threads=1")
            .env(CHILD_ENV, "1")
            .output()
            .expect("spawn isolated sandbox child test");

        assert!(
            output.status.success(),
            "isolated sandbox child test failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
