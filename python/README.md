<p align="center">
  <img src="assets/banner.svg" alt="RAPIDON" width="100%">
</p>
<p align="center">
  <img src="assets/icon.svg" alt="RAPIDON icon" width="96">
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
pip install selenium           # only for the Selenium-shaped API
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

## Quick start (Selenium-shaped, the settled API)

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
variant is never substituted silently. The native API
(`rapidon.launch()`, `rapidon.get()`, async, BiDi, CDP, HAR) needs
no Selenium at all; see `USAGE.md` and `examples/`.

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

## Python SDK reference

```python
import rapidon
from rapidon import expected_conditions as EC

# Direct HTTP (native rapidon._native inside the wheel)
r = rapidon.get("https://example.com")
print(r.status_code, r.backend, r.text[:100])

s = rapidon.Session()
s.post("http://127.0.0.1:8931/login", data={"username": "demo", "password": "rapidon"})
print(s.get("http://127.0.0.1:8931/protected").text)

# Browser via rapidon-driver, with a per-session profile
profile = rapidon.Profile(user_agent="MyAgent/1.0", viewport=(1024, 768))
with rapidon.launch(allow_private_network=True, profile=profile) as browser:
    page = browser.new_page()
    result = page.goto("http://127.0.0.1:8931/login")  # NavigationResult
    print(result.status_code, result.title)
    rapidon.WebDriverWait(page, 10).until(
        EC.presence_of_element_located((rapidon.By.ID, "username"))
    ).send_keys("demo")
    page.find_element(rapidon.By.ID, "password").send_keys("rapidon")
    rapidon.WebDriverWait(page, 10).until(
        EC.element_to_be_clickable((rapidon.By.ID, "login-btn"))).click()
    print(page.title, page.url)
    for resp in page.get_responses(url_contains="/api/", status=200):
        print(resp.status_code, resp.url, resp.json())  # capture objects
    print(page.har_filtered(method="GET")["log"]["entries"][0]["request"]["url"])
    page.screenshot("shot.png")

# Async (real asyncio; driver commands run in a worker thread)
async with await rapidon.launch_async(allow_private_network=True) as browser:
    page = browser.new_page()
    result = await page.goto("http://127.0.0.1:8931/js")
    print(result.status_code)
    button = await page.wait_until(
        EC.element_to_be_clickable((rapidon.By.ID, "mutate-btn")), timeout=10)
    await button.click()
    print(await page.title())
```

Full runnable examples: `examples/full_example.py`,
`examples/login_example.py` (page objects + HAR export/re-import),
`examples/spa_example.py` (hash routing + capture waits),
`examples/capture_matrix_example.py` (capture objects + matrix),
`examples/react_next_example.py` (React-like/Next-like fixtures),
`examples/websocket_capture_example.py` (real WS echo + captured
events), `examples/bidi_example.py` (WebDriver BiDi),
`examples/identity_cdp_example.py` (round-5f identity profile,
persistent userDataDir, fingerprint, same-session CDP, auth token),
`examples/webauthn_example.py` (virtual authenticator), and
`examples/async_example.py`. They start the local test server
in-process unless `RAPIDON_TESTSERVER_URL` is set.

## Install (2027.1.0.1: light wheel + smart download)

`pip install rapidon` — one light `py3-none-any` wheel with the SDK
and the embedded Rust source for the self-build fallback, **no
driver binaries inside**. First run downloads the platform archive
(`rapidon-<platform>.tar.xz`, render + norender) from GitHub
Releases, verifies SHA-256 against the embedded manifest, and
caches it in `~/.cache/rapidon`. `pip install "rapidon[android]"`
(or `[windows]` / `[linux-arm64]` / `[linux-x86_64]` / `[macos]`)
adds a tiny `rapidon-bin-<platform>` marker package pinning that
download to one platform. The download is at **first run, not
during `pip install`** (pip has no post-install hook for this).
Build the PyPI set from a checkout with
`python3 tools/build_wheel.py --mode pypi --out DIR` (refuses an
incomplete release manifest; archives + manifest come from
`tools/build_release_assets.py`).

The PyO3 extension `rapidon._native` is **not** in the wheel;
`rapidon.get`/`Session` use the labelled stdlib backend there
(`response.backend == "stdlib"`), native when the extension is
separately built and importable.

## Honest scope (SDK surface through round 5f; packaging 2027.1.0.1)

- **`rapidon.get` / `rapidon.post` / `rapidon.Session` use the native backend**
  (`rapidon._native`, Rust rapidon-network: pooling, cookies,
  gzip/brotli/deflate, HTTP/2, HTTP/HTTPS/SOCKS5 proxies, no silent
  direct fallback, `Session(capture=True)` capture objects + HAR)
  whenever the extension is importable. In the 2027.1.0.1 wheel it is not bundled, so the labelled stdlib backend
  (`session.backend == "stdlib"`) serves HTTP there; it also covers
  `verify=False` (native always verifies TLS) and `stream=True`
  (chunked `iter_content` / `download_to`, backend
  `"stdlib-stream"`). Multipart `files=` works on both.
  `rapidon.aget`/`rapidon.apost`/`rapidon.AsyncSession` are the
  async HTTP surface.
- **Capture objects (spec §6)**: `page.requests[i].url/.method/
  .headers/.body/.response`, `page.responses[i].status_code/
  .headers/.text/.json()/.body/.request`, `page.websocket_events()`.
  Objects are dict subclasses holding the raw driver payload, so
  `entry["url"]` / `entry.get("status")` keep working.
  `page.goto(url)` returns a real `NavigationResult`
  (`status_code`/`response`/`redirect_chain` from capture during
  the navigation; `None` status when capture is off — never faked).
- **Async parity**: AsyncPage/AsyncElement/AsyncBrowser expose the
  full sync surface (windows/frames/alerts/actions/select/shadow/
  storage/interception/downloads/WebAuthn/capture), plus
  AsyncActionChains/AsyncSelect/AsyncAlert/AsyncShadowRoot.
- **`rapidon.launch()` / `rapidon.launch_async()` talk real W3C WebDriver HTTP to a
  real rapidon-driver** (RAPIDON's own server over its engine adapter; no
  Selenium, no ChromeDriver, no external Chromium). If no driver is
  reachable and none can be launched, `DriverNotFoundError` explains what
  was tried — never a fake browser.
- **Explicit waits are real polling**: `WebDriverWait(page|browser,
  timeout, poll_frequency).until(condition)` / `.until_not(...)` re-runs
  the condition against the live driver; on timeout it raises
  `WaitTimeoutException` (alias `TimeoutException`) carrying the timeout
  and the last polling error. `rapidon.expected_conditions` provides
  presence / visibility / invisibility / clickable / text-in-element /
  text-in-value / title / url / staleness / selected / window-count /
  alert conditions. Note: this engine fires JS timers while actively
  waiting (navigation, `execute_async_script`), not while idle between
  commands — a `setTimeout` that adds an element will not fire during a
  bare wait poll; wait on fetch/navigation-driven changes instead.
- **Async API is real asyncio**: every command runs the sync SDK call via
  `asyncio.to_thread`, so the event loop is never blocked (verified by a
  heartbeat test during an 800 ms async script). `AsyncPage.wait_until`
  polls with `asyncio.sleep` between worker-thread condition checks.
- **Locators**: all eight `rapidon.By.*` strategies (id, name, class name, tag
  name, link text, partial link text, css selector, xpath) on `Page`,
  `Browser`, and scoped on `Element` (`element.find_element(s)`).
  `execute_script` converts `Element` arguments/results to/from W3C
  element references.
- **Standard endpoints, classified failures**: frames
  (`switch_to_frame/parent/default_content`), windows
  (`new_window/switch_to_window/close`, rect, maximize/minimize/
  fullscreen), alerts (`alert_text/accept_alert/dismiss_alert/
  send_alert_text`), Actions (`ActionChains(...).perform()`,
  `perform_actions`, `release_actions`), print-to-PDF (`print_page`),
  file upload (`element.upload_file`), and element screenshot all send
  the standard W3C requests. Whatever the driver build cannot honour
  comes back as `UnsupportedOperationException` /
  `UnknownCommandException` / `NoSuchAlertException` etc. — the SDK never
  simulates a result. Against the current driver all of these work
  (Actions incl. touch, nested/cross-origin frames, multi-window,
  modal alerts that freeze JS, print with header/footer templates
  and element screenshot on the render build).
- **Round-4 surface (all over existing driver endpoints; no new
  endpoints invented)**: `rapidon.Keys` (W3C special keys),
  `rapidon.Select` (`<select>` helper; selection sets real DOM
  selectedness + input/change events because `<option>` is not
  displayed and click rightly refuses it — and single-select goes
  through `select.value`, measured necessary on this engine),
  `element.shadow_root` -> `rapidon.ShadowRoot` scoped search (closed
  roots raise `NoSuchShadowRootException`), `page.switch_to` /
  `browser.switch_to` (frame/parent/default/window/new_window/
  alert/active_element, Selenium-shaped), `rapidon.Alert`,
  `element.submit()` / `scroll_into_view()` (real JS, documented),
  ActionChains wheel (`scroll_by_amount`/`scroll_to_element`),
  `drag_and_drop_by_offset`, `move_to_element_with_offset`,
  `send_keys_to_element`, and fuller `Browser` delegations
  (cookies/timeouts/screenshot/print/windows/rect).
- **WebDriver BiDi (Round 5)**: `rapidon.launch(bidi=True)` requests the
  `webSocketUrl` capability (verified in the returned capabilities,
  like locale/timezone) and `browser.bidi()` returns an
  `rapidon.BiDiClient` — a stdlib WebSocket client with
  `subscribe`/`wait_for_event`/`events`, `script_evaluate`,
  `script_call_function`, preload scripts, `get_tree`,
  `locate_nodes`, and raw `command(method, params)` for the rest of
  the driver's BiDi surface (browsingContext, script, input,
  storage, emulation, permissions, browser; network events).
  Errors raise `rapidon.BiDiException` with the spec error string.
  Standalone: `rapidon.BiDiClient.connect("ws://127.0.0.1:4444/bidi")`
  + `session_new()`. Declared limits: events are poll-detected
  (150 ms), console-log capture starts at subscription, preload
  scripts run after driver navigations, network interception
  pause/continue is explicit `unsupported operation`.
- **Virtual authenticator (Round 5)**:
  `page.add_virtual_authenticator(...)` /
  `get_credentials` / `remove_virtual_authenticator` /
  `set_user_verified` over the W3C WebAuthn endpoints. The driver
  owns the credential store and injects a real ES256 WebAuthn
  polyfill (attestation `none`) into navigated documents;
  `navigator.credentials.create/get` produce verifiable signatures.
- **Round-4/5 driver surface in the SDK** (sync + async):
  emulation (`set_locale/timezone/geolocation/media`,
  `set_network_conditions`, `set_offline`), interception
  (`mock_url`, `block_url`, `add_intercept_rule`, `intercept_log`),
  permissions, clipboard, local/session storage, downloads
  (`wait_download`, `download_content`), `get_log("browser")`,
  orientation, contexts, and `element.aria_label` / `aria_role`.
  The async API covers the full Page/Element/Browser surface.
- **Round-5f identity/persistence/CDP/auth (sync + async)**:
  `rapidon.launch(platform="windows"|"macos"|"linux"|"android",
  browser_version="145", screen=(1600, 900),
  user_data_dir="./profile", page_load_strategy="none"|"eager"|
  "normal", accept_insecure_certs=True, auth_token="...")` — or the
  same fields on `rapidon.Profile`. `user_data_dir` persists cookies +
  localStorage across session delete and driver restart; identity
  fields agree across UA/`navigator.platform`/`userAgentData`/
  `screen.*`/wire Client Hints; `page_load_strategy="none"` returns
  at the commit point; `accept_insecure_certs` is per-session
  (verification on by default). Fields are verified against the
  echoed session capabilities — an unapplied field raises
  `UnsupportedOperationException` instead of being silently
  ignored. `auth_token` (or `$RAPIDON_DRIVER_TOKEN`) is sent as
  `Authorization: Bearer ...` on driver commands and BiDi/CDP
  handshakes, and passed as `--auth-token` when the SDK spawns the
  driver. `browser.fingerprint()` / `page.fingerprint()` is the
  local identity self-check (`consistent` + named `mismatches`);
  `browser.cdp_url` / `browser.cdp()` give an `rapidon.CDPClient` over
  the same session/page as WebDriver (`command`, `evaluate`,
  `navigate_page`, events; unknown methods raise `rapidon.CDPException`
  `-32601`). Async: `launch_async` takes the same arguments,
  `await browser.fingerprint()`, `browser.cdp_url`/`browser.cdp()`.
- **Page objects + retry/capture waits**: `rapidon.BasePage` (wait/find/
  click/type_text/text_of/wait_text with explicit waits and
  stale-retry that re-finds per attempt), `rapidon.retry_on_stale`
  (direct or decorator), and `rapidon.wait_for_request` /
  `rapidon.wait_for_response` (also `page.wait_for_*`) polling the real
  capture with the `get_requests`/`get_responses` filters; timeouts
  raise `WaitTimeoutException` stating how many entries capture
  holds.
- **HAR import/export**: `page.export_har(path=None, **filters)`
  returns an `rapidon.HarDocument` from the real capture;
  `rapidon.load_har`/`rapidon.dump_har` import HAR client-side (no driver
  HAR-import endpoint). WebSocket events are captured live by the
  engine into HAR `_webSocketMessages` (see
  `page.websocket_events()`); `<img>` subresources are loaded and
  captured (verified against the round-5f driver; the round-5g
  expected-failure marker was removed). Remaining measured gap:
  downloads appear in `page.downloads()` but not as capture
  entries (locked as an expected-failure test in
  `tests/test_round5_g.py`).
- **Context managers clean up for real**: `with rapidon.launch() as browser`
  deletes the session and terminates a spawned driver; `with
  browser.new_page() as page` sends `DELETE /window` — on a
  single-window driver that ends the session (the `Browser` is marked
  closed), on a multi-window driver it closes just that window.
  `rapidon.Session` is also a context manager.
- **Exceptions are typed by W3C error string**: `NoSuchElementException`,
  `StaleElementReferenceException`, `InvalidSessionIdException`,
  `InvalidArgumentException`, `InvalidSelectorException`,
  `UnsupportedOperationException`, `UnknownCommandException`,
  `NoSuchWindow/Frame/Alert/CookieException`,
  `ElementNotInteractableException`, `SessionNotCreatedException`,
  `WebDriverTimeoutException`, `JavaScriptException`, ... Unknown error
  strings surface as plain `WebDriverException` with the original
  `error`/`message`/HTTP `status` preserved.
- **Network capture is real**: `page.requests` / `page.responses` /
  `page.har()` read `GET /session/{id}/rapidon/network/{requests,
  responses,har}`, fed by in-engine request/response callbacks (not
  MITM). Capture is **on by default** (`capture_network=True`, bounded
  store); with `capture_network=False` these raise
  `CaptureNotAvailableError` instead of returning a fabricated list.
  Request bodies are not exposed by the engine callbacks and are
  recorded as `null`. Filters — `page.get_requests(...)`,
  `page.get_responses(...)`, `page.har_filtered(...)` with
  `domain=` (host or parent domain), `method=`, `status=` (int or
  iterable; for requests it joins to responses by capture id),
  `url_contains=`, and `resource_type=` — run client-side over the real
  capture. Caveat, from the actual contract: completed request/response
  entries do **not** carry `resourceType` (only still-pending requests
  do), so a resource-type filter only matches entries exposing the
  field; nothing is inferred.
- **Per-session profile/proxy**: `launch(profile=rapidon.Profile(...))` or the
  individual `proxy=` / `user_agent=` / `viewport=(w, h)` / `locale=` /
  `timezone=` arguments. Proxy (W3C proxy capability +
  `rapidon:options.proxy`), user-agent (`rapidon:options.userAgent`),
  and viewport (`rapidon:options.viewport`) are applied by the driver
  per session — two sessions on one driver can use different proxies
  (verified against a local proxy: the direct session bypassed it, a
  dead proxy fails navigation, no silent direct fallback). **Locale and
  timezone are not applied by the current driver**: they are sent as
  `rapidon:options.locale/timezone` and verified against the returned
  session capabilities; if the driver does not echo them, `launch`
  deletes the session and raises `UnsupportedOperationException` rather
  than pretending. `extra_capabilities={...}` merges standard caps
  (e.g. `pageLoadStrategy`) into `alwaysMatch` verbatim.
- Pages from one `Browser` share the driver's single window/session;
  `new_page()` is a fresh handle, not an isolated tab. For isolation,
  launch another `Browser` (the driver supports concurrent sessions).
- Screenshot needs a driver built with the render feature; the
  smaller no-render build returns `unsupported operation` for it.

Zero third-party dependencies; Python ≥ 3.9 (`requires-python`),
tested 2026-12-28 on CPython 3.9.25, 3.10.22, 3.11.18, 3.12.3,
3.13.18, 3.14.10 and 3.15.2 (install + import + live norender
session each; see `docs/packaging-python-compat.md`). Python 3.8
and older are not supported (`asyncio.to_thread` floor). Incl.
Termux.
Type hints throughout the public surface.

## `rapidon.launch()` driver resolution

1. `driver_url="http://127.0.0.1:4444"` argument
2. `$RAPIDON_DRIVER_URL`
3. A local binary — `driver_path=...`, `$RAPIDON_DRIVER_PATH`, `PATH`,
   `./rapidon-driver`, `target/release/rapidon-driver`,
   `target/release-dist/rapidon-driver` — spawned as
   `rapidon-driver --port <free-port>` (plus `--allow-private-network`
   when requested; the proxy is per-session via capabilities, not a
   driver flag), polled on `GET /status`, and terminated by
   `browser.quit()` / context-manager exit.

`launch(headless=True, proxy="socks5://127.0.0.1:1080",
capture_network=True, allow_private_network=False)` sends capabilities
`{"browserName": "rapidon", "rapidon:options": {"headless": ...,
"captureNetwork": ..., "allowPrivateNetwork": ..., "proxy": ...,
"userAgent": ..., "viewport": {...}}, "proxy": {W3C proxy object}}`.
A driver that cannot honour the proxy fails session creation or
navigation; there is no silent direct fallback.
`allow_private_network=True` only works when the driver was started
with `--allow-private-network` (operator opt-in against SSRF), or when
the SDK spawns the binary itself.

## Driver contract used

`POST /session {capabilities:{alwaysMatch:{...}}}` →
`{value:{sessionId,capabilities}}`; `DELETE /session/{id}`;
`POST /session/{id}/url`; `GET .../url|title|source|screenshot`;
`POST .../back|forward|refresh`;
`POST .../element|elements {using,value}` and scoped
`POST .../element/{eid}/element|elements` →
`{value:{"element-6066-11e4-a52e-4f735466cecf": id}}`;
`GET .../element/active`;
`POST .../element/{eid}/click|value {text}|clear`;
`GET .../element/{eid}/text|name|attribute/{name}|property/{name}|
displayed|enabled|selected|rect|css/{property}|screenshot`;
`POST .../execute/sync|async {script,args}`;
`POST .../actions`, `DELETE .../actions`;
`POST .../frame`, `POST .../frame/parent`;
`GET .../alert/text`, `POST .../alert/accept|dismiss|text`;
`POST .../print`;
`GET|POST|DELETE .../cookie`, `GET|DELETE .../cookie/{name}`;
`GET|POST .../timeouts`; `GET|POST|DELETE .../window`,
`GET .../window/handles`, `POST .../window/new`,
`GET|POST .../window/rect`, `POST .../window/maximize|minimize|fullscreen`;
`GET .../rapidon/network/{requests,responses,har}`,
`DELETE .../rapidon/network`; `GET /status`.
Errors: `{value:{error,message}}` → mapped to typed exceptions.
Full endpoint table incl. unsupported commands: `../docs/WEBDRIVER.md`.

Locator `using` values sent verbatim: `id`, `name`, `class name`,
`tag name`, `link text`, `partial link text`, `css selector`, `xpath`
(`rapidon.By.*`) — all implemented and tested.

Selenium usage verbatim, variant chosen by import (needs
`pip install selenium`; spawns the variant driver, `quit()` kills
it; binary auto-selected from the bundled
`rapidon/bin/<platform>/<variant>/rapidon-driver`, else explicit
`$RAPIDON_NORENDER_DRIVER_PATH` / `$RAPIDON_RENDER_DRIVER_PATH` /
`$RAPIDON_DRIVER_PATH`, the self-build cache, legacy `PATH`/`./`/
checkout `target/`, or a self-build from the embedded source —
explicit `DriverNotFoundError` listing searched locations when
self-build is disabled/absent; never a silent fallthrough to the
other variant). The Selenium driver also carries
`driver.requests` / `driver.responses` capture objects:

```python
from rapidon.norender import webdriver, By, Keys, Select
from rapidon.norender import WebDriverWait, expected_conditions as EC
# from rapidon.render import ...   # same script, + screenshot/PDF

driver = webdriver.Rapidon()       # or Driver()
driver.get("https://example.com")
driver.find_element(By.ID, "q").send_keys("rapidon", Keys.ENTER)
driver.quit()
```

Selenium-shaped conveniences on `Browser`: `get`, `find_element(s)`,
`execute_script`, `execute_async_script`, `title`, `current_url`,
`page_source`, `get_cookies`, `add_cookie`, `delete_cookie(s)`,
`set_timeouts`, `implicitly_wait`, `window_handle(s)`, `back`,
`forward`, `refresh`, `quit`. Shape compatibility only — no Selenium
code or dependency, and no claim of full Selenium compatibility. (The
driver itself also passes a measured Selenium Remote probe, 16/16
steps; see `../tests/selenium_remote_test.py`.)

## Tests

```bash
# driver + test server first (or let the SDK spawn the binary):
../target/release/rapidon-driver --port 4444 --allow-private-network &
cd ~/workspace/RAPIDON/python
RAPIDON_DRIVER_URL=http://127.0.0.1:4444 python3 -m unittest discover -s tests -v
# or spawn-per-launch:
RAPIDON_DRIVER_PATH=../target/release/rapidon-driver \
    python3 -m unittest discover -s tests -v
```

HTTP tests start the test server (`../tests/testserver/`) in-process on an
ephemeral port and make real requests. Browser tests run only when a
driver is available (`RAPIDON_DRIVER_URL` / `RAPIDON_DRIVER_PATH` / binary
on PATH or `target/release/`); otherwise they skip with the reason printed.
Browser tests need private-network access for the loopback test server:
either a driver started with `--allow-private-network` (URL mode) or the
SDK-spawned binary (the tests pass `allow_private_network=True`).

Measured Round 4 (2026-12-26, `dist-variants/rapidon-driver-round3-render`,
spawned per launch): **77 tests, 76 passed, 1 skipped** (the
driver-absent loud-failure test, N/A with a driver present; Round 3
was 62/61/1). The 15 new Round-4 tests cover HAR import/filter/
summary/WebSocket-extension parsing, retry logic, BasePage login,
capture waits + timeout, HAR export-to-file/re-import, Select,
shadow roots (open + closed error), switch_to frame/alert/window,
Keys.ENTER form submit, ActionChains wheel, and Browser
delegations. All four examples run end-to-end against the local
test server.

> On this VM the system Python stdlib is stripped; prefix commands with
> `PYTHONPATH=~/workspace/tools/python-stdlib/usr/lib/python3.12`
> (verified). Not needed on a normal Python install / Termux.
