# RAPIDON Round 2 Report (2026-12-26)

User approved building/running Obscura explicitly, and directed smallest
possible size ("اقل بيانات، صغير مش كبير").

## Engine
- Obscura @508d54e built release (no-render 615s, render+webdriver 682s,
  CARGO_BUILD_JOBS=2). V8 came as prebuilt v8x library, not C++ source build.
- Verified live: fetch local (JS executed), fetch external via explicit
  proxy, CDP (Target/Page/Runtime/Network, evaluate, DOM mutation, fetch),
  screenshot PNG 1280x720 with render, explicit error without render.
- Obscura's built-in webdriver works but is incomplete (no GET /url,
  execute/async, cookie, source, window; single session; browserName must
  be "obscura"). RAPIDON therefore ships its own driver over the Native API.
  Detail: ENGINE_BUILD_REPORT.md.

## Built this round
- crates/rapidon-engine: Engine Adapter over obscura-browser/obscura-net
  (render feature optional). Navigation, evaluate sync/async with element
  refs, 8 locator strategies, click/send_keys/clear, element state,
  screenshot, cookies, history, capture callbacks into rapidon-capture
  (HAR 1.2). Limits documented in README/WEBDRIVER.md.
- crates/rapidon-webdriver: rapidon-driver, std-only HTTP server,
  multi-session (thread+runtime per session, V8 !Send respected, no
  unsafe), W3C subset + rapidon network extension endpoints, honest
  capabilities (browserName "rapidon"), proxy without silent fallback,
  SSRF private-network gate behind operator flag.
- Python SDK completed against the real contract: capture, HAR, cookies,
  async, timeouts, history/window, allow_private_network spawn flag.

## Tests (measured)
- Python: 27 tests, 26 passed, 1 skipped (loud-failure path N/A with
  driver present). Browser tests 12/12 including the 6 previously skipped.
- Selenium Remote 4.55.0 vs rapidon-driver: 16/16 (subset, not full
  compatibility claim). Script: tests/selenium_remote_test.py.
- Rust workspace: 27 tests passed (network 14, capture 4+5+doc, engine 3).

## Size (measured, release-dist = opt-level s, fat LTO, codegen-units 1, strip)
| Binary | Bytes | MiB |
|---|---:|---:|
| Obscura CLI render+webdriver release | 128,602,744 | 122.6 |
| rapidon-driver release render | 115,953,384 | 110.6 |
| rapidon-driver release-dist render | 77,794,392 | 74.2 |
| rapidon-driver release-dist no-render | 58,076,240 | 55.4 |
| render xz -9 | 27,435,684 | 26.2 |
| no-render xz -9 | 14,722,620 | 14.0 |

Tradeoff explicit: no-render is 19.7MB smaller and loses screenshot only
(unsupported operation, tested). panic=abort deliberately NOT used:
Obscura requires unwind for catch_unwind at the V8 FFI boundary.
opt-level z saves only 0.8MB vs s; s stays default.

Packages:
- RAPIDON-source-round2.tar.xz 98,384 B (no vendor/target; vendor needed
  to build, documented) sha256 50e03cbc...7697
- rapidon-driver-linux-x86_64-render.tar.xz 27,440,276 B sha256 21d4d251...a61b0
- rapidon-driver-linux-x86_64-norender.tar.xz 14,730,536 B sha256 a7e25cbc...ed9e

## Android ARM64
- rapidon-network and rapidon-capture cross-check OK; network bench binary
  built for aarch64-linux-android (2,741,464 B) and ran under qemu+Bionic:
  200 real HTTP requests, exit 0 (emulation speed, not device performance).
- Engine blocked: rusty_v8 publishes no aarch64-linux-android prebuilt
  (404 verified; linux-gnu 200). V8_FROM_SOURCE=1 not attempted (needs
  GN/Ninja/depot_tools, hours on this VM) — documented decision.
- No Android support claimed. Detail: ANDROID.md.

## Benchmark (loopback, median)
Driver start ~6.6ms, session ~11ms warm, goto ~54ms (fixed-floor wait
noted for investigation), execute_script 0.65ms, find_element 1.2ms,
screenshot 51.5ms, RSS 35.5MiB loaded, HTTP 28k-39k req/s loopback.
No Selenium/Chrome comparison performed or claimed. Detail: BENCHMARK.md.

## Remaining limits
Single window per session, no Actions/child frames/shadow DOM/print/
file upload/BiDi, alerts not surfaced, capture lacks request bodies and
HTTP version (engine callbacks do not expose them), Windows unverified,
Android engine blocked on V8 prebuilt, goto/screenshot ~54ms floor.
Nothing published to GitHub/PyPI.
