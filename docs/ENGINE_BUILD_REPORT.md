# RAPIDON — Obscura Engine Build & Run Report

Date: 2026-12-26. Scope: build and literally run/test the vendored Obscura engine only.
No RAPIDON crates were modified; no Obscura source was modified (`git status` clean after both builds).

- Source: `~/workspace/RAPIDON/vendor/obscura` at commit `508d54eb` ("feat: emulate Android phone layouts and touch input (#2045)"), Apache-2.0.
- Environment: Linux x86_64, ~8 GiB RAM total with only ~0.3–0.8 GiB available during the builds (shared VM), 1.5 shared CPU, 125 GiB disk free.
- Toolchain: `RUSTUP_HOME=$HOME/workspace/tools/rustup CARGO_HOME=$HOME/workspace/tools/cargo PATH=$HOME/workspace/tools/cargo/bin:$PATH`, rustc 1.100.0, cargo 1.100.0. clang/cmake present but not needed.
- Local test target: `~/workspace/RAPIDON/tests/testserver/server.py --port 8931` (RAPIDON stdlib test server).

## 1. Build 1 — release, no render

Command (in `vendor/obscura`):

```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 cargo build --release -p obscura-cli --bins
```

Result: **success, exit 0, 615 s wall (cargo: "Finished `release` profile [optimized] target(s) in 10m 15s")**, 305 `Compiling` lines, one warning (deprecated `Atomic::fetch_update` in obscura-js). No environment fixes were needed (no CC/CXX overrides, no code edits).

Note on V8: the build did **not** compile V8 from C++ source in this environment. Cargo downloaded `v8x v149.4.0-rc.4` and compiled the Rust crates `v8 v150.4.0`, `deno_core v0.412.0`, `deno_v8 v0.4.0` against a prebuilt V8 static library. `target/` was 1.7 GiB after this build (not ~5 GiB).

Binaries (not stripped, dynamically linked glibc PIE):

| Binary | Bytes | MiB | SHA-256 |
|---|---|---|---|
| `target/release/obscura` | 92,826,984 | 88.5 | `dfce9a56c21d1f95d1710531d253cd03599ee6a4983ce561ca8e9975f402650b` |
| `target/release/obscura-worker` | 84,817,560 | 80.9 | `0b13049bdbf08ea32a220112d3ad0ff5046d219abe66bba84944845fefdd6579` |

A copy of the no-render `obscura` was kept at `/tmp/obscura-build/obscura-norender` for comparison (build 2 overwrites `target/release`).

## 2. CLI run tests (no-render binary)

- `obscura --help`: works; subcommands `serve`, `fetch`, `scrape`, `mcp`, `identity` (no `webdriver` without the feature). Wall <0.01 s, child max RSS 10.9 MiB.
- `obscura --version`: `obscura 0.1.0-dev+508d54eb`.
- `fetch --help`: `--dump html|text|links|markdown|original|assets|cookies`, `--eval/-e`, `--selector`, `--wait`, `--timeout` (default 30), `--screenshot/-s` (render only), global `--allow-private-network`, `--proxy`, `--stealth`, `--platform`, `--v8-flags`.
- SSRF guard (literal): `fetch http://127.0.0.1:8931/ --dump text` without the flag fails, exit 1:
  `Error: Failed to navigate to http://127.0.0.1:8931/: Network error: Request blocked: Access to private/internal IP address 127.0.0.1 is not allowed` plus a hint to use `--allow-private-network`.
- Local JS page: `--allow-private-network fetch http://127.0.0.1:8931/js --dump html` exit 0, wall 0.03 s, max RSS 35.6 MiB. Dumped HTML shows the page script already ran: `<div id="target" data-js-ran="yes">initial</div>`, title `JS DOM Test`.
- `--dump text` on `/`: `RAPIDON Test Server` + intro paragraph, exit 0.
- `--eval "(function(){ mutate(); return ... })()"` on `/js` printed literally `After JS/mutated/1/42` (heading mutated, target mutated, 1 `.item` appended, 6*7=42).
- Async JS + network: `--eval "loadData()" --dump text` printed `items:3` (page `fetch('/api/items')` completed and DOM updated before dump).
- Screenshot without render: exit 1, `Error: --screenshot ... requires a build with the render feature (cargo build --features render)`, no file created. Honest failure, no fake PNG.
- External `https://example.com --dump text`:
  - Direct: fails. This VM's egress goes through a proxy host that resolves to a private IPv6 address, so the SSRF guard blocks it: `SSRF blocked: 'hatch-egress-proxy' resolves to forbidden address fd8b:...::1`. With `--allow-private-network` but no proxy it times out at the 30 s navigation deadline (direct egress is not available here).
  - Via the environment proxy (`OBSCURA_PROXY="$https_proxy"`, value never printed) plus `--allow-private-network`: **success**, `Page loaded: https://example.com/ - "Example Domain"`, full text dumped. So external HTTPS works when the proxy is supplied; Obscura does not read `http_proxy`/`https_proxy` by itself.

## 3. CDP test (`serve`, no-render binary)

`obscura --allow-private-network serve --port 19222`, probed with a stdlib-only Python WebSocket client (`/tmp/obscura-build/cdp_test.py`; `websockets` is not installed in system python or the rea-pwntools venv).

- `GET /json/version` 200: `{"Browser":"Chrome/143.0.0.0","Protocol-Version":"1.3","V8-Version":"14.5.0.0","WebKit-Version":"537.36","webSocketDebuggerUrl":"ws://127.0.0.1:19222/devtools/browser", ...}` (Chrome 143 identity is what the engine reports; it is Obscura, not Chrome).
- `GET /json/list` 200: one page target `page-1`, `about:blank`, with `webSocketDebuggerUrl` `ws://127.0.0.1:19222/devtools/page/page-1`.
- WebSocket handshake: `HTTP/1.1 101 Switching Protocols`.
- `Target.createTarget {url:"about:blank"}` → `{"targetId":"page-1"}` (reused the existing initial page).
- `Target.attachToTarget {flatten:true}` → `{"sessionId":"page-1-session-1"}`.
- `Page.enable`, `Runtime.enable`, `Network.enable` → `{}` each.
- `Page.navigate` to `http://127.0.0.1:8931/js` → `{frameId:"page-1", loaderId:"loader-..."}`; events received included `Page.frameNavigated`, `Page.domContentEventFired`, `Page.loadEventFired`, `Page.frameStoppedLoading`, `Page.lifecycleEvent`, `Runtime.executionContextCreated`, `Target.targetCreated/attachedToTarget/targetInfoChanged`.
- `Runtime.evaluate` (returnByValue): `6*7` → `42.0`; `document.title` → `"JS DOM Test"`; heading before → `"Before JS"`; after calling page `mutate()` → `"After JS/mutated/1"`; DOM write from CDP (`document.title='CDP MUTATED'` + append `#cdp-added`) → `"CDP MUTATED/from-cdp"`.
- `Runtime.evaluate` with `awaitPromise` on `fetch('/api/items').then(...)` → `"items:3"`.
- Network events: 4 request cycles of `Network.requestWillBeSent` → `Network.responseReceived` → `Network.loadingFinished` (document + subresources/fetch).
- `Target.closeTarget` → `{"success":true}`. Whole CDP script exit 0 in ~0.25 s.

## 4. Build 2 — release with `render,webdriver`

```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2 cargo build --release -p obscura-cli --bins --features render,webdriver
```

Result: **success, exit 0, 682 s wall (cargo: "Finished ... in 11m 21s")**, 101 additional `Compiling` lines (render stack + feature-flipped crates), same single deprecation warning. `target/` grew to 2.6 GiB. Available RAM dropped to ~289 MiB at one point but the build completed without OOM.

Binaries now in `target/release` (these replace the no-render ones):

| Binary | Bytes | MiB | SHA-256 |
|---|---|---|---|
| `target/release/obscura` | 128,602,744 | 122.6 | `0f3e52eaa100955f61f9b0ff43002355351bd4525432e72da742b2b208b02b26` |
| `target/release/obscura-worker` | 112,423,368 | 107.2 | `8aaca81540e8eca57c19d361a54f8f2ba1386b4d3be0f437e8bc43e59555f934` |

`--help` now also lists `webdriver  Start a loopback W3C WebDriver Classic endpoint (one session)`; `obscura webdriver --help` shows `-p/--port` default 4444 plus the global flags.

### Screenshot (render)

`--allow-private-network fetch http://127.0.0.1:8931/js -q -s shot-js.png`: exit 0, wall 0.09 s, max RSS 54.0 MiB. Real PNG: 13,641 bytes, `PNG image data, 1280 x 720, 8-bit/color RGBA, non-interlaced`. Visually verified non-blank: renders "Before JS" heading, "initial", both buttons ("Mutate DOM", "Load via fetch"), "not loaded" with real text shaping/layout.

### WebDriver feature — where the code is

- Feature wiring: `crates/obscura-cli/Cargo.toml`: `webdriver = ["render", "dep:uuid", "dep:base64"]`; subcommand declared in `crates/obscura-cli/src/main.rs` (`Command::Webdriver { port }`, default 4444, loopback, "one session").
- Implementation: `crates/obscura-cli/src/webdriver.rs`, 1,803 lines including its own unit tests. It is a hand-rolled HTTP/1.1 server on tokio `TcpListener` (not hyper/axum), driving an internal `CdpContext` page directly (session id `"{page_id}-webdriver"`), with element handles as UUIDs mapped to DOM node ids, stale-element tracking, shadow-root handles, command watchdog deadlines, 64 KiB header / 1 MiB body limits, 600 s session idle limit.
- Implemented routes (from the `command()` match): `GET /status`; `POST /session`; `DELETE /session/{id}`; `POST /session/{id}/url`; `GET /session/{id}/title`; `GET|POST /session/{id}/timeouts`; `GET .../element/active`; `POST .../element`, `.../elements` (document, element-scoped, and shadow-scoped); `GET .../element/{e}/shadow`; `POST .../element/{e}/value|click|clear`; `GET .../element/{e}/text|attribute/{n}|property/{n}|name|rect|css/{p}|enabled|selected|displayed`; `POST .../execute/sync`; `GET .../screenshot`.
- Capability matching is strict: `browserName` must be exactly `"obscura"`, `browserVersion` must equal the crate version (`0.1.0`), `platformName` the host OS, `pageLoadStrategy` only `"normal"`, `acceptInsecureCerts`/`setWindowRect`/`strictFileInteractability` only `false`, timeouts only the defaults (script/pageLoad 30000, implicit 0); `se:remoteUrl` string is tolerated (Selenium client metadata). Anything else → 500 `session not created`.
- **One active session maximum** per server process.

### WebDriver live test (`obscura --allow-private-network webdriver --port 14444`)

Probe script `/tmp/obscura-build/wd_test.py` (stdlib urllib) plus extra capability probes. Literal results:

Passing:
- `GET /status` 200 `{"value":{"ready":true,"message":"Obscura WebDriver"}}`.
- `POST /session` with `browserName:"obscura"` 200, sessionId UUID, capabilities echo (`browserVersion:"0.1.0"`, `platformName:"linux"`, timeouts 30000/30000/0).
- `POST /session/{id}/url` to `/js` 200 `{"value":null}`; `GET .../title` 200 `"JS DOM Test"`.
- `POST .../element` css `#heading` 200 with standard `element-6066-11e4-a52e-4f735466cecf` key; `text` → `"Before JS"`, `name` → `"h1"`, `rect` → `{"x":8,"y":21,"width":1264,"height":37}`, `displayed` → `true`.
- Click `#mutate-btn` 200; heading `text` afterwards → `"After JS"` (real DOM mutation via click).
- `POST .../execute/sync` `return 6*7;` → `42.0`.
- `GET .../screenshot` 200 base64 PNG, decoded 15,051 bytes, 1280x720 RGBA (post-click state).
- Login page: find `#username`, `POST .../value {"text":"demo"}` 200; `property/value` → `"demo"` (`attribute/value` → `null`, correct DOM semantics).
- `DELETE /session/{id}` 200.

Failing / not implemented (all literal 404 `{"error":"unknown command","message":"Unknown WebDriver route"}`):
- `GET /session/{id}/url` (W3C "Get Current URL") — **missing**.
- `POST /session/{id}/execute/async` — missing.
- `GET /session/{id}/window` (window handle), `GET /session/{id}/cookie`, `GET /session/{id}/source` — missing.
- `POST /session/{id}/back`, `GET /session/{id}/alert/text`, `POST /session/{id}/actions` — missing.
- `browserName:"chrome"` session → 500 `session not created` / "No requested capability set matches Obscura" (so a stock Selenium Remote expecting Chrome caps will not connect as-is).
- Second concurrent session → 500 `session not created` / "Maximum one active session".

Verdict on the feature: a real, working WebDriver Classic subset (session/navigate/title/find/click/send-keys/execute-sync/screenshot/element state), **not** a complete W3C implementation. Notable gaps for RAPIDON: Get Current URL, execute/async, window handles, cookies, page source, navigation history (back/forward/refresh), alerts, Actions API, multi-session, and Chrome-capability compatibility.

## 5. Measurements summary

Measured with a Python wrapper (`resource.getrusage(RUSAGE_CHILDREN).ru_maxrss`); GNU `/usr/bin/time` is not installed. Single runs on a loaded shared VM — treat as indicative, not benchmarks.

| Operation | Binary | Wall | Child max RSS |
|---|---|---|---|
| `--help` | no-render | <0.01 s | 10.9 MiB |
| `--help` | render+webdriver | <0.01 s | 11.1 MiB |
| `fetch /js --dump html` (local) | no-render | 0.03 s | 35.6 MiB |
| `fetch /js --dump html` (local) | render+webdriver | 0.03 s | 37.8 MiB |
| `fetch /js -s shot.png` (local) | render+webdriver | 0.09 s | 54.0 MiB |
| CDP full script (navigate+eval+fetch) | no-render serve | ~0.25 s | n/a (server) |
| WebDriver full probe | render+webdriver | ~0.26 s | n/a (server) |

Build times: 615 s (no render, cold) + 682 s (render+webdriver, incremental over build 1) at `CARGO_BUILD_JOBS=2` on 1.5 shared CPU. Binary size delta for render+webdriver: +35.8 MB on `obscura` (88.5 → 122.6 MiB).

## 6. Limits and honest caveats

- Only Linux x86_64 glibc was built/tested. Android ARM64/Termux and Windows builds are **unverified**; the binary is dynamically linked and not stripped.
- V8 came as a prebuilt static library via the `v8`/`v8x` crates in this environment, not a from-source C++ compile; cross-compiling (e.g. Android) may behave differently and was not tested.
- External browsing from this VM requires supplying the egress proxy explicitly (`OBSCURA_PROXY` or `--proxy`); Obscura ignores `http_proxy` env vars, and its SSRF guard blocks the proxy host unless `--allow-private-network` is also set. On a normal network this specific issue should not arise, but that is untested here.
- CDP identity strings claim Chrome/143 and V8 14.5; functional CDP coverage beyond the tested methods (Target/Page/Runtime/Network basics) was not measured in this round.
- WebDriver gaps listed above are from live probes + route-table reading; untested implemented routes (shadow DOM, css property, timeouts set, active element, clear, selected/enabled) are code-present but not live-verified here.
- No stealth feature was built or tested; no CAPTCHA/Cloudflare interaction was attempted.
- Test servers (testserver :8931, CDP :19222, WebDriver :14444) were stopped after the tests. Logs and probe scripts remain in `/tmp/obscura-build/` (`build1.log`, `build2.log`, `cdp_test.py`, `wd_test.py`, `measure.py`, screenshots).
