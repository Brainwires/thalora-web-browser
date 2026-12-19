# Thalora architecture

This document describes where Thalora is and where it is going. It is the
reference for the re-architecture that started in October 2026; update it
when a phase lands or a decision changes.

## Goals and non-goals

- One browser that AI agents (over MCP, later CDP) and humans (a GPUI desktop shell) use
  together, on the same live sessions.
- We own the engine end to end, so we decide what pages can observe. Nothing
  page-visible may reveal that an agent is driving.
- **Non-goal: Chromium, CEF or Blink**, in any form. Using them would give
  up the reason the project exists.
- Pure-Rust where it is mature (DOM, style, layout, paint, networking); V8 for
  JavaScript, because no Rust engine can run real-world SPA bundles at
  usable speed.

## Today

Thalora runs a live, engine-neutral arena DOM (`crates/thalora-dom`) with Shadow DOM,
`ElementState` pseudo-classes, and `DirtyFlags`, paired with V8 page JavaScript via the
Brainwires deno fork (`deno_web_page` / `deno_core` 0.413 / `rusty_v8` `156.0.0+denext.6`,
**16/16 corpus pages passing**):

```
MCP tool (stdio / authenticated HTTP+SSE) or CDP WebSocket (thalora cdp)
  └─▶ BrowserThread (per session, spawned from V8 root thread)
        └─▶ HeadlessWebBrowser
              ├─ reqwest + thalora-net (partitioned disk cache, profiles, downloads, intercept/log)
              ├─ thalora-sandbox (Seatbelt / Linux Landlock+NO_NEW_PRIVS, framed IPC, crash-isolated workers)
              ├─ PageDom ─▶ deno_web_page::PageRuntime (V8) + thalora_dom::Document + FrameTree (iframes)
              ├─ thalora-render ─▶ CSS Cascade 5 → Taffy + cosmic-text → DisplayList → hit-test / tiny-skia raster + SoM
              ├─ thalora-gpui ─▶ DisplayList→GPUI scene bridge, multi-tab chrome, A11y tree, invisible agent overlays & HITL
              └─ NodeId-backed RefTable + incremental diffs (diff: true) + layout boxes (include_boxes: true)
```

- **Live DOM + V8 scripts (16/16 corpus):** Classic scripts, ES modules (`<script type="module">`
  with top-level `await`), `MutationObserver`, `customElements`, `document.write`/`currentScript`,
  bidirectional Rust↔JS `document.cookie`, same-document `#hash` (`hashchange`), timers, `fetch`,
  `WebSocket`, CORS, watchdog timeouts (10 s) and per-page heap limits (512 MiB).
- **Zero `scraper` / `kuchikiki`:** All rendering, readability, scraping, and web-search extraction
  run directly on `thalora-dom` and `thalora-render`.
- **Agent snapshots & screenshots:** `browser_snapshot` issues generation-checked `NodeId` refs
  (including Shadow DOM + `<slot>` and iframe-scoped `f1:eN` refs), supports incremental `diff: true`
  and `include_boxes: true`; `browser_screenshot` renders real decoded images and Set-of-Mark
  `annotate_refs: true` badges without mutating the DOM.
- **Hardened MCP & CDP transports:** Both HTTP MCP (`127.0.0.1:8080`) and CDP WebSocket
  (`thalora cdp --port 9222`) default to loopback with DNS-rebinding `Host` checks and cross-origin
  `Origin` rejection (`403`); HTTP MCP also supports constant-time bearer auth, SSE, and `DELETE /mcp`.

Workspace crates:

| Crate | Status | Purpose |
|---|---|---|
| `crates/thalora-dom` | **Live** | Engine-neutral arena DOM: html5ever, `selectors`, Shadow DOM + `<slot>`, `ElementState`, `DirtyFlags`, `DomRange`, mutation records |
| `crates/thalora-render` | **Live** | CSS Cascade 5, Taffy + `cosmic-text` layout, retained `DisplayList` IR, compositor hit-testing, `tiny-skia` rasterizer + SoM overlays |
| `crates/thalora-net` | **Live** | Partitioned disk HTTP cache (`ETag`/304), encrypted/ephemeral profiles, safe `DownloadManager`, `NetworkInterceptor` & `NetworkLog` |
| `crates/thalora-sandbox` | **Live** | Cross-platform OS confinement (macOS Seatbelt / Linux `PR_SET_NO_NEW_PRIVS` + Landlock), framed IPC, crash-isolated worker supervisor |
| `crates/thalora-gpui` | **Live** | GPUI scene bridge, multi-tab browser chrome/omnibox/find-in-page, Shadow-aware A11y tree, invisible agent overlays, HITL coordinator & prompt-injection guard |
| `crates/thalora-cdp` | **Live** | Real CDP HTTP discovery (`/json/version`, `/json/list`) + WebSocket JSON-RPC server across 9 domains |
| `crates/thalora-webrtc` | **Live (opt-in)** | Native `rtci` WebRTC integration with SSRF `NetGate` (`--features webrtc`) |

## Phases

| Phase | Content | Exit criterion |
|---|---|---|
| **0** | V8 stabilization & security hygiene: HTTP MCP auth/DNS-rebinding/SSE, `NodeId` + diffed snapshots, ES modules, Rust↔V8 cookie & URL sync, V8 startup snapshot, restored V8 CI baselines | V8 corpus/WPT/fingerprint green in CI; ES-module SPAs work; hardened HTTP MCP |
| **1** | `thalora-render`: Stylo + Taffy + Parley + Display List + hit-testing on live `thalora-dom`; Shadow DOM; remove `scraper`/`kuchikiki`; real CSSOM geometry APIs; unified trusted input | Visual reftests green; layout-aware snapshots & SoM; zero synthetic `isTrusted: false` input hacks |
| **2** | `thalora-net` (disk cache, persistent profiles, downloads, TLS/H2 fingerprint) + `thalora-sandbox` (OS-confined multi-process renderers, OOPIF `<iframe>`s) | Page worker crash/compromise isolated from host & vault; cross-origin iframes work |
| **3** | `crates/thalora-gpui` desktop shell (tabs, omnibox, reader mode, vault UI, IME, AccessKit) + shared live UX/AX sessions + invisible agent chrome overlays + HITL handoff | Daily-driver 60fps GPUI browser; seamless Human↔AI handoff with zero DOM leakage |
| **4** | `thalora-cdp` WebSocket server, `thalora-webidl` codegen, IndexedDB/Service Workers/Canvas+WebGPU/Media, cross-platform packaging & notarization | Playwright drives Thalora undetectably; packaged macOS/Win/Linux releases |

## Decisions log

- 2026-10-15: V8 via Brainwires deno fork (`deno_core`); no Chromium/CEF permanently; wasm (`web-sys`) target dropped; AI memory reduced to encrypted credential vault; mock CDP domains removed.
- 2026-11-23: Avalonia GUI removed in favor of GPUI ([GPUI_PLAN.md](GPUI_PLAN.md)). Boa, `thalora-browser-apis`, `wasmtime`, and legacy async `webrtc` removed; V8 (`deno_web_page`) + `thalora-dom` accepted ([A3_V8_DESIGN.md](A3_V8_DESIGN.md)).
- 2026-11-23: Because `deno_v8` builds with the V8 sandbox off, untrusted page JS must run in OS-sandboxed page processes (Phase 2) before shipping the human desktop shell or Denext A5 integration.

## Measurement

| Tool | What it measures |
|---|---|
| `cargo xtask wpt` | web-platform-tests testharness results per directory, against a pinned WPT commit |
| `cargo test --test mcp_tests corpus -- --ignored` | Page corpus through the real MCP binary, including interactive `steps`; writes `tests/corpus/scoreboard.json` with `THALORA_CORPUS_WRITE=1` |
| `cargo xtask fingerprint-dump` / `fingerprint-diff` | Global-object shape (descriptors, `toString`, enumeration order) against a Chrome reference dump |
