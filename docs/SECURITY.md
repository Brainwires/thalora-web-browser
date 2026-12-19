# Security Policy

This document describes Thalora's current security model, configuration, and known trust boundaries (updated for the V8 `deno_web_page` runtime).

## Defense-in-Depth Layers

### 1. Encrypted Credential Vault & Secret Isolation
- **At rest:** AES-256-GCM authenticated encryption with Argon2id key derivation, per-credential random salt and nonce, and 128-bit authentication tags (`src/features/credential_vault/`).
- **Master password:** Set `THALORA_MASTER_PASSWORD` (minimum 32 characters) for vault encryption/decryption.
- **Page & agent isolation:** Credentials filled via `browser_fill_credential` are stored in a side table keyed by `NodeId` inside `PageDom` (`src/engine/browser/page_dom.rs`). They are merged only into the matching form's submission and are never serialized into HTML, accessibility trees, `browser_snapshot`, or `browser_eval` results.

### 2. Page JavaScript Isolation (V8 via `deno_web_page`)
- **Capability restriction by construction:** Page runtimes compose only web-platform extensions plus `deno_web_page`. No `Deno.*` namespace, Node compatibility layer, filesystem, env, FFI, subprocess, or raw listening-socket ops are registered in page isolates.
- **Per-page resource limits:** Each top-level page runs in its own V8 isolate with a configurable heap limit (`THALORA_JS_HEAP_LIMIT_MB`, default 512 MiB) and a process-wide watchdog (`THALORA_JS_SCRIPT_TIMEOUT_MS`, default 10 s) that calls `terminate_execution()` on runaway scripts.
- **Web security enforcement:** Content-Security-Policy (including nonces and SHA-256 hashes), Subresource Integrity (SRI), CORS, HSTS upgrades, `X-Content-Type-Options: nosniff`, mixed-content blocking, and origin-scoped `localStorage`.
- **Known limitation (tracked for Phase 2):** The Brainwires `deno_v8` prebuilt archive currently builds with `v8_enable_sandbox` **off** (see `docs/A3_V8_DESIGN.md`). Until multi-process OS sandboxing (Seatbelt / Landlock + seccomp / AppContainer) lands in Phase 2, the OS process is the memory-safety boundary for untrusted page JS. Do not run untrusted pages in the same OS process as privileged host secrets.

### 3. SSRF Prevention
- **Host & DNS enforcement:** Navigation and subresource fetches use `SsrfProtection` + `PublicOnlyResolver` (`src/engine/security/ssrf.rs`) and re-validate every HTTP redirect target.
- **Page `fetch` / `WebSocket` enforcement:** `deno_web_page` enforces `denyAddresses` on loopback, RFC1918 private networks, link-local / cloud metadata (`169.254.0.0/16`, `fe80::/10`), multicast, and IPv6 ULA (`fc00::/7`).
- **Loopback test hook:** Only debug builds or `--features test-hooks` honor `THALORA_ALLOW_LOOPBACK=1`, and only for loopback addresses.

### 4. HTTP MCP Transport Hardening (`--transport http`)
- **Loopback by default:** `thalora server --transport http` binds `127.0.0.1:8080` by default.
- **Fail-closed remote binds:** Binding a non-loopback address (such as `0.0.0.0`) refuses to start unless a bearer token (`--auth-token` / `THALORA_MCP_TOKEN`, minimum 16 characters) is configured, or `--allow-insecure-remote` / `THALORA_ALLOW_INSECURE_HTTP=1` is explicitly passed for a trusted private network.
- **DNS-rebinding & CSRF protection:** Loopback servers validate the `Host` header against loopback addresses and reject cross-origin browser `Origin` headers with `403 Forbidden`. Bearer tokens are verified in constant time (`Authorization: Bearer <token>`).
- **Session lifecycle:** `DELETE /mcp` terminates sessions and shuts down their worker threads; concurrent sessions are capped (`THALORA_MAX_MCP_SESSIONS`, default 64).

### 5. Session VFS Isolation
- Session VFS instances validate `session_id` against path traversal (`sanitize_session_id`), keep page state isolated from host state, and encrypt persisted session VFS files with a key derived from `THALORA_SESSION_SECRET`.

## Security Configuration Summary

| Variable / Flag | Purpose |
|---|---|
| `THALORA_MASTER_PASSWORD` | Master password (32+ chars) for encrypted credential vault |
| `THALORA_SESSION_SECRET` | Secret key material for encrypted session VFS persistence |
| `THALORA_MCP_TOKEN` / `--auth-token` | Bearer token (16+ chars) for HTTP MCP `/mcp` endpoints |
| `THALORA_ALLOW_INSECURE_HTTP` / `--allow-insecure-remote` | Explicit opt-in for unauthenticated non-loopback HTTP MCP (private networks only) |
| `THALORA_JS=0` | Disable page JavaScript (static HTML mode) |
| `THALORA_JS_SCRIPT_TIMEOUT_MS` | Per-call V8 watchdog timeout (default `10000`) |
| `THALORA_JS_HEAP_LIMIT_MB` | Per-page V8 heap cap in MiB (default `512`) |

## Reporting Security Vulnerabilities

Report security issues to **security@brainwires.com** with reproduction steps, impact, and any suggested fix. We aim to respond within 48 hours under a 90-day coordinated disclosure window.
