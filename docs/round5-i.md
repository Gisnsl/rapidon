# RAPIDON Round 5 — Agent I (ط) report (Python SDK 5f surface + J23 docs)

Date: 2026-12-26. Scope honoured: `python/**`, `README.md`,
`docs/WEBDRIVER.md`, `docs/BENCHMARK.md`, `docs/CDP.md`, this
file. No engine/driver code touched. SDK version stays **0.5.0**
(the unified wheel/native version; this surface is unreleased on
top of it — packaging/version bump is the coordinator's call).
No mocks: every claim ran against the real
`target/release-dist/rapidon-driver` (render, 79,187,032 B,
round-5f build) + local test server, DISPLAY unset.

## Python SDK exposes round-5f capabilities (sync + async) ✅

- `rapidon.Profile` + `rapidon.launch()` / `rapidon.launch_async()` arguments
  (individual arguments win over profile):
  - `user_data_dir` → `rapidon:options.userDataDir`. Verified:
    localStorage + cookie survive session delete and a fresh
    spawned driver process; `cookies.json` written in the dir.
  - `platform` (`windows`/`macos`/`linux`/`android`),
    `browser_version` (`"145"` or `145`; sent as
    `rapidon:options.browserVersion` **and** W3C
    `browserVersion`), `screen=(w, h)` → identity options.
    Verified live: UA `Chrome/145` + Windows, `navigator.platform`
    `Win32`, `userAgentData.platform` `Windows`,
    `screen` `[1600, 900]`; async leg verified Linux identity.
  - `page_load_strategy` (`normal`/`eager`/`none`) → W3C
    capability, echoed and page usable after each. Timing proof
    (none = commit point) stays in `tests/round5_f_driver_test.py`
    C22; the SDK test asserts wiring + echo, and says so.
  - `accept_insecure_certs` → W3C capability +
    `rapidon:options.acceptInsecureCerts`. Verified against a
    real openssl self-signed HTTPS server: rejected by default,
    accepted when opted in, echo `True`.
  - Client-side validation: bad platform/strategy/screen/viewport
    raise `ValueError` before any driver contact.
  - Echo verification (same honesty rule as locale/timezone):
    platform, browser_version, user_data_dir, screen,
    page_load_strategy and accept_insecure_certs must be echoed in
    the returned session capabilities or `launch` deletes the
    session and raises `UnsupportedOperationException`.
- `auth_token` (or `$RAPIDON_DRIVER_TOKEN`): sent as
  `Authorization: Bearer …` + `X-Rapidon-Token` on every driver
  command and on BiDi/CDP WebSocket handshakes (header form, token
  never in a URL); when the SDK spawns the driver it also passes
  `--auth-token` so the spawned driver actually requires it.
  Verified: spawned-with-token session works; no-token and
  wrong-token session creation against it → `401`
  (`WebDriverException.status == 401`); CDP upgrade without token
  refused, with token works.
- Fingerprint: `browser.fingerprint()` / `page.fingerprint()`
  (sync) and `await browser.fingerprint()` /
  `await page.fingerprint()` (async) →
  `GET /session/{id}/rapidon/fingerprint`. Verified
  `consistent: true`, `chromeMajor: "145"`, `mismatches: []`.
- CDP endpoint: `browser.cdp_url` (from `rapidon:cdpUrl` cap,
  `None` on older drivers — never guessed), `browser.cdp()` →
  new `rapidon.CDPClient` (`python/rapidon/cdp.py`, stdlib WebSocket
  reusing the BiDi transport): `command(method, params,
  session_id=...)`, `get_version`, `get_targets`, `evaluate`,
  `navigate_page`, `next_event`/`wait_for_event`; unknown methods
  raise new `rapidon.CDPException` with the numeric code (`-32601`
  verified). Verified same-page semantics: CDP sees the WebDriver
  title, CDP navigation is visible to WebDriver. Async parity:
  `AsyncBrowser.cdp_url`/`cdp()`/`fingerprint()`,
  `AsyncPage.fingerprint()`; the parity-surface test still passes
  with empty diff.
- Example: `python/examples/identity_cdp_example.py` — identity
  profile + persistent dir + fingerprint + CDP + auth token +
  relaunch persistence. Run live: goto 200, Windows/Chrome-145
  UA, fingerprint consistent, CDP `rapidon/0.1.0`, persisted
  localStorage `yes`.

## expectedFailure re-check against latest driver ✅/⚠️

- `test_img_subresource_captured`: **unexpected success** against
  the round-5f release-dist driver — `<img>` subresources are now
  loaded/captured. `expectedFailure` marker removed; test passes
  as a normal test.
- `test_download_in_capture_requests`: still an expected failure
  (downloads in `downloads()`, not capture entries). Marker kept,
  documented in README/WEBDRIVER/python README.

## J23 — stale docs updated to reality ✅

- `README.md`: Round 5 status (cap 64/50 concurrent, BiDi + own
  CDP, identity/persistence, fingerprint, auth token, real
  pageLoadStrategy/acceptInsecureCerts, capture completeness,
  SDK 0.5.0 unified wheel + native `rapidon.get` + 5f fields,
  Selenium 41/41, Playwright connect-but-goto-timeout, Puppeteer
  untested), round-5f sizes (norender 59,427,920 / xz 15,155,728;
  render 79,187,032 / xz 27,884,888), round-4 uncontended vs
  round-5f contended speed medians, limits rewritten (one-window,
  window.open stub, isTrusted, rect, clipboard, stdlib `rapidon.get`
  claims all gone).
- `docs/WEBDRIVER.md`: session cap 64, auth token, honoured
  capabilities (pageLoadStrategy none/eager/normal,
  acceptInsecureCerts, webSocketUrl/BiDi, userDataDir, identity,
  chromeOptions args), full endpoint table incl. computedlabel/
  role, se/log, network_connection/orientation/contexts,
  WebAuthn, FedCM unsupported, fingerprint, extension routes;
  BiDi section with declared limits; dialogs freeze JS (was
  "do not block"); real WindowProxy, inline rect, isTrusted,
  touch events, clipboard session store, capture completeness
  with timing-split honesty, print header/footer + shrinkToFit,
  maximize/minimize/fullscreen real state, SSRF/auth limits.
- `docs/BENCHMARK.md`: round-5 headline (round-4 uncontended vs
  round-5f contended), round-5e legs (driver table, 10/50
  sessions with cap-16→64 note, CPU, profiling, POST/streaming/
  proxy), competitor comparison table (Playwright+Chromium,
  Selenium+Chrome, Obscura CDP, raw reqwest) with the
  no-marketing-claim reading, round-3 table kept as labelled
  history, not-measured list updated.
- `docs/CDP.md`: rewritten around RAPIDON's own endpoint
  (per-session `rapidon:cdpUrl`, browser-level `/cdp` +
  `/json/version` + `/json/list`, auth on upgrade, SDK
  `CDPClient`), full 50/54 method matrix, Storage/IO + dialog
  events, Playwright/Puppeteer honest status, declared limits
  (setUserAgentOverride rejected, isolated world = page realm,
  render-only screenshot/print). Round-3 `obscura serve` probe
  limits explicitly marked as no longer bounding RAPIDON capture.
- `python/README.md`: round-5f SDK bullet, identity/CDP example
  listed, Round-2-driver paragraph and `<img>` gap corrected.

## Tests (measured)

- New `python/tests/test_round5_i.py`: **7 tests, OK** (validation
  unit; identity/screen/fingerprint/CDP sync; userDataDir
  persistence; pageLoadStrategy ×3; acceptInsecureCerts vs real
  self-signed HTTPS; auth-token spawn + 401s + CDP upgrade;
  async identity/fingerprint/CDP).
- Full Python suite (`RAPIDON_DRIVER_PATH=target/release-dist/
  rapidon-driver`, DISPLAY unset): **104 tests, OK — 102 passed,
  1 skipped, 1 expected failure** (download-in-capture), 26.2 s.
  (Round 5g's alert-deadlock/screenshot errors are gone on this
  driver build.)
- mypy: `uvx mypy rapidon` — **Success, no issues, 13
  source files** (was 12; `cdp.py` added). `compileall` clean.
- Example `identity_cdp_example.py` run live (output above).

## Files changed

- `python/rapidon/browser.py` (Profile fields, validation, auth
  client, fingerprint, cdp_url/cdp, launch wiring + echo checks),
  `python/rapidon/cdp.py` (new), `python/rapidon/bidi.py`
  (auth-token handshake header), `python/rapidon/async_api.py`
  (fingerprint/CDP parity), `python/rapidon/exceptions.py`
  (`CDPException`), `python/rapidon/__init__.py` (exports),
  `python/README.md`, `python/examples/identity_cdp_example.py`
  (new), `python/tests/test_round5_i.py` (new),
  `python/tests/test_round5_g.py` (img xfail removed)
- `README.md`, `docs/WEBDRIVER.md`, `docs/BENCHMARK.md`,
  `docs/CDP.md`, `docs/round5-i.md` (this file)

## Remaining / for coordinator

- Downloads are not capture entries (engine/driver scope; xfail
  test ready to flip).
- Playwright `connectOverCDP` goto load-wait timeout; Puppeteer
  untested (not installed). Documented, not claimed.
- SDK version bump / wheel rebuild for the 5f surface, and
  `python/build/` + `rapidon.egg-info/` stale artefacts (from
  round 5g note) — packaging owner's call; publish is the
  owner's hand.
- `docs/COMPLETION.md` denominator was out of scope here; rows
  A20/C22/E2/E3/E6/E8/E10/H1/I2/J23/L7 and the Python/CDP rows
  should flip on the coordinator's recompute using round5-f + this
  report as evidence.
