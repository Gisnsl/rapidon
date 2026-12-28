# RAPIDON Round 5f — integration (engine / driver / security / identity / CDP)

Agent و/F. Scope touched: `vendor/obscura/**`,
`crates/rapidon-engine/**`, `crates/rapidon-webdriver/**`
(+ new `src/cdp.rs`), `tests/round5_f*.py`,
`tests/round5_f_playwright_test.mjs`, this file. Python SDK,
`rapidon-network`, `rapidon-capture`, FFI were **not** modified;
capture timings/initiator flow through the existing
`ExchangeMeta`/`record_with_initiator` surface.

## Test evidence (measured 2026-12-26)

| Suite | Result |
|---|---|
| `tests/round5_f_driver_test.py` (release, norender) | **90/90** |
| `tests/round5_f_driver_test.py` (release-dist, render) | **92/92** (print header/footer + CDP IO stream become real) |
| `tests/round5_b_driver_test.py` regression | **58/58** |
| `tests/round4_driver_test.py` regression | 79/80 — `hidden element rect stays zero` also fails on the pre-round binary (verified against the old release-dist), pre-existing |
| `cargo test --release -p rapidon-engine --lib` | 14/14 (incl. expanded CSS validator) |
| `cargo test --release -p rapidon-webdriver --bin` | 15/15 |
| vendor `eventsource::parser_dispatches_blocks` | 1/1 |
| `tests/round5_f_cdp_matrix.py` | 50/54 methods supported on norender (screenshot/print are render-only errors; IO.read on a missing handle errors honestly; unknown method -32601) |
| Playwright `connectOverCDP` | connects, 1 context discovered; `page.goto` load wait times out (see Remaining) |
| Puppeteer | not installed anywhere in the workspace (searched); not tested, not faked |

## Closed items

- **A16 HTTPS automated**: test generates a CA + leaf and a
  self-signed leaf with openssl; navigation succeeds with the
  CA via `SSL_CERT_FILE`, self-signed is rejected by default.
- **A20 persistent storage**: `rapidon:options.userDataDir`
  (or Chrome `--user-data-dir=`). Cookies + localStorage
  survive session delete, driver restart, and SIGTERM
  shutdown. Directory is created owner-only (0700 on Unix);
  `Browser::save_storage()` runs on delete/shutdown/channel
  close.
- **B23 proxy proof**: recording forward proxy proves
  absolute-form navigation + subresource + fetch + XHR and
  CONNECT for WebSocket, with Proxy-Authorization. Dead proxy:
  navigation fails and the origin hit count stays **0** (no
  silent direct fallback). EventSource uses the same context
  HTTP client (proxy/SSRF/TLS policy apply).
- **C18 connection recovery**: stale session id →
  `invalid session id`, `/status` stays ready, new session
  works; abrupt client disconnect mid-request does not wedge
  the driver; a dead session thread is forgotten on send
  failure instead of hanging.
- **C22 pageLoadStrategy**: `none` is real commit-point
  return (vendor `WaitUntil::Commit`; the script/subresource
  phase is deferred to the next observing command's settle),
  `eager` returns at DOMContentLoaded with no settle tail,
  `normal` unchanged. Measured against a 2 s parser script:
  none < 1.2 s with title committed, eager ≥ 1.8 s.
- **D3 complete request headers**: capture records effective
  wire headers (UA, Client Hints, host, accept,
  accept-encoding, content-length, origin, cookie on the
  navigation path) for navigation, subresources, fetch, XHR.
- **D8 redirect chains**: per-hop request/response callbacks;
  capture JSON exposes `redirectChain` (url/status/headers/
  location/durationMs), `redirectFrom`, `httpVersion`.
- **D10 timing split**: measured blocked/wait/receive/total;
  dns/connect/ssl/send stay `null` (HAR `-1`) because reqwest
  does not expose those phases — never invented. HAR carries
  the split.
- **D11 initiator**: navigation/subresource/fetch initiators
  recorded; redirect hops initiate from the previous hop;
  HAR `_initiator` present.
- **D14 interception body modification**: new
  `modifyBody`/`modifyRequest` rule action (`body` or
  `bodyBase64`, optional header overrides); server sees the
  replaced bytes; interception log shows original +
  replacement.
- **E2/E3/E6/E8 identity**: `rapidon:options.platform`
  (windows/macos/linux/android), `browserVersion` (Chrome
  major profile, also accepted as the W3C capability),
  `screen {width,height}`. UA, `navigator.platform`,
  `userAgentData` brands/platform, `screen.*`, and wire
  `sec-ch-ua*` headers agree across navigation, subresource,
  fetch and XHR (fetch/XHR previously sent no Client Hints —
  fixed in vendor ops).
- **E10 fingerprint self-check**: `GET
  /session/{id}/rapidon/fingerprint` returns JS identity +
  last captured request headers + `consistent` + named
  `mismatches`. Local only, no external service.
- **H1 own CDP endpoint, same core/session**:
  `ws://host/session/{id}/cdp` routes every method through
  that WebDriver session's thread/page (CDP navigation and
  cookies are visible to WebDriver and vice versa — tested).
  Browser-level `ws://host/cdp` + `GET /json/version` +
  `GET /json/list` (unwrapped, Chrome-shaped) for
  Playwright/Puppeteer discovery; `Target.createTarget` /
  `createBrowserContext` create real sessions.
  `rapidon:cdpUrl` is echoed in session capabilities.
- **H3 Storage/IO**: `Storage.getCookies/setCookies/
  clearCookies/getUsageAndQuota/clearDataForOrigin`,
  `Network.*Cookies`, `IO.read/IO.close` over real stream
  handles (`Page.printToPDF` `transferMode: ReturnAsStream`).
- **H4 CDP method matrix**: probed live, table below.
  Unknown methods return `-32601`, never fake success.
- **CDP dialog events**: `Page.javascriptDialogOpening` /
  `javascriptDialogClosed` emitted from the shared modal
  dialog handle; `Page.handleJavaScriptDialog` is served
  off the frozen session thread and resolves the page dialog.
- **I2 auth token**: `--auth-token` / `RAPIDON_DRIVER_TOKEN`;
  everything except `GET /status` requires
  `Authorization: Bearer …` (or `X-Rapidon-Token`, or
  `?token=` for WebSocket clients), constant-time compare,
  401 otherwise. Non-loopback bind without a token warns
  loudly at startup.
- **I4 proxy credential redaction**: capabilities echo,
  launch/validation errors (`redact_proxy_url` in engine).
- **I5 safe temp files**: download/upload dirs are fresh
  private dirs (unique name, 0700, `create_dir` — no
  predictable path, no symlink following); files are written
  create-new (0600) with suffix retry; zip entry traversal
  names rejected; deflate output capped; driver-owned
  download dirs are removed on session delete/shutdown.
- **I8 DNS-rebinding/SSRF**: automated proof that a driver
  without `--allow-private-network` blocks literal private
  IP and `localhost` navigation; the connect-time
  `SsrfGuardResolver` + per-redirect revalidation in vendor
  remain the mechanism for resolved-address rebinding.
- **L4 TouchEvents**: touch pointer actions enable the
  engine touch surface (`maxTouchPoints > 0`) and dispatch
  real `touchstart/move/end/cancel` with
  touches/targetTouches/changedTouches via
  `__obscura_dispatchTouch`, plus pointer events and tap
  activation.
- **L5 print header/footer + shrinkToFit**: templates with
  `{pageNumber} {totalPages} {date} {title} {url}` (CDP
  class-span templates translated) drawn as real PDF text
  (Helvetica) in the margins; `shrinkToFit:false` prints at
  CSS scale (96px/in) and clips wide content instead of
  fitting. Verified in PDF bytes on the render build;
  norender returns honest `unsupported operation`.
- **L6 exotic invalid CSS**: full selector validator
  (identifiers, attribute operators/modifiers, known
  pseudo-classes/elements, functional argument shapes for
  nth-*/not/is/has/where/lang/dir, namespaces, escapes).
  `div:bogus-pseudo`, `li:nth-child(2x+1)`, `a[href!=x]`,
  `:not()` etc. return W3C `invalid selector`.
- **L7 acceptInsecureCerts**: honoured per session (W3C
  capability, `rapidon:options`, `--ignore-certificate-errors`),
  echoed truthfully; default remains verification on.
- **L8 maximize/minimize/fullscreen**: real headless window
  state — maximize/fullscreen fill the emulated screen,
  fullscreen flips `document.fullscreenElement` +
  `fullscreenchange` (new bootstrap Fullscreen API),
  minimize records state, set-rect restores normal.
  `rapidon:windowState` is reported in the rect. No OS
  window is faked.
- **Session cap**: 16 → **64**; 50 concurrent sessions
  created, used, and deleted in the test.
- **G9 bounded channels / tracing / graceful shutdown**:
  session command queue is `sync_channel(64)` with explicit
  backpressure error, reply/ready `sync_channel(1)`;
  `tracing` events emitted in engine + webdriver
  (`RAPIDON_LOG` noted at startup); SIGINT/SIGTERM stops
  accepting, deletes sessions (persisting profiles), exits 0
  — tested with a live persistent session.
- **EventSource real**: Rust SSE client
  (`vendor/obscura/crates/obscura-js/src/eventsource.rs`)
  over the context HTTP client; open only on 200 +
  `text/event-stream`, named events, multiline data, ids,
  comments, `retry:`, reconnect with `Last-Event-ID`,
  permanent failure on wrong content type, `close()` stops
  reconnecting. The fabricated-open stub is gone.

## CDP method matrix (norender probe, 50/54 supported)

| CDP method | result |
|---|---|
| Browser.getVersion | supported |
| Browser.getWindowForTarget | supported |
| Target.getTargets | supported |
| Target.getTargetInfo | supported |
| Target.setDiscoverTargets | supported |
| Target.setAutoAttach | supported |
| Page.enable | supported |
| Page.getFrameTree | supported |
| Page.getLayoutMetrics | supported |
| Page.getNavigationHistory | supported |
| Page.captureScreenshot | error -32000: render build required |
| Page.printToPDF | error -32000: render build required |
| Page.addScriptToEvaluateOnNewDocument | supported |
| Runtime.enable | supported |
| Runtime.evaluate | supported |
| Runtime.callFunctionOn | supported |
| Runtime.getIsolateId | supported |
| DOM.enable | supported |
| DOM.getDocument | supported |
| DOM.querySelector | supported |
| DOM.querySelectorAll | supported |
| Network.enable | supported |
| Network.getCookies | supported |
| Network.getAllCookies | supported |
| Network.setCookie | supported |
| Network.setExtraHTTPHeaders | supported |
| Network.emulateNetworkConditions | supported |
| Storage.getCookies | supported |
| Storage.setCookies | supported |
| Storage.clearCookies | supported |
| Storage.getUsageAndQuota | supported |
| IO.read | error -32000: no stream handle "missing" (real handles work, render test) |
| IO.close | supported |
| Input.dispatchMouseEvent | supported |
| Input.dispatchKeyEvent | supported |
| Input.dispatchTouchEvent | supported |
| Input.insertText | supported |
| Emulation.setDeviceMetricsOverride | supported |
| Emulation.clearDeviceMetricsOverride | supported |
| Emulation.setTouchEmulationEnabled | supported |
| Log.enable | supported |
| Fetch.enable | supported |
| Debugger.enable | supported |
| Profiler.enable | supported |
| Performance.enable | supported |
| CSS.enable | supported |
| Overlay.enable | supported |
| Accessibility.enable | supported |
| ServiceWorker.enable | supported |
| Security.enable | supported |
| Animation.enable | supported |
| HeapProfiler.enable | supported |
| Inspector.enable | supported |
| Bogus.method | error -32601: 'Bogus.method' wasn't found |

Additionally implemented and exercised by the Playwright
probe: `Browser.setDownloadBehavior`,
`Target.createTarget/createBrowserContext/
disposeBrowserContext/attachToTarget/detachFromTarget/
closeTarget/activateTarget`, `Page.navigate/reload/
createIsolatedWorld/handleJavaScriptDialog/
removeScriptToEvaluateOnNewDocument`,
`Runtime.runIfWaitingForDebugger`,
`Emulation.setFocusEmulationEnabled`, lifecycle/network/
execution-context events after navigation,
`Target.attachedToTarget` on auto-attach.

## Size / speed (release-dist, DISPLAY unset)

| Build | Bytes | xz -9 |
|---|---|---|
| norender | 59,427,920 | 15,155,728 |
| render | 79,187,032 | 27,884,888 |

Norender vs the round-5 combined tree measured by agent A
(59,046,992 B / xz 15,040,904): **+380,928 B (+0.64%)** for
the whole round-5f surface (CDP endpoint, EventSource,
identity, security, print templates).

Speed medians, norender release-dist, 7 runs, local origin:
cold spawn→`/status` **9.1 ms**, session create **5.5 ms**,
first goto **25.3 ms**, warm goto **19.7 ms**. (Round-4
uncontended medians were 3.9/1.2/20.1/13.8 ms on a quieter
VM; this VM was under parallel build load, so treat the
delta as contention, not a measured regression claim.)

## Remaining / honest limits

- **H6 Playwright**: `connectOverCDP` connects and discovers
  the existing context/page (`PLAYWRIGHT-CONNECTED
  contexts= 1`), but `page.goto` waiting for `load` times
  out despite frameNavigated + lifecycle + network events
  being emitted (protocol log in the round notes). The
  remaining gap is in Playwright's frame-manager load-state
  tracking against our event stream; not claimed as working.
  Puppeteer is not installed in the workspace.
- CDP `Emulation.setUserAgentOverride` after launch is
  rejected honestly (identity is fixed at session creation
  via platform/browserVersion); a matching UA is accepted.
- `Page.createIsolatedWorld` returns the page realm
  (single-realm engine, declared in code).
- Print header/footer text is Helvetica/WinAnsi: non-ASCII
  template characters render as `?` rather than invalid
  bytes. ASCII templates are exact.
- Timing split: dns/connect/ssl/send are `null`/`-1`
  (reqwest does not expose them).
- Debug-profile driver builds can hit a V8
  `IsOnCentralStack` fatal on first navigation; session
  threads now reserve a 64 MiB stack, and all evidence above
  is from release/release-dist builds (the delivery
  profiles). Re-verify debug before relying on it.
- Python SDK does not yet expose the new capabilities
  (`userDataDir`, `platform`, `browserVersion`, `screen`,
  fingerprint, CDP URL) — coordinator/SDK follow-up; the
  wire protocol accepts them today.

## Vendor patch notes (by file)

- `obscura-net/src/client.rs`, `lib.rs`: `RedirectHop`,
  `RequestTiming`, `Response::{redirect_chain, timing,
  http_version}` + `Response::bare`, `RequestInfo::{initiator,
  redirect_from}`, per-hop callbacks with complete wire
  headers, `accept_insecure_certs` on the client,
  `chrome_client_hints` exported.
- `obscura-js/src/ops.rs`: fetch/XHR Client Hints on the
  wire, wire-header capture, redirect chain + timing +
  initiator in fetch callbacks, EventSource ops.
- `obscura-js/src/eventsource.rs` (new) + `lib.rs` module.
- `obscura-js/js/bootstrap.js`: real EventSource class over
  the Rust ops; Fullscreen API.
- `obscura-browser/src/context.rs`: `set_identity(platform,
  version)`, `set_accept_insecure_certs`, storage dir wiring
  already existed and is now used.
- `obscura-browser/src/lifecycle.rs` + `page.rs`:
  `WaitUntil::Commit`, post-commit load phase extracted to
  `finish_document_load`, deferred finish in `settle()`.
- `obscura-browser/src/pdf.rs`: header/footer templates,
  `shrink_to_fit`, template placeholder rendering, unit
  tests.
- `obscura-cdp/src/domains/pdf.rs`: CDP header/footer
  templates + `displayHeaderFooter` supported instead of
  rejected.
