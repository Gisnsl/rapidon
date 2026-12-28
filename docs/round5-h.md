# RAPIDON Round 5h — final closure (agent H)

Scope: `vendor/obscura/**`, `crates/rapidon-engine`,
`crates/rapidon-webdriver`, `crates/rapidon-capture`,
`tests/round5_h_driver_test.py`, this report. All numbers below
were measured on this VM on 2026-12-26 with the binaries named;
build success was never counted as runtime proof.

## Closed items

### 1. `<img>` subresources load and are captured

Root cause: parser images were lazy until JS observed them, and
the image metadata ops (`op_image_metadata` /
`op_load_image_metadata`) were render-only; the norender path
fake-completed with width 0 and no network fetch.

- `vendor/obscura/crates/obscura-js/src/ops.rs`: the render
  resource fetcher (interception, CORS, cookies, capture
  callbacks, SSRF/proxy via the page transport) is no longer
  render-gated; norender image ops fetch for real, dedupe
  in-flight loads, honour blocked URLs, decode `data:` locally,
  and parse intrinsic dimensions from the bytes (PNG/GIF/BMP/
  ICO/WebP/JPEG/AVIF/SVG width-height then viewBox). Unit tests
  for the dimension parser are in the same file.
- `vendor/obscura/crates/obscura-browser/src/page.rs`:
  `load_document_images` queues every eager `document.images`
  entry after parser scripts and waits for completion (bounded
  by the navigation deadline) for load/network-idle strategies,
  so `load`/`error` events fire and capture sees the Image
  exchanges before `goto` returns. `loading=lazy` stays deferred
  until observed; DomContentLoaded strategy queues without
  waiting, matching subresource semantics.

Measured (round5_h, norender and render): SVG complete
40×30, PNG complete 1×1, broken image complete with
naturalWidth 0, srcset picks the 100w candidate for
`sizes=100px`, capture contains exactly the four Image entries
(logo.svg, pixel.png, missing.png, small.png), dynamic
`new Image()` fires load/error.

### 2. Downloads appear in capture entries

- New `ResourceType::Download` in obscura-net and
  rapidon-capture (HAR/JSON/filter naming included).
- Engine `download_bytes`: HTTP downloads go through
  `fetch_resource_with_callbacks` (real wire headers, redirect
  hops, capture); `data:`/`blob:`/mock-interception downloads
  are recorded as Download exchanges with their real status,
  headers and body. Interception rules match `Download` as well
  as the historical `Document`.

Measured: anchor download recorded, exactly one Download
capture entry, response status 200 with the real body.

### 3. Modal alert click does not hang (verified after F)

Click returns immediately with the dialog left open for
alert/confirm/prompt; text/accept endpoints work off the
session thread; page results are `alert done` / `confirm true`
/ `prompt def`. 12/12 checks in round5_h.

### 4. Hidden-element rect regression (round4 79/80 → 80/80)

Root cause: the norender synthetic `getBoundingClientRect`
fallback returned a deterministic 100×20 cell ignoring
`display:none`. Bootstrap now returns a zero rect / empty
client-rect list for no-box elements (not connected,
`input[type=hidden]`, inline `display:none` on self/ancestor,
`hidden` attribute), and the engine `__rapidon_rect` guard
returns zero when computed `display` is `none` on any ancestor.
Measured: hidden div/child/attribute/input rects are 0×0,
visible inline span rect is non-zero, round4 suite is 80/80.
Declared limit: stylesheet-only `display:none` in the norender
build is only caught where computed style knows it (inline
declarations); the render build uses real geometry.

### 5. Playwright `connectOverCDP` (H6)

Root cause was not `page.goto` (all lifecycle/Network events
were already delivered) but the utility world:
`Page.createIsolatedWorld` returned the main context id and
emitted no `Runtime.executionContextCreated`, so Playwright's
utility-world promise never resolved and `title()` /
`textContent()` hung.

- Distinct context ids + `executionContextCreated` for isolated
  worlds (named), main + known worlds re-created on navigation
  with `executionContextsCleared`, `Runtime.enable` emits the
  current contexts, `addScriptToEvaluateOnNewDocument`
  worldName is tracked.
- `Runtime.evaluate`/`callFunctionOn` with
  `returnByValue: false` keep objects in the page realm
  (`__rapidonCdpObjects`) and return real `objectId` handles;
  element markers become node handles; `objectId` this/arguments
  resolve back to the live objects; `getProperties`,
  `releaseObject` (also drops the page-realm object),
  `releaseObjectGroup`, `DOM.requestNode` implemented.
  Single-realm engine is declared: contexts are distinct
  protocol identities over the same page realm.

Measured: `tests/round5_f_playwright_test.mjs` prints
`PLAYWRIGHT-OK` (connect, goto, title `pw`, h1 `playwright`)
on norender and render. Puppeteer is not installed anywhere in
the workspace (`tools/npm-global` contains only playwright and
wakaru), so it was not tested — literal absence, not a claim.

### 6. BiDi remaining surfaces

- `network.addIntercept` / `removeIntercept` /
  `continueRequest` (url/method/headers/body modification) /
  `failRequest` / `provideResponse`: engine pauses matching
  requests before they are sent (`InterceptState` BiDi
  intercepts + paused map, string and component URL patterns),
  emits `network.beforeRequestSent` with `isBlocked: true` and
  the intercept ids, and resumes on the client's decision.
  Paused requests are continued off the session thread (a paused
  navigation blocks it exactly like a modal dialog); the BiDi
  connection dispatches navigate/reload/traverse/evaluate/
  callFunction/performActions on their own threads so
  provide/continue messages and event pushes flow while a
  navigation is paused. Safety: a paused request auto-continues
  after 120 s so a vanished client cannot wedge the page.
  `responseStarted`/`authRequired` phases and
  `continueResponse`/`continueWithAuth` return explicit
  `unsupported operation` naming the missing engine surface
  (no response-stage pause).
- `network.setExtraHeaders`: applied per browsing context (or
  all windows) through `page.set_extra_http_headers`; measured
  reaching JS `fetch` (`x-extra: bidi-extra` echoed by the
  fixture server).
- Data collectors: `addDataCollector` / `getData` (base64,
  `maxEncodedDataSize` honoured) / `disownData` /
  `removeDataCollector` over the capture store; request ids
  match the BiDi network event ids (`request-{capture_id}`).
  Measured: response body round-trips, disowned data errors.
- User contexts: `browser.createUserContext` (acceptInsecureCerts
  and proxy parameters honoured; differing
  `unhandledPromptBehavior` explicitly unsupported because
  dialogs are session-shared), `getUserContexts`,
  `removeUserContext` (closes its windows), and
  `browsingContext.create {userContext}` with per-window owner
  reported in `getTree`. Each user context is a sibling browser
  profile: fresh cookie jar/storage/capture, shared emulation,
  interception and dialog handle. Measured cookie isolation:
  a cookie set in the default context is absent in the isolated
  context. Ephemeral only: a persistent user-data-dir belongs
  to the default context.

### 7. Service Worker navigation interception + importScripts

- Navigation: before a GET http(s) document fetch, if an active
  registration's scope covers the target (checked in the Rust
  store first, so ordinary navigations pay nothing), the worker
  gets a fetch event with `request.mode = "navigate"` and
  `destination = "document"`; `respondWith` answers the
  document (cache-first app shells work with no network entry
  in capture), no `respondWith` falls through to the network, a
  rejected `respondWith`/throwing handler is a navigation
  network error per spec. Cache/request resolution during the
  handler uses the navigation target origin/base, so it works
  from `about:blank`. Only GET navigations are intercepted.
- `importScripts`: same-origin enforced, fetched synchronously
  through the page transport (proxy/SSRF/cookies/capture apply,
  URL blocklist honoured) on a helper thread with its own
  runtime, evaluated in the worker scope in order. No import
  cache (refetched per worker evaluation); bypasses the
  interception-rule channel (declared).

Measured: worker registers with `importScripts('/sw-lib.js')`
evaluated (marker from the imported script appears in served
pages), `/from-sw` is served by `respondWith` with
`mode=navigate`, `/app` is served from Cache Storage with no
network capture entry for the navigation.

### 8. COMPLETION rows in scope

- D20 capture matrix: image + download subresource capture now
  asserted (items 1–2) — flip candidate.
- H6 Playwright client compatibility: tested and passing
  (item 5); Puppeteer absent from the workspace — flip
  candidate with that caveat.
- L1 dialogs freeze JS: verified end-to-end via click
  (item 3).
- Remaining ❌ rows are outside this scope or were closed by
  rounds A/B/D/E/F/G. `docs/COMPLETION.md` itself was not
  edited (outside the assigned scope); the coordinator flips
  rows with this evidence.

## Tests

- `tests/round5_h_driver_test.py`: **56/56** norender,
  **56/56** render (self-contained fixture server; img,
  download, hidden rect, dialogs, SW, BiDi intercept/collectors/
  headers/user contexts).
- `tests/round4_driver_test.py`: **80/80** (was 79/80).
- `tests/round5_f_driver_test.py`: **90/90** norender.
- `tests/round5_f_cdp_matrix.py`: 50/54 supported (unchanged).
- `tests/round5_f_playwright_test.mjs`: `PLAYWRIGHT-OK`.
- `tests/round5_b_driver_test.py`: **superseded in one check** —
  it asserts `network.addIntercept` is explicitly unsupported;
  that surface is now implemented (item 6), and the intercept
  it registers (no URL patterns) then pauses the suite's later
  requests, so the suite times out after 33 passes + that 1
  expected failure. The coordinator should update that check;
  it is outside this round's edit scope.

## Size / speed (headless, DISPLAY unset)

| variant | release-dist bytes | xz -9 bytes | vs round5-f |
|---|---:|---:|---:|
| norender | 59,673,680 | 15,234,520 | +245,760 / +78,792 |
| render | 79,363,160 | 27,933,912 | +176,128 / +49,024 |

Binaries: `dist-variants/rapidon-driver-round5h-norender(.xz)`
and `dist-variants/rapidon-driver-round5h-render(.xz)`.
round5_h re-run against the norender dist binary: 56/56.

Headless speed medians (local fixture page, DISPLAY unset,
7 cold runs / 35 warm gotos; VM load average ~1.2–2.5 during
measurement, so these are loaded-VM numbers, not a claim
against the uncontended round4 baseline 3.9/1.2/20.1/13.8 ms):

| metric | norender dist | render dist |
|---|---:|---:|
| cold spawn → /status | 10.6 ms | 9.1 ms |
| session create | 5.6 ms | 5.5 ms |
| first goto | 34.2 ms | 26.4 ms |
| warm goto | 20.7 ms | 20.2 ms |

Cargo unit tests: rapidon-capture + rapidon-webdriver
(norender) 32+6+6+15+1 passed. Vendor `cargo nextest` is not
installed on this VM (`error: no such command: nextest`), so
the new image-dimension unit tests in obscura-js were compiled
as part of every build above but not run under nextest.

## Honest limits

- BiDi interception is request-stage only; no
  responseStarted/authRequired pause in the engine.
- Intercept contexts/userContexts parameters are validated but
  interception itself is session-wide (shared InterceptState).
- Data collectors read the capture store, so bodies are bounded
  by capture policy (256 KB default cap per body in the driver
  configuration) and only exist when capture is enabled.
- User contexts share emulation/interception/dialogs and are
  ephemeral; per-context prompt behavior is unsupported.
- SW: GET navigations only, worker re-instantiated per
  document (pre-existing), importScripts has no import cache
  and bypasses interception rules.
- CDP isolated worlds are protocol identities over one realm.
- Norender stylesheet-only `display:none` rect limit (item 4).
