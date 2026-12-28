# RAPIDON Round 4 Report (2026-12-26)

User: «كمل التوسيع», then priority: «اشتيه هيدليس بالكامل ويكون
سرعه الفتح سرييييعه جدا جدا مش ثقيل نفس سيلينوم». No Android/V8,
no publishing this round.

## Headless + startup speed (measured, final norender binary)

Fully headless proven: all measurements/tests ran with
`env -u DISPLAY -u WAYLAND_DISPLAY`; session/goto/execute/screenshot/
PDF work with no display server. There is no GUI path in the driver.
Fast DOM is default: render-resource warmup is off during goto
(`OBSCURA_RENDER_RESOURCE_SETTLE_WARMUP_MS=0` unless operator sets
it); raster work happens on demand in screenshot/PDF. The norender
build is the default fast/small variant.

Before/after (median/p95 ms, loopback, 10-15 iterations,
`benchmarks/bench_startup.py`):

| Metric | Before | After |
|---|---:|---:|
| cold spawn → /status | 6.1 / 8.5 | **3.9 / 8.5** |
| session create | 17.1 / 22.1 | **1.2 / 2.7** |
| first goto | 21.8 / 67.1 | **20.1 / 27.3** |
| warm goto | 59.9 / 66.1 | **13.8 / 15.7** |
| execute | 1.7 / 3.4 | **0.8 / 2.4** |

The old ~54ms goto floor was mostly Nagle in our own test server
(headers/body as separate unbuffered writes, no TCP_NODELAY → ~40ms
delayed-ACK stall on reused connections; proven with curl alone).
Fixed in `tests/testserver/server.py` (TCP_NODELAY); warm goto
against the fixed testserver is 13.8ms. Real remaining cost:
engine bootstrap parse (~981KB) per document ≈13ms — structural,
needs vendor snapshot/code-cache to remove.

Optimizations implemented: lazy JS init (session create no longer
navigates to about:blank; first script-needing command initializes),
unified queue drain (one small evaluate per window instead of four
34KB-prelude evaluates), Fast DOM default above. Prewarm deliberately
not implemented: 1.2ms sessions make pooling worth ~1ms against
capability-mismatch risk.

**No "faster than Selenium" claim**: no x86_64 Chrome/Chromium exists
on this VM (only the aarch64 Termux bundle), so no like-for-like
comparison was run. The numbers above are absolute.

## Engine/driver expansion (80/80 checks, tests/round4_driver_test.py)

- Real WindowProxy from `window.open` (closed/focus/close/location/
  postMessage with origin+source, opener, name reuse).
- Inline element rect non-zero; hidden stays honestly zero.
- isTrusted honestly: driver click/Actions/send_keys events are
  trusted via the engine's own input dispatch layer, exactly once;
  page `dispatchEvent` stays false. Tested both ways.
- locale/timezone profiles applied for real (ar-SA/Asia/Riyadh:
  navigator.language, Intl defaults, getTimezoneOffset=-180,
  Accept-Language on navigation; invalid values fail session
  creation instead of being echoed).
- Clipboard (session store, driver↔page), geolocation override,
  media emulation (dark/reduced-motion), W3C permissions, storage
  API (local/session), network conditions (offline + latency;
  throughput explicitly unsupported), downloads management (real
  files on disk, data:/blob:, Selenium se/files), cookie SameSite
  (partitioned explicitly refused — engine jar has no partition).
- Request interception real via engine `enable_interception`:
  block/mock/modifyHeaders/redirect-rewrite/delay rules, tested on
  fetch and navigation; log states `requestBodyKnown:false`.
- Virtual authenticator: explicit `unsupported operation`.

## Capture + Python SDK 0.3.0

- Capture: WebSocket event model + HAR `_webSocketMessages`
  extension (honest: engine does not feed WS events yet — model and
  tests ready, no live-capture claim), optional initiator (never
  invented), streaming HAR-to-file, deeper body budgets.
  Capture tests 27 → 34.
- SDK: Keys, Select, shadow_root, switch_to/Alert, ActionChains
  wheel/drag offsets, BasePage page objects, retry_on_stale,
  wait_for_request/response, HAR import/export (client-side,
  documented), examples login/SPA/websocket-capture-limit all run.
  Python tests 62 → 77 (76 passed + 1 skipped, final render driver).

## C ABI + C++20 (Phase 6) and PyO3

- `crates/rapidon-ffi`: stable C ABI 1.0, opaque handles, structured
  errors, documented ownership, HTTP + capture/HAR. Deliberately
  does not link V8 (librapidon release-dist .so = 4,012,104 B vs
  58MB driver). `cpp/`: C++20 RAII wrapper + CMake; C++ test 32/32,
  C smoke pass, static link pass (re-verified after workspace merge).
- `python-native/`: PyO3 0.28 abi3 wheel built and installed in a
  clean venv, 19/19 live checks vs testserver (GET/POST/JSON/form/
  headers/capture/HAR/dead-proxy-no-fallback/timeout). Wheel
  1,700,908 B, serves CPython ≥3.9. HTTP/capture only, no V8.
- Both are now root-workspace members.

## Tests (measured on final binaries, coordinator re-ran)

- Rust workspace: **75 passed** (capture 33+1 doc, network 14,
  engine 14, webdriver 8, ffi 5), 0 failed.
- Round-4 driver checks: **80/80**.
- Python SDK: **77 ran, 76 passed, 1 skipped**.
- Selenium Remote 4.55: **38/38 steps** (was 34; +isTrusted, inline
  rect, WindowProxy, locale/timezone session) — measured subset,
  not full compatibility.
- C++ 32/32 + C smoke; PyO3 wheel 19/19.

## Size before/after (release-dist)

| Binary | Round 3 | Round 4 | Delta |
|---|---:|---:|---:|
| norender | 58,203,216 | **58,424,400** | +221,184 (+0.38%) |
| norender xz -9 | 14,759,120 | **14,830,284** | +71,164 |
| render | 77,962,328 | **78,183,512** | +221,184 (+0.28%) |
| render xz -9 | 27,494,680 | **27,558,952** | +64,272 |

Zero new dependencies in engine/driver/capture/SDK.

## Remaining limits (honest)

Dialogs do not freeze JS (structural: engine bootstrap dialogs are
no-ops; freezing needs a sync host op + vendor change). No BiDi
(documented decision; webSocketUrl:true fails explicitly). No
partitioned cookies, no bandwidth throttling, no request bodies in
capture/interception (engine does not expose them), CDP
setExtraHTTPHeaders still does not reach JS fetch (vendor), live
WebSocket capture awaits an engine surface, Android engine still
blocked on V8 prebuilt, Windows unverified. Nothing published.
