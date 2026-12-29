<p align="center">
  <img src="https://raw.githubusercontent.com/Gisnsl/rapidon/main/assets/banner.svg" alt="RAPIDON" width="100%">
</p>
<p align="center">
  <img src="https://raw.githubusercontent.com/Gisnsl/rapidon/main/assets/icon.svg" alt="RAPIDON icon" width="96">
</p>

# RAPIDON

> **RAPIDON — Precision. Power. Performance.**
> High-performance browser automation engine.


Native headless browser, own W3C WebDriver driver & HTTP automation
framework. Rust core, Python SDK. **No Selenium wrapper, no
ChromeDriver, no external Chromium process, no Node.js at runtime.**
Fully headless, small, fast to open — measured, not claimed (see the
comparison table below and `docs/WPT.md` / `docs/BENCHMARK.md`).

**Developer: AhmedAlhrrani ~ https://t.me/maho_s9**

> **Version:** release **2027-1-0.1** as named by the developer.
> PEP 440 (pip/PyPI) rejects that exact string
> (`packaging.version.Version("2027-1-0.1")` → `InvalidVersion`),
> so the packages carry the closest valid form with the same
> numbers: **`2027.1.0.1`** — that is what `pip show rapidon` and
> PyPI display, and what wheel filenames contain
> (`rapidon-2027.1.0.1-py3-none-any.whl`).

## Install

```bash
pip install rapidon            # light SDK; driver downloads on first run
# No Selenium, no ChromeDriver, no Chromium — RAPIDON's own client.
```

**Smart download — no binaries inside the wheel.** `pip install
rapidon` installs only the pure-Python SDK plus the embedded Rust
source (`rapidon/other/source_code`, the self-build fallback). On
**first run** RAPIDON downloads the driver archive for your
platform — `rapidon-<platform>.tar.xz` (render + norender) — from
[GitHub Releases](https://github.com/Gisnsl/rapidon/releases/download/v2027.1.0.1/),
verifies its **SHA-256** against the manifest embedded in the
wheel, and caches it in `~/.cache/rapidon`. Later runs reuse the
cache; nothing is downloaded again. An archive whose hash does not
match is deleted and **never executed** — RAPIDON then falls back
to building from the embedded source («جاري التجميع»).

> The download happens at **first run, not during `pip install`**:
> pip has no post-install hook a package may use for this. That is
> a real pip constraint, stated plainly rather than hidden.

Pin a platform explicitly with an extra — each extra pulls a tiny
marker package `rapidon-bin-<platform>` (no binary inside) that
makes first run download exactly that platform's archive:

```bash
pip install "rapidon[android]"       # Termux/Android
pip install "rapidon[windows]"
pip install "rapidon[linux-arm64]"
pip install "rapidon[linux-x86_64]"
pip install "rapidon[macos]"
```

Without an extra, the platform is auto-detected (`sys.platform` +
`platform.machine()`; Termux/Android via `sys.platform ==
"android"`, `$ANDROID_ROOT`, or a Termux `$PREFIX`). Full guide:
[`USAGE.md`](USAGE.md) (also inside the wheel as `rapidon/USAGE.md`).

## Quick start (the settled API — no Selenium)

```python
from rapidon.norender import webdriver, By, Keys, Select
from rapidon.norender import WebDriverWait, expected_conditions as EC
# from rapidon.render import ...   # same script, + screenshot/PDF

driver = webdriver.Rapidon()
driver.get("https://example.com")
box = WebDriverWait(driver, 10).until(
    EC.presence_of_element_located((By.ID, "q")))
box.send_keys("rapidon", Keys.ENTER)
print(driver.execute_script("return document.title;"))
for resp in driver.responses:            # in-engine capture, not MITM
    print(resp.status_code, resp.url)
driver.quit()
```

`norender` is the small, fast build (screenshot/print refuse
honestly with `unsupported operation`); `render` adds
screenshot/print-to-PDF. Switching is one import line — the other
variant is never substituted silently. **No Selenium, no
ChromeDriver, no Chromium**: `webdriver.Rapidon()`, `By`, `Keys`,
`Select`, `WebDriverWait`, `expected_conditions`, `exceptions`,
`ActionChains` and `Options` are all RAPIDON's own implementations.
The native API (`rapidon.launch()`, `rapidon.get()`, async, BiDi,
CDP, HAR) is there too; see `USAGE.md` and `examples/`.

## Measured comparison (not marketing)

Official WPT `webdriver/tests`, full run 2026-12-28 on the final
binaries (`docs/WPT.md`): **classic render 3951/3954 = 99.92%**,
bidi render 5549/6942 = 79.93%, interop 22/28, **total render
9522/10924 = 87.17%**; norender classic 94.82%, total 84.25%. That
is not 100%, and no such claim is made.

Same-page, back-to-back medians on one contended VM
(`docs/BENCHMARK.md`, round 5e; RAPIDON = round-4 norender driver).
One contended run is evidence, not a "faster than Selenium"
marketing claim — rerun quiet for publication:

| Metric (median) | Selenium 4.55 + Chrome 159 | RAPIDON |
|---|---:|---:|
| Cold launch (driver + session) | 3,315.9 ms | 91.6 ms |
| goto | 334.7 ms | 118.2 ms |
| execute_script | 48.6 ms | 4.65 ms |
| find_element | 24.7 ms | 7.15 ms |
| RSS | not measured | 30,960 KiB |

Uncontended loopback medians (round 4, norender): cold spawn →
`GET /status` 3.9 ms, session create 1.2 ms, first goto 20.1 ms,
warm goto 13.8 ms. Driver binary sizes (round 11): render
81,001,560 B (xz 28,455,288), norender 61,262,928 B
(xz 15,740,676). Selenium+Chrome WPT conformance was not measured
in this project, so no number is quoted for it.

## What RAPIDON does not do

- It is its own engine (vendored Obscura core), **not Chromium**:
  pages depending on exact Chrome behaviour may differ; BiDi still
  has measured failures (see `docs/WPT.md`).
- No CAPTCHA/Cloudflare bypass, no "undetectable" claims;
  authorized-testing profiles only. Bluetooth is permanently out
  of scope.
- `norender` has no screenshot, print or layout geometry — it says
  `unsupported operation` instead of fabricating results.
- A proxy never silently falls back to a direct connection, and
  TLS verification is on by default.
- The wheel is light by design (no binaries inside); the
  platform driver (37–45 MB) downloads once on first run from
  GitHub Releases, SHA-256 verified, then cached.

---

## Project status and detailed notes

## Status (Round 8, 2026-12-27)

Fully headless (proven with no DISPLAY/WAYLAND_DISPLAY), small, fast
to open. **Completion: 179/179 = 100% of the strict internal
denominator** in `docs/COMPLETION.md` (round 6 closed the last ❌
rows; 7 ⛔ rows excluded: Android device depth, real Windows, Linux
aarch64/musl depth, publishing, CAPTCHA bypass, full Selenium suite).
That 100% is an internal-denominator figure only — the official WPT
`webdriver/tests` suite, run in full 2026-12-27 on the final render
binary, measures classic **1331/3973 = 33.50%**, bidi
**1375/7000 = 19.64%**, interop 9/27 (`docs/WPT.md`, raw results in
`docs/wpt-raw-2026-12-27-final/`), so do not quote the internal
100% as WPT or full-Selenium conformance; the measured Selenium
Remote subset is 41/41 and the local selenium_parity substitutes
(`tests/selenium_parity/`, declared substitutes for probe files
that never arrived) measure probe 86/86, compare 22/22, endpoint
58/58.
(Round 5 headline was 169/180 = 93.9%.) Driver packages now exist
for Linux x86_64 (round6), Android/Termux ARM64, Linux aarch64
(round8, qemu-proven 22/22 both variants) and Windows x86_64
(round8, Wine-proven 23/23 both variants) — see
`docs/ROUND8_REPORT.md`. Round 4 uncontended medians (norender, loopback):
cold start ~3.9 ms, session ~1.2 ms, first goto ~20.1 ms, warm goto
~13.8 ms. Round 5 final re-measure (norender, loadavg ~2.3 on a
1.5-CPU-quota VM — contended): 8.8 / 5.5 / 25.3 / 19.6 ms median —
contention, not a claimed regression; see `docs/ROUND5_REPORT.md`
and `docs/BENCHMARK.md` for methodology and the competitor legs.

Measured, not claimed. The engine is the vendored Obscura
(`vendor/obscura` @ 508d54e, Apache-2.0, patched in-tree — see
`docs/round5-a.md`/`round5-f.md` vendor notes), built and run with
the user's explicit approval; RAPIDON's own layers sit on top of its
native API. Obscura's built-in WebDriver was **not** wrapped —
`rapidon-driver` is RAPIDON's own W3C server, and it now also serves
its own CDP endpoint and WebDriver BiDi over the same sessions.

| Component | State |
|---|---|
| `rapidon-engine` (Engine Adapter) | Working: Browser/Page/Element API isolating Obscura; goto/title/url/source, JS sync+async, 8 locator strategies, click/send-keys/clear, element state/rect/css, screenshot PNG (render build), cookies (incl. partitioned), back/forward/refresh, modal dialogs that freeze JS, real EventSource, capture callbacks → `rapidon-capture` |
| `rapidon-driver` (W3C WebDriver + BiDi + CDP) | Working: multi-session (thread per session, cap **64**, 50 concurrent measured), multi-window with real `window.open` WindowProxy, Actions (pointer/key/wheel/touch), frames incl. cross-origin, shadow DOM, alerts, print PDF with header/footer templates (render), file upload/download, virtual authenticator (WebAuthn), BiDi (`webSocketUrl`), own CDP endpoint (`rapidon:cdpUrl`, `/json/version`, `/json/list`), auth token (`--auth-token`), honest capabilities (`browserName: "rapidon"`). Endpoint table: `docs/WEBDRIVER.md`; CDP: `docs/CDP.md` |
| Identity / persistence | `rapidon:options.userDataDir` (cookies + localStorage survive session delete, driver restart, SIGTERM), `platform` (windows/macos/linux/android), `browserVersion` (Chrome major), `screen` — UA, `navigator.platform`, `userAgentData`, `screen.*` and wire `sec-ch-ua*` agree; `GET /session/{id}/rapidon/fingerprint` self-check. `pageLoadStrategy: none` is a real commit-point return; `acceptInsecureCerts` honoured per session (verification on by default) |
| Network capture from browser | Working: `GET /session/{id}/rapidon/network/{requests,responses,har}` fed by in-engine callbacks (not MITM); complete wire headers, request bodies, redirect chains, measured timing split (dns/connect/ssl/send stay `null`/`-1` — reqwest does not expose them, never invented), initiator, WebSocket events; HAR 1.2. `<img>` subresources and downloads are captured (Download entries, round 5h) |
| Python SDK | **0.5.0 unified wheel** (SDK + `py.typed`/stubs + PyO3 `rapidon._native` in one wheel): `rapidon.get`/`rapidon.Session` native by default (labelled stdlib fallback for unbuilt checkout, `verify=False`, `stream=True`), capture objects, `page.goto` returns `NavigationResult`, full sync/async parity, BiDi + CDP clients, round-5f profile fields (`user_data_dir`, `platform`, `browser_version`, `screen`, `page_load_strategy`, `accept_insecure_certs`, `auth_token`, `browser.fingerprint()`, `browser.cdp()`) |
| Selenium Remote compatibility | Measured subset, **41/41 steps** (Selenium 4.55, stock ChromeOptions; `tests/selenium_remote_test.py`). Not a full-W3C claim: unsupported commands return `unsupported operation` |
| Playwright / Puppeteer over CDP | Playwright `connectOverCDP` **working** (`PLAYWRIGHT-OK`: connect/goto/title/text, norender+render). Puppeteer 26.3.0 connect **20/20** + browser-context isolation **21/21** (round 6). Measured subsets, not full compatibility |
| `rapidon-network` (HTTP client) | Working: proxy HTTP/HTTPS/SOCKS5 with auth and **no silent direct fallback**, pooling, streaming, multipart, cancellation, DNS cache, gzip/brotli/deflate, HTTP/2 |
| `rapidon-capture` (inspector + HAR) | Working: recording, filters, bounded queue, HAR 1.2 import/export |
| C ABI / C++20 / Rust | `librapidon` ABI 1.1 (sync + callback-async, graceful shutdown, log callback) + `rapidon` CLI; C++20 RAII wrapper with CMake install/`find_package(rapidon)`; Rust example 8/8 |
| Android ARM64 / Termux | V8 built from source (no Android prebuilt exists); driver norender+render pass 20/20 under qemu+Bionic (round 7). **Owner device run 2026-12-27**: Termux norender package — `rapidon-http --help`, `rapidon-driver --help`, HTTPS/HTTP2 request, session creation all worked on his phone. Full on-device smoke/render/timings not yet recorded — see `docs/ANDROID.md` |
| Linux aarch64 | Driver norender+render built (round 8), qemu-aarch64 harness **22/22 both variants** incl. render PNG; glibc floor 2.34/2.35. Real ARM64 hardware and musl UNVERIFIED — `docs/round8-linux-aarch64.md` |
| Windows x86_64 | `rapidon-driver.exe` norender+render built (msvc, round 8), Wine 9.0 harness **23/23 both variants** incl. render PNG; needs VC++ Redistributable, exe unsigned. Real Windows UNVERIFIED (Wine ≠ Windows) — `docs/round8-windows.md` |
| Benchmark | Loopback, methodology + raw JSON in `docs/BENCHMARK.md` / `benchmarks/results-round5.json`, incl. competitor legs (Playwright+Chromium, Selenium+Chrome, Obscura CDP, raw reqwest) under identical contention. No marketing speed claim from one contended VM run |

Test evidence (2026-12-26 final verification on the shipped
binaries, headless; per-agent reports in `docs/round5-*.md`,
narrative in `docs/ROUND5_REPORT.md`): `cargo test --release
--workspace` **126 passed**, driver round4 **80/80**, round5_b
**63/63**, round5_f **90/90** norender / **92/92** render,
round5_h **56/56** both, Selenium Remote **41/41**, CDP matrix
**50/54** methods supported on norender (screenshot/print
render-only, IO.read on a missing handle errors honestly, unknown
method `-32601`), Playwright `PLAYWRIGHT-OK`, Python SDK **104
tests OK (1 skipped)**, mypy clean (14 files), C++ **38/38**,
C smoke ALL PASS, unified wheel clean-venv verified.

## Size (small data is a requirement)

Release-dist (opt-level=s, fat LTO, codegen-units=1, strip),
Linux x86_64, measured 2026-12-27 (v2 round final binaries):

| Binary | Bytes | xz -9 |
|---|---:|---:|
| `rapidon-driver` release-dist, **no render** (default) | **60,378,192** | **15,454,444** |
| `rapidon-driver` release-dist, render | **80,047,192** | **28,146,860** |

Trade-off, explicit: the no-render build is ~19.8 MB smaller and
loses **only** screenshot/print (honest `unsupported operation`);
navigation, DOM, JS, capture, cookies, WebDriver, BiDi and CDP are
unaffected. `panic = "abort"` is deliberately **not** used: engine
ops wrap bodies in `catch_unwind` so a panic degrades to an error
return instead of unwinding across the V8 FFI boundary.

Build the small binary:

```bash
export RUSTUP_HOME=$HOME/workspace/tools/rustup
export CARGO_HOME=$HOME/workspace/tools/cargo
export PATH=$HOME/workspace/tools/cargo/bin:$PATH
# smallest (no screenshot/print):
cargo build --profile release-dist -p rapidon-webdriver --no-default-features
# full (screenshot/print):
cargo build --profile release-dist -p rapidon-webdriver
```

## Layout

```
crates/rapidon-engine/    Engine Adapter over Obscura native API
crates/rapidon-webdriver/ rapidon-driver W3C WebDriver + BiDi + CDP server
crates/rapidon-network/   HTTP client (reqwest+rustls), proxy, capture hook
crates/rapidon-capture/   request/response recording, filters, HAR 1.2
crates/rapidon-ffi/       librapidon C ABI 1.1 (sync + callback-async,
                          graceful shutdown, log callback) + `rapidon` CLI
                          (get/post/driver/version; no V8 linked)
cpp/                      C++20 RAII wrapper + CMake dev package
                          (cmake --install, find_package(rapidon))
benchmarks/rust/          Rust API example + HTTP benchmark binaries
python/rapidon/           Python SDK (rapidon.get, rapidon.launch, Page, Element, By,
                          BiDiClient, CDPClient)
python/examples/          runnable examples (full, login, SPA, async, BiDi,
                          WebAuthn, identity/CDP, capture matrix, ...)
NOTICE, LICENSES/         license audit + third-party inventory
tests/testserver/         local test server (HTML/JS/SPA/login/JSON/cookies/WS)
tests/selenium_remote_test.py  measured Selenium Remote probe
docs/WEBDRIVER.md         endpoint table: supported / unsupported / limits
docs/CDP.md               CDP endpoint, method matrix, honest limits
docs/BENCHMARK.md         benchmark methodology + measured numbers
docs/COMPLETION.md        strict internal denominator (179/179; WPT classic 33.50%, bidi 19.64%)
docs/WPT.md               official WPT webdriver/tests raw results
tests/selenium_parity/    local substitutes for the missing probe scripts (declared)
docs/ROUND5_REPORT.md     round 5 final report (evidence, packages, limits)
vendor/obscura/           Obscura clone @ 508d54e (Apache-2.0), own workspace
```

## Run

```bash
./target/release-dist/rapidon-driver --port 4444 --allow-private-network
# remote use: require a token (everything except GET /status)
./target/release-dist/rapidon-driver --port 4444 --auth-token "$RAPIDON_DRIVER_TOKEN"
python3 tests/testserver/server.py --port 8931
```

Python SDK (browser mode):

```python
import rapidon

with rapidon.launch(allow_private_network=True,
                    platform="windows", browser_version="145",
                    screen=(1600, 900), user_data_dir="./profile") as browser:
    page = browser.new_page()
    result = page.goto("http://127.0.0.1:8931/elements")
    print(result.status_code, page.title, page.url)
    print(browser.fingerprint()["consistent"], browser.cdp_url)
    print(page.requests)   # in-engine network capture objects
```

Selenium Remote against the same driver:

```python
from selenium import webdriver
from selenium.webdriver.chrome.options import Options
driver = webdriver.Remote("http://127.0.0.1:4444", options=Options())
# driver.capabilities["browserName"] == "rapidon"  (honest identity)
```

The familiar WebDriver usage, with the variant chosen by the import —
`norender` is the small/fast default build, `render` adds
screenshot/PDF; swapping that one line is the only change:

```python
from rapidon.norender import webdriver, By, Keys, Select
from rapidon.norender import WebDriverWait, expected_conditions as EC
# from rapidon.render import webdriver, By, Keys, Select   # + screenshot/PDF

driver = webdriver.Rapidon()         # spawns rapidon-driver-norender
driver.get("https://example.com")
box = WebDriverWait(driver, 10).until(
    EC.presence_of_element_located((By.ID, "q")))
box.send_keys("rapidon", Keys.ENTER)
driver.quit()                        # session + driver process end
```

The variant binary (`rapidon-driver-norender` /
`rapidon-driver-render`) is resolved from `driver_path=`,
`$RAPIDON_NORENDER_DRIVER_PATH` / `$RAPIDON_RENDER_DRIVER_PATH`,
`$RAPIDON_DRIVER_PATH`, the package's `bin/` folder, `PATH`, `./`, or
a checkout's `target/` — and if it is not found the error lists every
location searched; the other variant is never substituted silently.
`Driver()` is an alias entry point (`from rapidon.norender import
Driver`). No Selenium, no ChromeDriver, no Chromium — the client
is RAPIDON's own. For loopback/private test servers pass
`webdriver.Rapidon(allow_private_network=True)`.

## Tests

```bash
cargo test --release --workspace
cd python
RAPIDON_DRIVER_PATH=$PWD/../target/release-dist/rapidon-driver \
  python3 -m unittest discover -s tests -v
python3 -m mypy rapidon   # or: uvx mypy rapidon
```

(On this VM's stripped system Python, prefix
`PYTHONPATH=~/workspace/tools/python-stdlib/usr/lib/python3.12` and
use `~/workspace/tools/venv-rea-pwntools/bin/python`.)

## Limits declared plainly

- No CAPTCHA/Cloudflare bypass, no "undetectable" claims, stealth off.
- No full-W3C claim: unsupported commands return
  `unsupported operation` (see `docs/WEBDRIVER.md`).
- Puppeteer/Playwright measured subsets only (20/20 + 21/21,
  PLAYWRIGHT-OK), not full compatibility. BiDi/service-worker
  declared partial limits stay named in `docs/COMPLETION.md` N2/N5
  evidence cells.
- Capture timing split: dns/connect/ssl/send are `null` (HAR `-1`)
  because reqwest does not expose them. Live HTTP/3 QUIC is
  unverified (UDP blocked in the build sandbox; opt-in feature
  implemented with a measured decision).
- CDP `Emulation.setUserAgentOverride` after launch is rejected
  (identity is fixed at session creation); print header/footer text
  is Helvetica/WinAnsi (non-ASCII renders as `?`).
- External browsing from this VM needs the egress proxy supplied
  explicitly (`--proxy` / capabilities / `OBSCURA_PROXY`); the SSRF
  guard blocks private addresses unless `--allow-private-network`.
  A configured proxy that fails is an error, never a direct fallback.
- Android: V8-from-source build, qemu 20/20 + owner Termux device
  run (help/HTTPS-HTTP2/session); full device smoke pending.
  Windows: Wine 23/23 only, real Windows unverified. Linux aarch64:
  qemu 22/22 only. Publishing is the owner's hand.

---

#webdriver #headless-browser #browser-automation #selenium-alternative #cdp #bidi #rust #python #rapidon
