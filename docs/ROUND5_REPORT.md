# RAPIDON — Round 5 final report (completion round)

Date: 2026-12-26. Coordinator: integration agent (ي). Inputs:
`docs/round5-a.md` … `round5-i.md` (nine parallel agents),
`docs/COMPLETION.md` strict denominator, final verification on the
shipped binaries. No Android work, nothing published — publishing
remains the owner's hand.

## Headline

**169 ✅ tested / 180 denominator = 93.9%** · 11 ❌ remaining ·
6 ⛔ out of scope (excluded). Full row-by-row evidence:
`docs/COMPLETION.md`.

Two transparency notes on the arithmetic:

1. The audit headline "105/178 = 59.0%" was grep-counted and
   double-counted rows whose Evidence mentioned the other symbol.
   Status-column counting gives the audit base as **102/175 =
   58.3%** (73 ❌). Round 5 flipped **64** of those 73 rows with
   named test evidence.
2. BiDi + virtual authenticator (explicitly requested by the user)
   and service workers (built this round) were added to the
   denominator as section N (+5 rows: 3 ✅, 2 ❌), moving the
   denominator 175 → 180. Without section N it would read
   166/175 = 94.9%; the honest number with everything counted is
   **93.9%**.

Section scores: A Engine 20/20 · B Network/Proxy 25/26 ·
C WebDriver 22/22 · D Capture 19/20 · E Identity 10/10 ·
F Python 11/11 · G C++/Rust 10/10 · H CDP 4/6 · I Security 8/9 ·
J Benchmark/Packaging 21/24 · K Test infra 7/8 · L Round gaps 9/9 ·
N BiDi/WebAuthn/SW 3/5.

## What Round 5 closed (by agent)

- **A (vendor/engine/capture):** modal dialogs freeze JS (synchronous
  dialog op); request bodies in capture/interception/CDP; real
  WebSocket client + live capture (proxy-aware, no silent fallback);
  CHIPS partitioned cookies; bandwidth throttling; CDP
  `setExtraHTTPHeaders` reaches fetch/XHR; service workers + Cache
  Storage core; bootstrap snapshot verified already present.
- **B (WebDriver/BiDi/SDK):** real WebDriver BiDi (commands, events,
  remote values, standalone + per-session); virtual authenticator
  with real P-256 ECDSA (signature verified in tests); remaining
  Selenium classic endpoints (se/log, computed label/role,
  network_connection, orientation, contexts, FedCM explicit
  unsupported); modal-dialog driver wiring; SDK 0.4.0 BiDi client +
  async completion.
- **C (audit):** the strict denominator itself (corrected above).
- **D (network/capture queue):** multipart, cancellation, DNS cache,
  TLS session reuse proven, HTTPS CONNECT proven, proxy health
  checks, WebSocket-over-proxy, bounded capture queue + lazy bodies,
  HTTP/3 opt-in feature + measured decision (live QUIC blocked by
  sandbox UDP EPERM — B3 stays ❌).
- **E (C++/FFI/benchmarks/packaging):** C ABI 1.1 async + shutdown +
  log callback; Rust consumer example 8/8; crate-layout mapping;
  `rapidon` CLI; C++ dev package (CMake install + find_package,
  consumer verified shared+static); wheels matrix (Linux x86_64);
  license/NOTICE audit; benchmark matrix (POST/streaming/proxy/
  10 sessions/CPU/P95) and all competitor legs measured.
- **F (integration):** HTTPS automated, persistent `userDataDir`,
  proxy proof for fetch/XHR/subresources/WS, connection recovery,
  real `pageLoadStrategy: none`, complete wire headers, redirect
  chains, timing split (measured phases only), initiator,
  interception body modification, identity platform/version/screen/
  Client Hints + fingerprint self-check, **own CDP endpoint over the
  same session**, Storage/IO, CDP matrix, auth token, proxy-credential
  redaction, safe temp files, SSRF proof, TouchEvents, print
  header/footer + shrinkToFit, exotic-CSS `invalid selector`,
  acceptInsecureCerts, maximize/minimize/fullscreen state, session
  cap 16 → **64** (50 concurrent measured), bounded channels +
  tracing + graceful SIGTERM shutdown, real EventSource.
- **G (Python SDK/testserver):** capture objects, `goto` returns
  `NavigationResult`, async parity (empty-diff enforced), py.typed +
  mypy clean, **unified wheel** (SDK + PyO3 `rapidon._native`,
  native `rapidon.get` by default), clean-venv install, capture matrix,
  React/Next-shaped fixtures, WebSocket fixture, large streaming
  download fixture.
- **H (final closure):** `<img>` subresources load + captured,
  downloads as capture entries, modal-alert click verified,
  hidden-element rect regression fixed (round4 back to 80/80),
  **Playwright `connectOverCDP` working** (utility-world fix),
  BiDi request-phase interception (pause/continue/fail/provide),
  `setExtraHeaders`, data collectors, user contexts, service-worker
  navigation interception + `importScripts`.
- **I (SDK surface + docs):** SDK exposes round-5f capabilities sync
  + async (profile/persistence/identity/auth token/fingerprint/CDP
  client, echo-verified), J23 stale docs rewritten.
- **Coordinator (ي):** rewrote the stale `network.addIntercept`
  "explicit unsupported" checks (driver suite + Python SDK test)
  into real pause/provideResponse/remove tests, keeping
  responseStarted as explicit unsupported; converted the
  download-capture expectedFailure into a real test; recomputed
  COMPLETION.md row by row; final verification + packages below.

## Final verification (coordinator, headless, shipped binaries)

`DISPLAY`/`WAYLAND_DISPLAY` unset throughout. Binaries:
`dist-variants/rapidon-driver-round5h-norender` (59,673,680 B) and
`-render` (79,363,160 B); no `.rs` source is newer than the
norender binary, so both are the final source.

| Suite | Result |
|---|---|
| `cargo test --release --workspace` | **126 passed, 0 failed, 0 ignored** |
| `tests/round4_driver_test.py` (norender) | **80/80** |
| `tests/round5_b_driver_test.py` (norender) | **63/63** |
| `tests/round5_f_driver_test.py` | **90/90** norender, **92/92** render |
| `tests/round5_h_driver_test.py` | **56/56** norender, **56/56** render |
| `tests/round5_f_cdp_matrix.py` (norender) | **50/54** supported |
| Playwright `connectOverCDP` (norender) | **PLAYWRIGHT-OK** |
| Python SDK suite (vs render driver) | **104 tests OK** (103 passed, 1 skipped, 0 xfail) |
| Selenium Remote 4.55 subset | **41/41 steps** |
| C++ test / C smoke (fresh librapidon) | **38/38** / ALL PASS |
| Unified wheel clean-venv install | native `rapidon.get` 200, dead-proxy error, no fallback |
| Packaged norender tarball extract + `--version` | `rapidon-driver 0.1.0`, sha256 matches dist binary |

## Size / speed (final, measured)

Release-dist (opt-level=s, fat LTO, codegen-units=1, strip):

| Binary | Bytes | xz -9 |
|---|---:|---:|
| norender (default; loses only screenshot/print) | **59,673,680** | **15,234,520** |
| render | **79,363,160** | **27,933,912** |

Vs round 4 norender (58,424,400 B): +1,249,280 B (+2.1%) for the
entire Round 5 surface (BiDi, WebAuthn, CDP endpoint, WebSocket,
service workers, EventSource, identity, security, interception).

Speed medians, norender, local fixture page, headless, n=7 cold /
35 warm, **loadavg ~2.3 on a 1.5-CPU-quota VM (contended)**:
cold spawn→/status **8.8 ms**, session create **5.5 ms**, first
goto **25.3 ms**, warm goto **19.6 ms**. Render: 9.0 / 5.5 / 25.5 /
16.2 ms. Round-4 uncontended medians were 3.9 / 1.2 / 20.1 /
13.8 ms; the delta is measured under contention and is **not**
claimed as a regression or a speed record. Competitor legs
(Playwright+Chromium 159, Selenium+Chrome, Obscura CDP, raw
reqwest) were measured back-to-back in round5-e — see
`docs/BENCHMARK.md`; no marketing claim is made from one contended
VM.

## Remaining 11 ❌ (by name)

1. **B3** live HTTP/3 QUIC exchange — implemented opt-in + measured
   decision; UDP `sendto` is EPERM in this sandbox even on
   loopback, so the ignored end-to-end test awaits a UDP-capable
   machine.
2. **D10** dns/connect/ssl/send timing phases — reqwest does not
   expose them (null/-1, never invented); blocked/wait/receive/
   total are measured.
3. **H4** every CDP source method probed — live matrix is 50/54
   probed methods, not all ~140.
4. **H6** Puppeteer client test — not installed in the workspace
   (Playwright is PLAYWRIGHT-OK).
5. **I8** live DNS-rebinding / redirect-to-private SSRF fixture —
   literal/localhost blocking is automated; resolved-address path
   is mechanism-only.
6. **J17** perf/heap profiling — perf/heaptrack/valgrind absent on
   this VM (strace + staged RSS done).
7. **J20** `cargo package` — blocked until sibling crates are
   published to crates.io (owner's hand) + `version =` on path deps.
8. **J22** per-platform wheels (aarch64/musl/Windows/macOS) +
   manylinux2014-grade build — unified Linux x86_64 wheel done
   (manylinux_2_34 tag = this VM's glibc floor).
9. **K2** real React/Next.js fixtures — current fixtures are
   structural simulations, labelled as such.
10. **N2** BiDi response-phase interception
    (responseStarted/authRequired pause, continueResponse/
    continueWithAuth) + screencast/CSP-bypass/cache-behavior —
    explicit `unsupported operation`.
11. **N5** service-worker full surface — push/sync/periodic-sync,
    navigation preload, POST navigation interception, persistent
    worker state.

Excluded ⛔ (not in denominator): Android ARM64 engine/device
(blocked on rusty_v8 Android prebuilt 404), Windows x86_64, Linux
aarch64/musl, publishing, CAPTCHA/Cloudflare bypass, full official
Selenium suite.

Declared limits inside ✅ rows (not hidden): BiDi event polling
150 ms + preload/log hooks after driver navigations + child frames
not separate contexts; WebAuthn ES256/`fmt:"none"`/polyfill;
CHIPS partition = initiating document site; CDP isolated worlds
are protocol identities over one realm; print templates
Helvetica/WinAnsi; norender stylesheet-only `display:none` rect;
upload throttling is total-size pacing; stealth transport gaps
(WebSocket/throttling/partitioned cookies not on wreq paths).

## Packages (in `~/workspace/`, nothing published)

| Package | Bytes | SHA-256 |
|---|---:|---|
| `rapidon-driver-linux-x86_64-norender-round5.tar.xz` | 15,240,124 | `ab1f50932d082e49345ab81384850e17ac1dd2938ea9f594ad642dacc72b1463` |
| `rapidon-driver-linux-x86_64-render-round5.tar.xz` | 27,939,040 | `55861ce066bffdbc20072c38b47f77c7ea6a4cf5f570d280887cf672ab91f145` |
| `librapidon-dev-linux-x86_64-round5.tar.xz` | 9,332,536 | `0d09ed66772851d3c90b551998c5c678773a1afd372fa37d031baaac2a6da752` |
| `rapidon-0.5.0-cp39-abi3-manylinux_2_34_x86_64.whl` | 2,575,040 | `16d68c9027551d9508975b26ff3089c141141ee1d598477b16e3bb126d063433` |
| `rapidon-0.5.0.tar.gz` (sdist) | 196,276 | `f3a3e74ef5fbf2d097f6c48bb63b3cd041a1b01a01167fd11f50167deea5e66d` |
| `RAPIDON-source-round5.tar.xz` | see coordinator report | (cannot contain its own hash) |

Contents:

- Driver tarballs: single `rapidon-driver` binary at archive root
  (release-dist, headless; norender = default small build).
- `librapidon-dev`: `lib/librapidon.{so,a}`, `include/rapidon.h`,
  `include/rapidon/rapidon.hpp`, CMake `find_package(rapidon)`
  config, example binary, NOTICE + THIRD-PARTY + cpp README.
  Rebuilt from final source (capture changed after agent E's build).
- Wheel: unified `rapidon` 0.5.0 — Python SDK +
  `py.typed`/stubs + PyO3 `rapidon._native` (abi3, cp39+), rebuilt
  after the round-5i SDK surface; sdist alongside.
- Source tarball: full RAPIDON tree **including the patched
  `vendor/obscura` source** (so the driver actually rebuilds),
  excluding `target/` build trees (26 GB + 8.3 GB vendor target),
  `vendor/obscura/.git`, `dist-variants/` binaries, Python venvs,
  `__pycache__`, and `python/dist/` (wheel shipped separately).
  Previous rounds excluded vendor entirely and could not rebuild
  the driver; this one can, at a larger size — stated plainly.
