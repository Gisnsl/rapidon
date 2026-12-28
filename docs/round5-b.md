# RAPIDON Round 5 — Agent B report (WebDriver/BiDi/SDK)

Scope: `crates/rapidon-webdriver/**`, `python/**`, `tests/**`.
No Android, no publishing, no vendor/engine/capture edits.
Priorities kept: headless (all tests run with DISPLAY unset),
fast open (no new dependencies; lazy JS init untouched; hooks
install after navigations only), small size (hand-rolled
WebSocket + SHA-1 on std, zero new crates), no mocks/fake values,
proxy without silent fallback (unchanged).

## What was closed

### WebDriver BiDi (real, `crates/rapidon-webdriver/src/bidi.rs`)

- `webSocketUrl: true` capability is honoured (was: session
  creation failure); response carries
  `ws://<host>/session/{id}/bidi`. Standalone `ws://<host>/bidi`
  supports `session.new`/`session.end`.
- Commands implemented and tested: `session.status/new/end/
  subscribe/unsubscribe` (module-level subscription expands;
  unknown events rejected with the supported list),
  `browsingContext.getTree/create/close/navigate/reload/
  traverseHistory/activate/captureScreenshot/print/setViewport/
  locateNodes` (css/xpath/innerText)`/handleUserPrompt`,
  `script.evaluate` (full remote-value serialization in-page:
  undefined/null/number incl. NaN/Infinity/-0/bigint/date/regexp/
  error/array/object/map/set/nodelist/htmlcollection/node with
  sharedId+handle/windowproxy; exceptions as
  `type:"exception"` with exceptionDetails),
  `script.callFunction` (local values incl. node/sharedReference
  arguments and `this`), `script.addPreloadScript/
  removePreloadScript/getRealms/disown`,
  `input.performActions/releaseActions/setFiles` (converted to the
  W3C Actions payload the engine executes),
  `storage.getCookies/setCookie/deleteCookies` (filters applied
  for real), `emulation.setGeolocationOverride/
  setTimezoneOverride/setLocaleOverride/setNetworkConditions/
  setMediaFeaturesOverride/setScreenOrientationOverride`,
  `permissions.setPermission` (origin checked),
  `browser.close/getClientWindows/setClientWindowState/
  getUserContexts/setDownloadBehavior` (denied really blocks
  downloads; destinationFolder really moves them).
- Events (subscribe + push over the socket):
  `browsingContext.contextCreated/contextDestroyed/
  navigationStarted/navigationCommitted/domContentLoaded/load/
  fragmentNavigated/historyUpdated/navigationFailed/
  userPromptOpened/userPromptClosed/downloadWillBegin/downloadEnd`,
  `log.entryAdded` (console.* + window error + unhandledrejection
  via injected hook), `script.realmCreated/realmDestroyed`,
  `network.beforeRequestSent/responseStarted/responseCompleted/
  fetchError` (from the real capture store).
- Explicit `unsupported operation` with the missing engine surface
  named: `network.addIntercept/continue*/failRequest/
  provideResponse` (pause-and-continue), data collectors,
  `network.setExtraHeaders` (measured: does not reach JS fetch,
  docs/CDP.md), `network.setCacheBehavior`,
  `browser.createUserContext/removeUserContext` (per-context
  profile), `browsingContext.setBypassCSP`, screencast,
  screenshot clip/non-png/non-viewport, `ignoreCache` reload,
  `promptUnload`, accessibility/context locators, startNodes,
  sandboxed realms/preload, channel values, includeShadowTree,
  emulation user-agent/scripting/touch/viewport-meta/forced-colors/
  scrollbar/text-layout/screen-settings overrides, bluetooth/
  webExtension/speculation/userAgentClientHints/cdp modules.
  Unknown methods: `unknown command`.

Declared BiDi limits: events are detected by 150 ms polling of the
session plus records made by driver commands (timestamps for
page-initiated changes are detection times); console-log capture is on
by default via a hook injected after driver navigations
(entries from script-initiated documents before the next driver
command may be missed); preload scripts
run after driver-initiated navigations, not before page scripts on
script-initiated navigations; child frames are not separate BiDi
contexts (`children: []`); network event timings/body sizes are
0/absent where the engine does not expose them (never invented);
`browsingContext.navigate` wait readiness is bounded by the
session page-load strategy.

### Virtual authenticator (real, `crates/rapidon-webdriver/src/webauthn.rs`)

Measured engine facts: `PublicKeyCredential` undefined,
`crypto.subtle.generateKey` rejects ECDSA, SHA-256 digest and
BigInt work. Implementation: driver owns the authenticator/
credential store (all W3C endpoints are real state:
add/remove authenticator, add/get/remove/remove-all credentials,
set user verified; PKCS#8 EC keys validated structurally) and
injects a page polyfill after driver navigations (and on
authenticator registration). The polyfill implements
`navigator.credentials.create/get` with real P-256 ECDSA
(pure-JS BigInt), real clientDataJSON/authenticatorData/COSE key/
CBOR attestationObject (`fmt:"none"`), rpId suffix checks,
excludeCredentials, resident-key and user-verification rules,
signCount increment persisted in the driver store. Assertion
signatures are verified cryptographically in the test suite
(pure-Python P-256 verify).
Limits: ES256 only, attestation `none` only, polyfill present
only in driver-navigated documents (not cross-origin child
frames, not documents reached purely by page script before the
next driver command), transports recorded but the authenticator
is always the injected one. The polyfill talks to the driver over
a CORS-enabled bridge route (`POST /session/{id}/rapidon/
webauthn/bridge`, the only CORS route; session id is the
capability, driver binds loopback by default).

### Remaining Selenium/W3C classic endpoints

Compared against Selenium Python 4.55's `remote_commands` table.
Added: `GET se/log/types`, `POST se/log` (browser log, same hook
as BiDi), `POST se/event` (recorded), `GET element/{id}/
computedlabel|computedrole` (accName/HTML-AAM subsets over real
DOM), `GET|POST network_connection` (bitmask mapped to offline
state), `GET|POST orientation` (viewport swap), `GET contexts`,
`GET|POST context` (window handles), legacy `POST execute_async`,
full WebAuthn set (above). FedCM (`fedcm/*`) returns explicit
`unsupported operation` (no IdentityCredential in engine).
Every other entry in Selenium's table was already implemented.

### Modal-dialog driver wiring (engine round 5 integration)

The engine now freezes page JS in `alert`/`confirm`/`prompt`
(agent A). Driver side: alert endpoints are served off the
session thread through the shared `DialogHandle` (queueing them
behind the triggering command deadlocks); click-like commands
that open a dialog return success with the dialog left open,
script execution returns `unexpected alert open`, other commands
while a dialog is open fail immediately with
`unexpected alert open` instead of hanging; BiDi
`userPromptOpened/Closed` are recorded from whichever path sees
the dialog first (command early-return, BiDi poll, or page
timer), and BiDi event draining works while a dialog is open.
`userPromptHandler` capability is honoured (mapped onto the
modal-dialog behaviour).

### Python SDK 0.4.0

- `rapidon.BiDiClient` (stdlib WebSocket): subscribe/events/
  wait_for_event, script_evaluate/call_function, preload, tree,
  locate_nodes, raw command; `rapidon.launch(bidi=True)` +
  `browser.bidi()` (webSocketUrl verified like locale/timezone).
- Virtual authenticator + round-4/5 surface on Page/Browser:
  emulation, interception (mock/block/rules/log), permissions,
  clipboard, storage, downloads, get_log, orientation, contexts,
  element aria_label/aria_role.
- Async API completed to the full Page/Element/Browser surface
  (windows/frames/alerts/actions/print/cookies/timeouts/HAR/
  capture waits/emulation/interception/storage/downloads/logs/
  WebAuthn/BiDi).
- Exceptions: `BiDiException`, `NoSuchAuthenticatorException`.
- Examples: `bidi_example.py`, `webauthn_example.py`,
  `async_example.py` (all run against driver+testserver).

## Tests (measured, 2026-12-26, DISPLAY/WAYLAND_DISPLAY unset)

- `tests/round5_b_driver_test.py`: **58/58 checks** (BiDi
  commands/events/remote values, classic endpoints, modal
  dialogs, WebAuthn incl. pure-Python P-256 signature verify).
- `tests/selenium_remote_test.py` (Selenium 4.55 Remote):
  **41/41 steps** (38 round-4 + get_log/aria, virtual
  authenticator, BiDi session).
- Python SDK suite: **82 tests, OK, 1 skipped** (77 previous +
  5 new round-5 cases).
- `tests/round4_driver_test.py` regression: **80/80** (3
  expectations updated to round-5 reality: request bodies
  captured, partitioned cookies supported, virtual
  authenticator real).
- `cargo test -p rapidon-webdriver`: **15/15**.
- Examples `bidi_example.py`, `webauthn_example.py`,
  `async_example.py`: all run against driver+testserver.
- Speed sanity (loaded VM, parallel agents building): session
  create median 1.1 ms, first goto median 16.4 ms — no
  regression from hook injection.
- Size: zero new crates; release driver 119,041,000 B (render),
  release-dist norender 59,046,992 B at 15:30 UTC (agent A
  build, before final dialog wiring; final packaging is theirs).

## Waiting on engine surface (agent A) — precise asks

1. **Console/error log + preload before page scripts**: a native
   preload/console callback in the engine (like CDP
   `Page.addScriptToEvaluateOnNewDocument` / `Runtime.consoleAPICalled`)
   would remove the injection-after-navigation limit for BiDi log,
   preload scripts and the WebAuthn polyfill, and cover
   script-initiated navigations and child frames.
2. **WebAuthn native**: `PublicKeyCredential` +
   `navigator.credentials` in the engine (or ECDSA in
   `crypto.subtle.generateKey`) would let the virtual
   authenticator drop the polyfill/bridge.
3. **Network interception pause/continue + request bodies +
   extra headers reaching fetch**: needed for BiDi
   `network.addIntercept/continueRequest/provideResponse`,
   data collectors, `setExtraHeaders`, and complete network
   event timings/body sizes.
4. **Per-context profiles** (cookie jar/storage partition):
   needed for BiDi user contexts and partitioned storage.
5. **Isolated worlds**: sandboxed realms/preload scripts.
6. **FedCM / IdentityCredential**: `fedcm/*` endpoints.
7. **Child-frame browsing contexts + accessibility tree**:
   BiDi getTree children, context/accessibility locators.
8. **CSP bypass, screencast, cache behavior, DPR, screenshot
   clip**: respective BiDi commands.

## Files changed

- `crates/rapidon-webdriver/src/bidi.rs` (new),
  `crates/rapidon-webdriver/src/webauthn.rs` (new),
  `crates/rapidon-webdriver/src/main.rs`
- `python/rapidon/bidi.py` (new), `browser.py`, `async_api.py`,
  `exceptions.py`, `__init__.py`, `python/pyproject.toml`,
  `python/README.md`,
  `python/examples/{bidi,webauthn,async}_example.py` (new)
- `tests/round5_b_driver_test.py` (new),
  `tests/selenium_remote_test.py`, `tests/round4_driver_test.py`
  (round-5 expectation updates),
  `python/tests/test_round5_sdk.py` (new)
- `docs/round5-b.md` (this file)

Note: engine round 5 (agent A) meanwhile landed request-body
capture and partitioned cookies, so asks 3/4 below are partly
closed engine-side; BiDi network interception pause/continue
and per-context profiles remain the open parts.

## Round 7 (task 11) — closing the unsupported-operation list

Measured first (2026-12-27, driver built from the round-6 tree;
the list in the task prompt was stale): the whole priority
family already worked — `network.addIntercept` with
pause/continue in all three phases (`continueRequest`,
`continueResponse`, `continueWithAuth`, `failRequest`,
`provideResponse`, including subresource pauses from round 6),
`network.setExtraHeaders` reaching JS `fetch` (echoed header
verified), `network.setCacheBehavior`,
`browser.createUserContext`/`removeUserContext`, and
`browsingContext.setBypassCSP`. What still returned
`unsupported operation` at measurement time: screenshot clip /
non-png / non-viewport origin, `includeShadowTree` open+all,
`ignoreCache` reload, `promptUnload`, accessibility/context
locators, `startNodes`, sandboxed realms/preload, channel
values, print `shrinkToFit: false`, DPR != 1, geolocation
error override, emulation user-agent/scripting/touch/
viewport-meta/forced-colors/scrollbar/text-layout/
screen-settings, screencast jpeg/quality/resize, partitioned
storage, per-origin permissions, and the
bluetooth/webExtension/speculation/userAgentClientHints/cdp
modules. `maxDomDepth` was silently ignored (now honoured).

Implemented in round 7 (`tests/round7_bidi_test.py`, one check
per command; measured 52/52 on the release-dist render build,
with round5_b 67/67 and round6_b 32/32 unregressed on the
same binary):

- `browsingContext.captureScreenshot` clip `box` and `element`
  (real pixel crop of the viewport raster; element clip works
  below the fold) and `origin: "document"` (full-document
  stitch by scrolling, scroll restored; fixed-position
  elements repeat per tile — declared). Document-region
  stitching caps at 16384px per side / 64Mpx, explicit
  `invalid argument` beyond that. The driver PNG codec is
  hand-rolled over the already-linked `flate2` (8-bit
  gray/RGB/RGBA/gray+alpha/palette, non-interlaced).
- `includeShadowTree: "open"` + `maxDomDepth` in
  `serializationOptions` (children + attributes + open
  `shadowRoot`), for `script.evaluate`/`callFunction` and
  `locateNodes`. Without `serializationOptions` nodes keep
  the legacy shallow shape; with options, spec defaults apply
  (`maxDomDepth` absent/null = unlimited expansion).
- `browsingContext.locateNodes`: `startNodes` scoping,
  `accessibility` locator (same declared accName/HTML-AAM
  subset as classic computedlabel/computedrole), `innerText`
  `ignoreCase`, real `childNodeCount`, invalid CSS/XPath ->
  `invalid selector`.
- Script channel values (`script.addPreloadScript` /
  `callFunction` arguments) with `script.message` events:
  `sendMessage` queues the serialized value on the document,
  the serve loop drains it while subscribed. A message sent
  in a document that navigates away before the next poll is
  lost with that document (declared, never invented).
- `browsingContext.reload` `ignoreCache: true`: enables the
  real cache-bypass surface for that reload only and restores
  the previous cache behavior afterwards.
- `emulation.setTouchOverride`: `maxTouchPoints` through the
  engine touch surface (same one CDP
  `Emulation.setTouchEmulationEnabled` uses); `null` clears.
- Screencast `resize`: frames really resampled (nearest
  neighbour) to the requested size.
- `browsingContext.print` `shrinkToFit` (both values): the
  engine PDF exporter already honoured it via
  `parse_print_options`; BiDi was wrongly rejecting `false`.

Still `unsupported operation`, each naming its missing
surface (BiDi is therefore **not** claimed 100%):

| Command / option | Missing surface |
|---|---|
| `includeShadowTree: "all"` | closed shadow-root registry in the engine (closed roots are unreachable from page JS) |
| screenshot/screencast jpeg/webp, screencast `quality` | jpeg/webp encoder (rasterizer and driver produce png only) |
| `browsingContext.close` `promptUnload` | beforeunload dispatch + prompt surface in the engine |
| `browsingContext.setViewport` DPR != 1 | DPR surface (viewport/layout/raster scale fixed at DPR 1) |
| sandboxed realms / preload `sandbox` | isolated worlds (single JS realm per context) |
| `browsingContext.locateNodes` context locator | child-frame browsing contexts in the driver |
| `emulation.setGeolocationOverride` `error` | position-error state in the engine (`set_geolocation` takes coordinates or none) |
| `emulation.setUserAgentOverride` | mutable UA surface (UA fixed in the browser context at creation; set at session creation) |
| `emulation.setScriptingEnabled` | scripting toggle (no script-execution gate in the engine) |
| `emulation.setViewportMetaOverride` | meta-viewport surface (layout viewport from `setViewport`) |
| `emulation.setForcedColorsModeThemeOverride` | forced-colors media feature in the CSS engine |
| `emulation.setScrollbarTypeOverride` | scrollbar-type surface in the rasterizer |
| `emulation.setTextLayoutModeOverride` | text-layout-mode surface in the layout engine |
| `emulation.setScreenSettingsOverride` | screen-settings surface (screen size fixed at session creation) |
| `storage.*` `partition` | per-partition cookie surface in the driver (user contexts isolate jars but are not addressable as partitions) |
| `permissions.setPermission` other origin | origin dimension in the engine permission map (keyed by name only) |
| `network.continueWithAuth` non-password credentials | non-password auth credential surface |
| `bluetooth.*` | Web Bluetooth surface (`navigator.bluetooth` does not exist) |
| `webExtension.*` | extension install/runtime surface |
| `speculation.*` | prerender/prefetch surface |
| `userAgentClientHints.*` | mid-session client-hints override (identity fixed at session creation) |
| `cdp.*` (BiDi module) | bridge from the BiDi connection to the driver's CDP session machinery (CDP itself works on its own endpoint) |

Files changed in round 7: `crates/rapidon-webdriver/src/bidi.rs`
(main work), `crates/rapidon-webdriver/src/main.rs` (shared
file, narrow: `Op::BiDiReload.ignore_cache`,
`Op::BiDiSetTouchOverride`, removal of the now-unused
`Op::BiDiLocateNodes`), `crates/rapidon-engine/src/lib.rs`
(shared file, one word: `validate_css_selector` made `pub`
so BiDi locateNodes shares the classic invalid-selector
check), `tests/round7_bidi_test.py` (new),
`docs/round5-b.md` (this section).

## Round 100% (worker C1/D1/B4) — unsupported list, second pass

B4 first, because it unblocked measurement: the ~407 (484 in
the raw XML) BiDi `SyntaxError`s were not JS language gaps in
the bootstrap. The driver wrapped the `script.evaluate`
expression in parentheses, so whole scripts WPT sends —
`const controller = new AbortController(); …` (180),
`throw …` (70), multi-statement scripts (~140), blocks —
failed to parse. `script.evaluate` now evaluates the script
as a script (completion value returned, `let`/`const` scoped
to the evaluation, syntax errors as exception results), and
`script.callFunction`/preload declarations are parsed inside
a try so an invalid declaration is an exception result, not
an unknown error. No vendor/bootstrap code was touched: no
language gap was proven.

Implemented from the round-7 unsupported table
(`tests/round100_c1_test.py`, 47/47 on the release-dist
render build; selenium_remote 41/41 on the same binary):

- Screenshot/screencast `image/jpeg` + `quality`: hand-rolled
  baseline JPEG encoder in the driver (Annex K tables, 4:4:4,
  libjpeg quality scaling); unknown format types fall back to
  PNG as the spec requires. Screencast returns `{screencast,
  path}` and writes a real Motion-JPEG AVI on stop; explicit
  `video/*` containers stay unsupported (no AVI relabelled as
  WebM), and playing the AVI inside `<video>` is unverified.
- `storage.*` partitions: context and storageKey
  (userContext / sourceOrigin) address the right user-context
  cookie jar with a real `partitionKey`; `setCookie` inserts
  directly into the jar. Declared limit: jars are not
  sub-partitioned by source origin (no CHIPS origin keying).
- Layered emulation overrides (global < userContext <
  context, resetting a layer falls back to the next):
  `emulation.setUserAgentOverride` (wire header + navigator),
  `userAgentClientHints.setClientHintsOverride`
  (navigator.userAgentData + Sec-CH-UA* headers),
  `emulation.setScreenSettingsOverride`, and
  `emulation.setGeolocationOverride` `error`
  (positionUnavailable, code 2; coordinates themselves stay
  session-wide, declared).
- `permissions.setPermission` by origin and userContext.

Still unsupported, each with named reason + measured evidence
in the exclusion table in `docs/COMPLETION_100.md`: bluetooth
(no Web Bluetooth surface at all), per-user-context
unhandledPromptBehavior (session-shared dialog architecture,
colliding with the A2 dialog redesign), sandboxed realms,
scrollbar/scripting/viewport-meta/text-layout/forced-colors
overrides, DPR != 1, includeShadowTree "all", context
locator, promptUnload, webExtension, speculation, cdp module,
screencast video containers. FedCM (D1) likewise: no
IdentityCredential surface in the engine (probed), the eight
commands stay explicit unsupported, and
`navigator.credentials.get({identity})` now rejects
NotSupportedError instead of silently resolving null.
