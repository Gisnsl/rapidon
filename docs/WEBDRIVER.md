# rapidon-driver — W3C WebDriver endpoint table

`rapidon-driver` is RAPIDON's own WebDriver server over
`rapidon-engine` (which wraps the vendored, patched Obscura
engine). No Selenium, no ChromeDriver, no external Chromium, no
Node. The same process also serves WebDriver BiDi and RAPIDON's
own CDP endpoint over the same sessions (see `docs/CDP.md`).

```bash
rapidon-driver --port 4444                      # loopback by default
rapidon-driver --port 4444 --allow-private-network   # local testing
rapidon-driver --port 4444 --allow-file-access       # file:// only
rapidon-driver --port 4444 --proxy socks5://127.0.0.1:1080
rapidon-driver --port 4444 --auth-token "$RAPIDON_DRIVER_TOKEN"
# env alternative: RAPIDON_DRIVER_TOKEN=... rapidon-driver --port 4444
```

Sessions: **multiple concurrent sessions** (max **64**; 50
concurrent created/used/deleted in the round-5f test), each on a
dedicated thread with an isolated cookie jar/storage/capture
store, bounded command queue (`sync_channel(64)`, explicit
backpressure error) and graceful SIGINT/SIGTERM shutdown (sessions
deleted, persistent profiles saved, exit 0). Each session has
**multiple windows**: `POST window/new`, switch/close by handle,
and pages opened by `window.open` (real WindowProxy:
closed/focus/close/location/postMessage/opener/name reuse) or
`target=_blank` clicks become real windows in the same session
(shared cookie jar). Closing the current window leaves no current
window until the client switches (`no such window` meanwhile);
closing the last window ends the session.

Auth (round 5f I2): with `--auth-token`/`RAPIDON_DRIVER_TOKEN`,
everything except `GET /status` requires
`Authorization: Bearer …` (or `X-Rapidon-Token`, or `?token=` for
WebSocket clients), constant-time compared, `401` otherwise.
Non-loopback bind without a token warns loudly at startup.

Capabilities honesty: the response always says
`browserName: "rapidon"`, `rapidon:engine: "obscura"`, and echoes
`rapidon:cdpUrl`. `browserName: "chrome"`/`"chromium"` are
accepted as routing aliases so stock Selenium Remote
(ChromeOptions) can connect, but the driver never claims to be
Chrome. Honoured capabilities include:

- `pageLoadStrategy`: `normal` (load), `eager`
  (DOMContentLoaded, no settle tail), `none` (real commit-point
  return; the script/subresource phase is deferred to the next
  observing command's settle). Measured against a 2 s parser
  script: none < 1.2 s with title committed, eager ≥ 1.8 s.
- `acceptInsecureCerts`: honoured per session (also
  `rapidon:options.acceptInsecureCerts` /
  `--ignore-certificate-errors`), echoed truthfully; default is
  TLS verification on, self-signed rejected.
- `webSocketUrl: true` (BiDi): response carries
  `ws://<host>/session/{id}` (W3C shape, session id last);
  BiDi-only `ws://<host>/session` supports
  `session.new`/`session.end`. Legacy `/session/{id}/bidi` and
  `/bidi` routes stay accepted.
- `rapidon:options`: `userDataDir` (persistent cookies +
  localStorage across session delete/driver restart/SIGTERM;
  directory created owner-only 0700; `--user-data-dir=` Chrome arg
  also accepted), `platform` (`windows`/`macos`/`linux`/`android`),
  `browserVersion` (Chrome major profile; also accepted as the W3C
  capability), `screen {width,height}`, `viewport`, `userAgent`,
  `proxy`, `locale`, `timezone`, `captureNetwork`,
  `allowPrivateNetwork` (only honoured when the operator started
  the driver with `--allow-private-network`), `allowFileAccess`
  (below), `headless`. The effective `allowPrivateNetwork` and
  `allowFileAccess` are echoed in `rapidon:options`.
  Identity is consistent across UA, `navigator.platform`,
  `userAgentData` brands/platform, `screen.*` and wire
  `sec-ch-ua*` headers (navigation, subresource, fetch, XHR).
- `unhandledPromptBehavior` / `userPromptHandler`: string form
  mapped onto the modal-dialog behaviour (below); the object
  form (`{alert, confirm, prompt, beforeUnload, default}`) is
  echoed exactly as sent and each prompt type uses its own
  handler. Prompts are tab-modal: alert commands from another
  window report `no such alert` while it stays open in its
  own window.
- `goog:chromeOptions` args `--user-agent=`, `--window-size=`,
  `--user-data-dir=`, `--ignore-certificate-errors`,
  `--host-resolver-rules=` are honoured (also
  `rapidon:options.hostResolverRules`): Chrome-style
  `MAP <pattern> <ip|hostname|~NOTFOUND>` / `EXCLUDE <pattern>`
  entries, first matching MAP wins, per session across the
  reqwest, timed and stealth transports. Mapped addresses still
  pass the SSRF deny-set, so mapping a name to loopback needs
  `--allow-private-network`. A replacement carrying a port is
  skipped (the resolver layer cannot rewrite the URL port).
  The operator environment `RAPIDON_HOST_RESOLVER_RULES` /
  `OBSCURA_HOST_RESOLVER_RULES` is the process-wide fallback.
  other args are echoed back in `rapidon:ignoredChromeArgs`.
  Nothing else is silently dropped either (round 7): a non-empty
  `extensions` and every other unhonoured option is named in
  `rapidon:ignoredChromeOptions`; `prefs`
  `download.default_directory` is honoured for real (downloads land
  there) and unhonoured prefs keys are named as `prefs.<key>`.
  Empty `extensions: []` (stock Selenium) is not noise-listed.
- Selenium CDP discovery (round 7): `se:cdp` (WebSocket URL of the
  session's CDP endpoint) is always advertised together with
  `se:cdpVersion` (a DevTools major Selenium 4.55 ships bindings
  for) — never `se:cdp` alone. `POST /session/{id}/goog/cdp/execute`
  with `{cmd, params}` routes to that same session/page and returns
  `{"value": …}`; an unknown command is an explicit error carrying
  CDP code `-32601`. So Selenium's `driver.execute_cdp_cmd(...)`
  works, not just raw CDP.

Unknown browser names, proxy types other than manual/direct, and
invalid profile values fail session creation instead of being
silently ignored. A proxy that is invalid fails session creation;
a dead proxy fails navigation (origin hit count stays 0 in the
proof test). **No silent direct fallback, ever.** Proxy
credentials are redacted in the capabilities echo and in
launch/validation errors.

## Supported endpoints (all verified by tests, see README)

| Endpoint | Notes |
|---|---|
| `GET /status` | W3C readiness (`ready` false only at the 64-session maximum; one running session is still ready), version, session count, `maxSessions`, `authRequired` (public even with auth token) |
| `POST /session`, `DELETE /session/{id}` | alwaysMatch/firstMatch, legacy desiredCapabilities; stale id → `invalid session id`, driver stays ready |
| `POST/GET /session/{id}/url` | pageLoadStrategy normal/eager/none (above) |
| `GET title`, `GET source`, `GET screenshot` | title/url are the top-level context; source is the current frame's document; screenshot needs render build |
| `POST back/forward/refresh` | |
| `POST element`, `POST elements` | css selector, xpath, id, name, class name, tag name, link text, partial link text; implicit wait polls for real; full CSS selector validator — exotic invalid CSS (`div:bogus-pseudo`, `li:nth-child(2x+1)`, `a[href!=x]`, `:not()`) returns W3C `invalid selector` |
| `POST element/{eid}/element(s)` | scoped search |
| `POST shadow/{sid}/element(s)` | search inside an open shadow root |
| `GET element/active` | current frame's active element |
| `POST element/{eid}/click/value/clear` | click checks displayed/enabled; value = typing with real key events + special keys, or file upload for `input[type=file]` (path(s), `\n`-separated for `multiple`) |
| `POST element/{eid}/submit` | submits the element's form (itself if a `<form>`, else form owner / nearest `<form>` ancestor): one cancelable `submit` event, `preventDefault()` vetoes, otherwise real submission; no form → `no such element` |
| `GET element/{eid}/text/attribute/{n}/property/{n}/displayed/enabled/selected/name/rect/css/{p}` | attribute uses Selenium-atom semantics for value/boolean/href/src; inline-element rect is non-zero, hidden stays honestly zero |
| `GET element/{eid}/computedlabel`, `computedrole` | accName/HTML-AAM subsets over real DOM |
| `GET element/{eid}/screenshot` | region raster of the element box (render build) |
| `GET element/{eid}/shadow` | open shadow root reference; closed/absent → `no such shadow root` |
| `POST execute/sync`, `POST execute/async` (+ legacy `execute_async`) | run in the current frame; W3C serialization in the driver (element/shadow/window/frame references, collections, own `toJSON`, cyclic → javascript error, detached/stale named errors); a returned promise is awaited within the script timeout and top-level `await` works; async callback + script timeout; dialog-opening script → `unexpected alert open` |
| `GET/POST/DELETE cookie`, `GET/DELETE cookie/{name}` | scoped to current page URL; delete-all removes the cookies visible to the current page; partitioned cookies supported |
| `GET/POST timeouts` | implicit/pageLoad/script, null allowed for pageLoad/script |
| `GET window`, `GET window/handles`, `POST window` (switch), `POST window/new` (tab/window), `DELETE window` (close current, returns remaining handles) | |
| `GET/POST window/rect`, `POST window/maximize/minimize/fullscreen` | real headless window state: maximize fills the available screen area, fullscreen fills the whole screen and flips `document.fullscreenElement` + `window.fullScreen`, minimize hides the document (`document.hidden`), set-rect restores normal (100px minimum size); the rect is exactly the W3C shape and the document observes it as `screenX/screenY/outerWidth/outerHeight`. No OS window is faked |
| `POST frame` (null/index/name/id/element), `POST frame/parent` | nested frames; evaluation happens in the frame's own realm, so cross-origin child frames work |
| `GET alert/text`, `POST alert/accept/dismiss/text` | modal dialogs freeze page JS (below) |
| `POST actions`, `DELETE actions` | pointer (move/down/up/cancel, buttons, hover enter/leave, HTML5 drag-and-drop, click/context/double/aux), key (down/up, modifiers, editing defaults, Tab traversal), wheel scroll, pause, touch (real `touchstart/move/end/cancel` + pointer events, `maxTouchPoints > 0`); state persists until release. Driver-dispatched events are `isTrusted` via the engine input layer, exactly once; page `dispatchEvent` stays false |
| `POST print` | PDF (render build): orientation/scale/background/page/margin/pageRanges, header/footer templates (`{pageNumber} {totalPages} {date} {title} {url}` drawn as real PDF text), `shrinkToFit:false` prints at CSS scale and clips; norender → honest `unsupported operation` |
| `POST file` | Selenium LocalFileDetector upload (base64 zip → driver-host path; traversal names rejected, private temp dirs) |
| `GET se/log/types`, `POST se/log`, `POST se/event` | browser log (console + window errors), recorded events |
| `POST goog/cdp/execute` | Selenium `execute_cdp_cmd` wire form `{cmd, params}` → `{"value": …}` on the same session's CDP; unknown command → explicit error with `-32601` (round 7) |
| `GET/POST network_connection`, `GET/POST orientation`, `GET contexts`, `GET/POST context` | bitmask ↔ offline state; viewport swap; window handles |
| `webauthn/authenticator…` (full set) | virtual authenticator: add/remove authenticator (strict protocol `ctap1/u2f`/`ctap2`/`ctap2_1` + transport validation), add/get/remove/remove-all credentials (incl. `largeBlob`, nullable `signCount`), set user verified; real P-256 ECDSA assertions (ES256, attestation `none`) |
| `fedcm/*` | **permanent limitation** — explicit `unsupported operation`, see below |
| `GET rapidon/network/requests`, `GET rapidon/network/responses`, `GET rapidon/network/har`, `DELETE rapidon/network` | RAPIDON extension; in-engine capture (complete wire headers, request bodies, redirect chains, timing split, initiator, WebSocket events), HAR 1.2 |
| `GET rapidon/fingerprint` | identity self-check: JS identity + last captured request headers + `consistent` + named `mismatches`; local only |
| emulation / interception / permissions / clipboard / storage / downloads / geolocation / media / network-conditions extensions | `rapidon/*` routes used by the Python SDK: locale/timezone applied for real, clipboard session store (driver↔page), interception block/mock/modifyHeaders/modifyBody/modifyRequest/redirect/delay with log, downloads as real files in private dirs |

Errors use the W3C shape `{"value":{"error","message","stacktrace"}}`
with spec status codes (no such element/frame/window/alert/cookie/
shadow root 404, stale element reference 404, invalid session id
404, invalid argument 400, invalid selector 400, element not
interactable 400, invalid element state 400, javascript error 500,
script timeout 500, session not created 500, unknown command 404,
unsupported operation 500, move target out of bounds 500,
unexpected alert open 500). Auth failures are `401`.

## WebDriver BiDi

Real, `crates/rapidon-webdriver/src/bidi.rs`: `session.status/
new/end/subscribe/unsubscribe`, `browsingContext.*` (getTree/
create/close/navigate/reload/traverseHistory/activate/
captureScreenshot/print/setViewport/locateNodes/handleUserPrompt),
`script.evaluate/callFunction/addPreloadScript/removePreloadScript/
getRealms/disown` (full remote-value serialization),
`input.performActions/releaseActions/setFiles`,
`storage.getCookies/setCookie/deleteCookies`,
`emulation.set*Override`, `permissions.setPermission`,
`browser.close/getClientWindows/setClientWindowState/
getUserContexts/setDownloadBehavior`, and pushed events
(browsingContext lifecycle, `log.entryAdded`, script realms,
network beforeRequestSent/responseStarted/responseCompleted/
fetchError, user prompts, downloads). Round 7 closed most of the
old unsupported list: network intercept pause/continue in all
phases (`addIntercept/continueRequest/continueResponse/
continueWithAuth/failRequest/provideResponse`),
`network.setExtraHeaders` (reaches JS `fetch`),
`network.setCacheBehavior`, `browser.createUserContext/
removeUserContext`, `browsingContext.setBypassCSP`, screenshot
clip (box/element) + `origin: "document"`, `includeShadowTree:
"open"` + `maxDomDepth`, locateNodes `startNodes`/accessibility/
innerText, script channel values + `script.message`, reload
`ignoreCache`, `emulation.setTouchOverride`, screencast resize,
print `shrinkToFit` both values — one check per command in
`tests/round7_bidi_test.py` (52/52 on the final render binary).
What still returns explicit `unsupported operation`, each naming
its missing engine surface, is listed in `docs/round5-b.md`
(round-7 table): `includeShadowTree: "all"`, jpeg/webp
screenshot/screencast, `promptUnload`, DPR != 1, sandboxed
realms, context locator, several emulation overrides
(user-agent/scripting/viewport-meta/forced-colors/scrollbar/
text-layout/screen-settings/geolocation-error), storage
partition, per-origin permissions, and the
bluetooth/webExtension/speculation/userAgentClientHints/cdp
BiDi modules. BiDi is therefore **not** claimed 100%.
Declared limits:
events are detected by 150 ms polling + driver-command records;
console-log hook and preload scripts install after driver
navigations; child frames are not separate BiDi contexts.

## Not supported (explicit errors, never faked)

- Closed shadow roots (not exposed, like a browser)
- Screenshot / element screenshot / print in the no-render build
  (`unsupported operation`; everything else works)
- FedCM (permanent limitation, below); BiDi items above; CDP limits
  in `docs/CDP.md`

### FedCM — permanent limitation (declared, not a pending feature)

RAPIDON does **not** support Federated Credential Management
(FedCM), and this is a declared permanent limitation, not a gap
awaiting a quick patch. Reason: FedCM is not a driver-side protocol
trick — it needs a real identity-provider flow in the engine
(`IdentityCredential`, `navigator.credentials.get({identity: …})`,
the IdP accounts/assertion endpoints, and a user-consent dialog).
The vendored Obscura engine has no FedCM/`IdentityCredential`
surface at all (`typeof IdentityCredential === "undefined"` in
pages), and RAPIDON does not fake identity-provider dialogs,
account lists, or consent. Implementing it means building the
whole credential-management stack in the engine first; until that
exists, claiming support would be false, so none is claimed:

- The `fedcm:extensionEnabled` capability is **not** advertised.
- All eight FedCM WebDriver commands —
  `POST fedcm/canceldialog`, `POST fedcm/selectaccount`,
  `POST fedcm/clickdialogbutton`, `GET fedcm/accountlist`,
  `GET fedcm/gettitle`, `GET fedcm/getdialogtype`,
  `POST fedcm/setdelayenabled`, `POST fedcm/resetcooldown` —
  return HTTP 500, error `unsupported operation`, message
  `FedCM (fedcm/<command>) is not supported: the engine has no
  FedCM/IdentityCredential implementation, and RAPIDON does not
  fake identity-provider dialogs`. The behaviour is identical on
  every call and leaves the session usable.
- Regression test: `python/tests/test_fedcm_unsupported.py` proves
  all eight commands, the unadvertised capability, the absent page
  API, and session survival against a real driver.
- In pages, `navigator.credentials.get({identity: …})` rejects
  with `NotSupportedError` (round 100% D1; it previously resolved
  `null` silently, which hid the missing surface).

## Declared limits

- **Dialogs freeze JS.** `alert`/`confirm`/`prompt` block the page
  thread like a real modal dialog; alert endpoints are served off
  the session thread through the shared dialog handle.
  Click-like commands that open a dialog return success with the
  dialog left open; script execution and other commands while a
  dialog is open fail immediately with `unexpected alert open`
  instead of hanging. With `accept`/`dismiss` (no notify) the
  dialog is auto-handled and the alert endpoints report
  `no such alert`, per spec. CDP `Page.javascriptDialogOpening/
  Closed` + `Page.handleJavaScriptDialog` work over the same
  handle.
- Element handles are live DOM references registered in the frame
  they were found in; after navigation they are genuinely stale,
  and using a handle while another frame is current is stale too.
- Click is DOM-level (`el.click()`). Actions dispatch real
  pointer/mouse/key/wheel/touch events with hit testing at
  coordinates — the same layer the engine's CDP Input domain works
  at; there is no OS-level input. Clipboard shortcuts (Ctrl+C/V)
  dispatch key events; the clipboard itself is a session store
  shared driver↔page, not the OS clipboard.
- Capture records complete wire headers and request bodies,
  redirect chains (`redirectChain`/`redirectFrom`/`httpVersion`),
  measured blocked/wait/receive/total timings and initiators.
  dns/connect/ssl/send stay `null` (HAR `-1`) because reqwest does
  not expose those phases — never invented. Downloads are recorded
  as Download capture entries as well as in `downloads()` (round 5h).
- Print header/footer text is Helvetica/WinAnsi: non-ASCII
  template characters render as `?`. ASCII templates are exact.
- WebAuthn: ES256 only, attestation `none` only, polyfill present
  only in driver-navigated documents.
- Screenshot/print require the render build; the no-render build
  returns `unsupported operation` for those only (see size table
  in README).
- SSRF guard: literal private IPs and `localhost` are blocked
  without `--allow-private-network`; connect-time resolver +
  per-redirect revalidation cover resolved-address rebinding.
- `file://` (round 7): read-only local-file navigation, operator
  opt-in only. Decision: file access and the private-network
  SSRF gate are different threat models (local file-system read
  vs network reach), so they are separate switches in the
  engine — `--allow-file-access` enables `file://` without
  opening private http, and a session can never grant itself
  either (`rapidon:options.allowFileAccess: true` without an
  operator flag fails session creation). `--allow-private-network`
  is the operator's local-testing opt-in and also enables
  `file://`, unless the session opts back out
  (`allowPrivateNetwork: false` drops the implied file access;
  an explicit `allowFileAccess` request wins either way).
  Without any opt-in, `file://` is `invalid argument` naming the
  flags. `..` path segments (raw or percent-encoded),
  non-local hosts (`file://evil.example/…`) and credentials/ports
  are rejected as `invalid argument`. A directory is a real
  navigation: an escaped directory listing is served and the
  `file://` URL is kept, as Chrome does. There is
  no sandbox root, so an opted-in operator may open any absolute
  path, spelled as meant, exactly like ChromeDriver. A web page
  can never JS-navigate into `file://` (engine SOP gate), and
  enabling file access never weakens the SSRF guard.
- Every route also answers under the Selenium 3 / Grid `/wd/hub`
  prefix (`GET /wd/hub/status`, `POST /wd/hub/session`, …,
  including CDP discovery and the BiDi/CDP WebSocket endpoints);
  the prefix is purely syntactic, unprefixed routes are
  unchanged, and `/wd/hub/status` is public under auth exactly
  like `/status`.
- XPath (round 7): `document.evaluate` is a full XPath 1.0
  evaluator (all axes, union, parenthesized paths, standard
  functions, all `XPathResult` types), so `find_element(By.XPATH,
  …)` handles multi-step/relative paths (`./..`,
  `./following-sibling::*[1]`). Syntactically invalid XPath
  (`//div[`, `//*[`, `a//`) is W3C `invalid selector` (400), like
  invalid CSS — never a silent empty result.
- `<option>` behaves as in Chrome (round 7): computed
  `display: block`, `is_displayed()` agrees with clickability,
  clicking an option updates `selected` and fires `input`/`change`
  on the `<select>`; Selenium `Select` (visible text / index /
  value) works. Editing: Ctrl+A then typing replaces the
  selection, Ctrl+A+Backspace/Delete clears it, Ctrl+C copies,
  Ctrl+X cuts, Ctrl+V pastes from the session clipboard
  (cancelable `paste` event first).
- Address-space guard (round 7): first JS init reserves the
  V8/Oilpan cage (~36 GiB of virtual address space; steady
  VmSize ~18.4 GB, +~0.92 GB per extra JS session). Under a
  small `ulimit -v` the driver no longer dies with SIGTRAP:
  session creation beyond the computed cap returns explicit
  `session not created`, JS-needing commands in a lazy session
  return an explicit address-space error, non-JS commands and
  existing sessions keep working, and the process stays alive.
  Run with `ulimit -v unlimited` for normal use.
- Every WebDriver response carries `Cache-Control: no-cache`
  (the literal value WPT/the spec assert; `no-store` failed
  1421 WPT classic tests whose status and value were correct).
  The BiDi `webSocketUrl` capability uses the W3C shape
  `ws://<host>/session/{id}` (session id last), which the
  official WPT client requires.
