# CDP in RAPIDON — what exists, how to run it, what was measured

Date: 2026-12-26 (Round 5f + SDK exposure round 5i). Probe:
`tests/round5_f_cdp_matrix.py` + `tests/round5_f_driver_test.py`
(90/90 norender, 92/92 render) + `tests/round5_f_playwright_test.mjs`.

## How CDP is exposed (round 5f H1)

**`rapidon-driver` serves its own CDP endpoint over the same
core/session as WebDriver.** CDP navigation and cookies are
visible to WebDriver and vice versa (tested).

- Per-session: `ws://host/session/{id}/cdp`, echoed in session
  capabilities as `rapidon:cdpUrl`. Every method routes through
  that WebDriver session's thread/page.
- Browser-level: `ws://host/cdp` plus Chrome-shaped discovery
  `GET /json/version` and `GET /json/list` (unwrapped) for
  Playwright/Puppeteer-shaped clients.
  `Target.createTarget` / `Target.createBrowserContext` create
  real sessions; flatten-mode `sessionId` routing is supported.
- Auth: with `--auth-token`, the WebSocket upgrade requires
  `Authorization: Bearer …` (or `X-Rapidon-Token`, or `?token=`).
  No token → upgrade rejected (tested).
- Python SDK: `browser.cdp_url`, `browser.cdp()` → `CDPClient`
  (`command`, `get_version`, `get_targets`, `evaluate`,
  `navigate_page`, events), or standalone
  `rapidon.CDPClient.connect(url, auth_token=...)`. Unknown methods
  raise `CDPException` with code `-32601`.
- The vendored engine binary also has its own CDP server
  (`obscura serve`, probed in round 3: 44/45 steps). That is the
  engine's surface, not RAPIDON's; RAPIDON clients should use the
  driver endpoint above, which shares state with WebDriver.

```bash
rapidon-driver --port 4444 --allow-private-network
curl http://127.0.0.1:4444/json/version
curl http://127.0.0.1:4444/json/list
```

```python
import rapidon
with rapidon.launch(allow_private_network=True) as browser:
    page = browser.new_page()
    page.goto("http://127.0.0.1:8931/js")
    cdp = browser.cdp()
    print(cdp.get_version()["product"])     # rapidon/0.1.0
    print(cdp.evaluate("document.title"))   # same page as WebDriver
```

Identity honesty: `Browser.getVersion` reports the RAPIDON
product (`rapidon/0.1.0` in the SDK example run), not Chrome. The
page identity (UA/`userAgentData`/Client Hints) is the session
profile (`platform`/`browserVersion`/`screen`); see
`docs/WEBDRIVER.md` and the fingerprint self-check.

## Method matrix (norender probe, 50/54 supported)

Probed live by `tests/round5_f_cdp_matrix.py`. Unknown methods
return `-32601`, never fake success.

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

Additionally implemented and exercised by the Playwright probe:
`Browser.setDownloadBehavior`,
`Target.createTarget/createBrowserContext/disposeBrowserContext/
attachToTarget/detachFromTarget/closeTarget/activateTarget`,
`Page.navigate/reload/createIsolatedWorld/
handleJavaScriptDialog/removeScriptToEvaluateOnNewDocument`,
`Runtime.runIfWaitingForDebugger`,
`Emulation.setFocusEmulationEnabled`, lifecycle/network/
execution-context events after navigation,
`Target.attachedToTarget` on auto-attach. Storage/IO are real:
`Storage.getCookies/setCookies/clearCookies/getUsageAndQuota/
clearDataForOrigin`, `Network.*Cookies`, `IO.read/IO.close` over
real stream handles (`Page.printToPDF`
`transferMode: ReturnAsStream`, render build). Dialog events
`Page.javascriptDialogOpening/Closed` are emitted from the shared
modal dialog handle; `Page.handleJavaScriptDialog` resolves the
page dialog off the frozen session thread.

## Playwright / Puppeteer (honest status)

- **Playwright `connectOverCDP`**: **working** (round 5h):
  connects, discovers the context, `page.goto` + `title()` +
  `textContent()` pass (`PLAYWRIGHT-OK`, norender and render;
  coordinator re-ran norender). The earlier load-wait timeout was
  the utility world: `Page.createIsolatedWorld` now returns a
  distinct context id with `Runtime.executionContextCreated`.
- **Puppeteer**: not installed anywhere in the workspace
  (searched); not tested, not faked.

## Declared limits

- `Emulation.setUserAgentOverride` after launch is rejected
  honestly (identity is fixed at session creation via
  `platform`/`browserVersion`); a matching UA is accepted.
- `Page.createIsolatedWorld` returns a distinct protocol context
  id over the same page realm (single-realm engine, declared).
- Screenshot/print are render-build only; norender returns
  honest `-32000` errors for those two.
- Capture timing split: dns/connect/ssl/send are `null`/`-1`
  (reqwest does not expose them). Request bodies, complete wire
  headers, redirect chains, initiators and HTTP version **are**
  captured (round 5f) — the round-3 CDP probe limits (no postData,
  partial headers, no protocol/timing) described the vendored
  `obscura serve` surface and no longer bound RAPIDON capture.
- Print header/footer text is Helvetica/WinAnsi: non-ASCII
  template characters render as `?`.

## Reproduce

```bash
python3 tests/round5_f_cdp_matrix.py     # 50/54 method matrix
python3 tests/round5_f_driver_test.py    # incl. CDP same-session + auth
node tests/round5_f_playwright_test.mjs  # connectOverCDP probe
python3 benchmarks/cdp_probe.py          # round-3 obscura serve probe
```
