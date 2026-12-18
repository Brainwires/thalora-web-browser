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

Thalora runs a live, engine-neutral arena DOM (`crates/thalora-dom`) paired with
V8 page JavaScript via the Brainwires deno fork (`deno_web_page` / `deno_core`
0.413 / `rusty_v8` `156.0.0+denext.6`):

```
MCP tool (stdio or authenticated Streamable HTTP/SSE)
  └─▶ BrowserThread (per session, spawned from V8 root thread)
        └─▶ HeadlessWebBrowser
              ├─ reqwest fetch, cookies, SSRF guard, CSP/HSTS/SRI/mixed-content
              ├─ PageDom ─▶ deno_web_page::PageRuntime (V8) + thalora_dom::Document
              └─ NodeId-backed RefTable + incremental snapshot diffs (diff: true)
snapshot / page text / a11y ─▶ read live thalora_dom::Document directly
layout / screenshot / readability ─▶ legacy scraper path (Phase 1 replacement)
```

- **Live DOM + V8 scripts:** Classic scripts (inline, external, `defer`, `async`),
  promises (`evaluate_json_async`), timers, `fetch`, `WebSocket`, CORS, opaque
  network errors, trusted clicks, watchdog timeouts (10 s) and per-page heap
  limits (512 MiB) are live. Static mode (`THALORA_JS=0`) remains available.
- **Agent snapshots:** `browser_snapshot` issues generation-checked `NodeId`-backed
  refs (surviving sibling insertion and catching detachment) and supports
  incremental diffs (`diff: true`).
- **HTTP MCP transport:** Loopback-by-default (`127.0.0.1:8080`), DNS-rebinding
  `Host` check, cross-origin `Origin` rejection, constant-time bearer auth
  (`THALORA_MCP_TOKEN`), SSE (`GET /mcp`, `Accept: text/event-stream`), and
  session teardown (`DELETE /mcp`).

Remaining architectural gaps:

- **Hand-rolled CSS & placeholder paint.** `src/engine/renderer/` still re-parses
  HTML via `scraper`, uses a hand-rolled CSS cascade (`lightningcss` + string
  hacks), Taffy 0.5, and a `tiny-skia` placeholder painter (no real `<img>`/`<svg>`
  paint, no hit-testing, no incremental relayout). Moving to Stylo + Taffy/Parley
  + Display List is Phase 1.
- **V8 web-platform gaps.** ES modules (`<script type="module">`), Rust↔V8 cookie
  and URL sync, dynamic `<script>` insertion hook, V8 startup snapshots, Shadow
  DOM, `<iframe>`s, and WebIDL-generated bindings.
- **Single-process execution with V8 sandbox off.** Multi-process OS sandboxing
  (Seatbelt / Landlock+seccomp / AppContainer) is Phase 2 — required before
  exposing the human desktop shell to untrusted sites.
- **No desktop UI yet.** Avalonia was removed; the GPUI desktop shell + live
  Human↔AI co-browsing is Phase 3 ([GPUI_PLAN.md](GPUI_PLAN.md)).

## Target

```
 Host Process (Trusted: GPUI Chrome, Vault, Profile DB, MCP/CDP, thalora-net)
   ▲   ▲
   │   └── IPC: Nav / Trusted Input / Queries ↔ Display Lists / Snapshots / Events
   ▼
 Sandboxed Page Process (Per Site-Instance: Seatbelt / Landlock / AppContainer)
   ┌───────────────────────────────────────────────────────────────────────┐
   │  V8 isolate (deno_web_page) ◀─WebIDL─▶ thalora-dom (live, Shadow,    │
   │        │ HTML event loop               mutation journal, dirty bits)  │
   │        ▼                                          │                   │
   │  Stylo (cascade) → Taffy+Parley (layout) → DisplayList + Hit-Testing │
   └───────────────────────────────────────────────────────────────────────┘
```

Workspace crates (existing + planned):

| Crate | Status | Purpose |
|---|---|---|
| `crates/thalora-dom` | **Live** | Engine-neutral arena DOM: html5ever parse/serialize, `selectors` matching, mutation records, `NodeId` refs (adding Shadow DOM + dirty bits) |
| `crates/thalora-webrtc` | **In progress** | Native `rtci` WebRTC integration with SSRF `NetGate` |
| `crates/thalora-render` | Planned (P1) | Stylo + Taffy + Parley + retained Display List + hit-testing + headless raster/SoM |
| `crates/thalora-net` | Planned (P2) | Disk HTTP cache, encrypted profile store, cookies, downloads, real TLS/H2 fingerprint control |
| `crates/thalora-sandbox` | Planned (P2) | Multi-process page worker + OS confinement (Seatbelt / Landlock+seccomp / AppContainer) |
| `crates/thalora-gpui` | Planned (P3) | GPUI desktop shell, WebViewport `Element`, AccessKit a11y, live Human↔AI co-browsing + HITL |
| `crates/thalora-cdp` | Planned (P4) | Real CDP WebSocket endpoint (Playwright, Puppeteer, DevTools) |
| `crates/thalora-webidl` | Planned (P4) | Vendored WebIDL + Chrome overlay codegen for zero-drift JS fingerprint |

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
