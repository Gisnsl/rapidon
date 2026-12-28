# Round 5 — Agent C report: completion denominator + independent verification

Scope honoured: only `docs/COMPLETION.md`, this file, and
`benchmarks/**` (no benchmark code changed; gaps J7–J17 are specified
there for the closure agents). No engine/driver/SDK code touched.

## Deliverable

`docs/COMPLETION.md` — strict denominator built from the full spec
(`paste-1.md`: Definition of Done + Phases 1–6, 8 + §7 identity +
§11 CDP + §13 benchmark + §14 testing + §15 security + §16 packaging),
all Round 2–4 documented gaps, and direct code/test inspection.
Rules: ✅ only with named test evidence, partial = ❌, duplicates
merged once, ⛔ out-of-scope excluded from the denominator.

## Numbers

- **Denominator: 178** (105 ✅ tested + 73 ❌ remaining)
- **Current completion: 59.0%**
- Out of scope: 8 ⛔ (Android Phase 7, real Windows run, Linux
  aarch64/musl, publishing, BiDi, virtual authenticator, CAPTCHA
  bypass, full official Selenium suite)
- Section scores: A Engine 17/20 · B Network/Proxy 17/26 ·
  C WebDriver 20/22 · D Capture 10/20 · E Identity 5/10 ·
  F Python 6/11 · G C++/Rust 6/10 · H CDP 1/6 · I Security 5/9 ·
  J Benchmark/Packaging 9/24 · K Test infra 5/8 · L Round gaps 1/9

The core (engine+driver) is nearly closed; the denominator is dragged
by areas Rounds 2–4 explicitly deferred: benchmark matrix (§13),
packaging (§16), security (§15), CDP-as-own-endpoint (§11), capture
completeness (§6), identity fields (§7). Anyone quoting a higher
number is using a smaller denominator — COMPLETION.md says which.

## Independent verification (not just reading reports)

- Re-ran `cargo test --release -p rapidon-capture -p rapidon-network
  -p rapidon-ffi`: all passed (network 14/14 incl. proxy/SOCKS5 auth,
  dead-proxy no-fallback, pooling, streaming, compression, h2c).
- Ran round4 norender driver `--version/--help` with no DISPLAY:
  `rapidon-driver 0.1.0`, loopback default; size 58,424,400 B matches.
- Counted tests from source: Rust 75, Python 77, driver checks 80,
  Selenium steps 38 — all match Round 4 report.
- Grep-verified absences behind ❌ rows: multipart, auth token,
  tracing, Client Hints, py.typed, CMake install(), bounded channels;
  read `Page.goto` (returns None), `page.requests` (list[dict]),
  Profile fields, driver route/capability handling.

## Remaining 73, by name (IDs in COMPLETION.md)

- Engine/driver: A14 WS-in-page, A16 HTTPS automated, A20 persistent
  storage, B23 proxy fetch/XHR/subresources proof, C18 connection
  recovery, C22 pageLoadStrategy none, D3 complete request headers,
  D5 request body, D8 redirect chains, D9 live WS capture, D10 timing
  split, D11 initiator, D14 intercept body rewrite, D17
  lazy/backpressure/queue, D20 capture matrix, E2 version profile,
  E3 platform, E6 screen dims, E8 Client Hints, E10 fingerprint
  self-check, H1 own CDP endpoint, H3 Storage/IO probe, H4 per-method
  CDP matrix, H5 setExtraHTTPHeaders→fetch, H6 Puppeteer/Playwright
  test, I2 auth token, I4 proxy-credential redaction, I5 safe temp
  files, I8 DNS-rebinding SSRF, L1 modal dialogs freeze JS, L2 CHIPS
  cookies, L3 bandwidth throttling, L4 TouchEvents, L5 print
  headers/footers, L6 exotic CSS error, L7 acceptInsecureCerts,
  L8 maximize/minimize/fullscreen effect.
  (D3/D5/D10/D11/L1 look vendor-structural — closure may need a
  vendor patch or a user-accepted documented impossibility.)
- Network: B3 HTTP/3 or decision, B5 DNS caching, B6 TLS session
  reuse, B10 multipart, B15 cancellation, B18 CONNECT proxy proof,
  B22 proxy health checks, B24 proxy WebSockets.
- Python SDK: D19 capture objects, F2 goto return, F5 async parity,
  F6 py.typed+type check, F9 native integrated into `rapidon`,
  F11 SDK build/clean-install.
- C++/Rust/packaging: G5 C async, G7 Rust end-to-end example/test,
  G8 crate-layout mapping, G9 tracing/bounded/graceful, J19 rapidon
  CLI, J20 cargo package, J21 C++ dev package, J22 wheels matrix,
  J24 license/NOTICE audit.
- Benchmarks/docs/test-infra: J7 POST throughput, J8 streaming MB/s,
  J9 proxy latency, J10 10 sessions, J11 50 sessions (cap is 16),
  J14 CPU, J15 P95/MB/s reporting, J16 competitor comparison,
  J17 profiling, J23 stale README/WEBDRIVER/BENCHMARK docs,
  K2 React/Next fixtures, K3 WebSocket fixture (unblocks A14/D9/B24),
  K4 large-download fixture.

## Ambiguous spec points — interpretation chosen (full list in COMPLETION.md)

HTTP/3 "when feasible" = ❌ until implemented or measured decision
documented · 14-crate list = one row closable by mapping doc · CDP via
separate `obscura serve` ≠ own endpoint over same core (H1 ❌, probe
H2 ✅) · C++ HTTP-only earns Phase 6 rows, but PyO3 must integrate
into the `rapidon` package itself (F9 ❌) · 50-session bench vs cap 16
= ❌ · goto returning None vs spec example = ❌ · capture dicts vs
`request.url` objects = ❌ · W3C "قدر الإمكان" = documented measured
subset ✅ · no Chrome on VM excuses the speed claim, not the
comparison item · each §7 profile field counted separately.
