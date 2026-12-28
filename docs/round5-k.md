# Round 5k — closure agent (ك): D10, H4, I8, N2, N5

Scope: `vendor/obscura` + `crates/rapidon-engine` /
`rapidon-webdriver` / `rapidon-capture` + `tests/round5_k*`.
`docs/COMPLETION.md` is not edited here; the coordinator
recomputes the headline. Every number below was measured live
on 2026-12-26 against locally built drivers (norender =
`--no-default-features`, render = default features).

## Test counts (measured)

| suite | norender | render |
|---|---|---|
| `tests/round5_k_driver_test.py` | 49/49 | 50/50 |
| `tests/round5_k_cdp_matrix.py` | 14/14 | 14/14 |
| CDP declared methods probed | 127/127 | 127/127 (+2 stream probes) |
| CDP supported / honest-error / broken | 111 / 16 / 0 | 115 / 14 / 0 |
| `tests/round4_driver_test.py` (regression, render) | — | 80/80 |
| `tests/round5_f_driver_test.py` (regression, render) | — | 91/92 (see outdated checks) |
| obscura-net unit tests (host rules + guarded resolve) | 2/2 | — |
| obscura-js MD5 RFC 1321 unit test | 1/1 | — |

Outdated checks in older suites (coordinator to update; not
edited here because they are outside this agent's scope):
`round5_b` and `round5_h` assert `network.responseStarted`
interception is "explicit unsupported" — N2 now implements it,
the intercept stays active and pauses the following navigation,
so those suites fail that check and then time out waiting for a
continue that never comes (round5_b: 38 PASS then timeout;
round5_h: 51 PASS, 1 FAIL, then timeout). `round5_f` asserts
`dnsMs is None` (D10 now measures it: 0.0 for an IP-literal /
pooled connection) — its only failure at 91/92. (An earlier
90/92 run also caught fetch wire headers missing `accept`, a
real timed-transport regression; `accept: */*` default is
restored, matching reqwest, and the suite re-ran 91/92.)

## D10 — measured dns/connect/ssl/send

reqwest cannot split TCP vs TLS or expose send timing (its
connector returns a sealed connection), so direct browser
traffic (navigation, subresources, fetch/XHR) now runs on an
own hyper transport (`obscura-net/src/timed_transport.rs`) that
performs and times each phase itself:

- `dns` — guarded resolver duration (SSRF deny-set + host
  resolver rules applied); 0.0 for an IP literal.
- `connect` — TCP + TLS establishment total (HAR convention;
  `ssl` is a subset, so `connect >= ssl`).
- `ssl` — TLS handshake (tokio-rustls, webpki roots +
  `SSL_CERT_FILE`/`SSL_CERT_DIR` roots, ALPN h2/http1.1);
  0.0 for plain http.
- `send` — connection ready (or request start when pooled) to
  request body fully handed to the transport, or response
  headers, whichever comes first. For an empty-body GET hyper
  may not poll the body before headers arrive; then `send`
  absorbs the wait and `wait` is 0.0 by this definition.
- `wait` / `receive` / `blocked` / `total` as before; capture
  and HAR now also carry `total`.

Pooled connection reuse reports dns/connect/ssl = 0.0 (no
establishment occurred — measured, not invented). Compression
is decoded by the transport (gzip/deflate/br, reverse order;
unknown encoding is an explicit error).

Declared limits: proxied and stealth traffic keeps reqwest/wreq
(target DNS/connect/TLS happen at the proxy or inside wreq), so
dns/connect/ssl/send stay `null`/-1 there — never invented.
The auth-retry leg and the no-http-client fallback also keep
null phases. `crates/rapidon-network` (HTTP SDK mode) still
records total duration only; D10's row is capture+HAR.

Live evidence (k test): navigation, fetch and HTTPS (openssl
CA via `SSL_CERT_FILE`, ssl > 0, connect >= ssl) timings all
measured, phase sum within total + slack, HAR dns/connect/ssl/
send not -1 for direct traffic, gzip+deflate bodies decoded.

## H4 — CDP matrix, every declared method live

`tests/round5_k_cdp_matrix.py` extracts the declared method set
from `cdp.rs` dispatch at runtime (a new arm without a probe
fails the run) and probes each method live with realistic
ordered params. Render run: declared=127, probed=129 (extra
IO.read/IO.close on a real printToPDF stream), supported=115,
honest-error=14, broken=0. Norender: supported=111,
honest-error=16 (screenshot/printToPDF honest render errors),
broken=0. No declared method returns -32601 on either build;
an unknown method still does.

Previously fake `ok({})` arms are now wired to real state and
effect-checked live: `Network.emulateNetworkConditions`
(offline blocks fetch, 400ms latency delays it),
`Network.setCacheDisabled` (server sees `Cache-Control:
no-cache`), `Network.setBypassServiceWorker` (worker fetch
bypassed), `Emulation.setGeolocationOverride` /
`setLocaleOverride` / `setTimezoneOverride` /
`setTouchEmulationEnabled` / `setEmulatedMedia` (page observes
them), `Browser.setDownloadBehavior` deny (download recorded
failed/denied), `Target.activateTarget` (current window
switches), `Storage.setQuotaForOrigin`/`getUsageAndQuota`
(round-trip with real usage), `Target.createBrowserContext` /
`disposeBrowserContext` from a bound endpoint too (isolated
session, connection not rebound; disposing the bound context
is an honest error). `Storage.trackCacheStorageForOrigin` /
`trackIndexedDBForOrigin` and `Page.setInterceptFileChooserDialog`
(enabled) return honest -32000 naming the missing surface.
`Emulation.setCPUThrottlingRate` accepts rate 1, honest error
otherwise. `setFocusEmulationEnabled`/`setScrollbarsHidden`
remain declared no-ops (single visible window, no scrollbar
surface).

CDP Fetch is implemented for real: `Fetch.enable` with
Request/Response-stage patterns and `handleAuthRequests`,
`Fetch.requestPaused` / `Fetch.authRequired` events,
`continueRequest` / `fulfillRequest` / `failRequest` /
`continueResponse` / `continueWithAuth`, `Fetch.disable`
releases paused requests phase-appropriately. Blocking CDP
commands run on their own thread so the connection loop keeps
pushing paused events and reading resolutions. Live: pause →
event → fulfill → page sees the fulfilled response.

Full render matrix:

| method | outcome |
|---|---|
| Accessibility.disable | supported |
| Accessibility.enable | supported |
| Animation.disable | supported |
| Animation.enable | supported |
| Browser.getVersion | supported |
| Browser.getWindowForTarget | supported |
| Browser.setDownloadBehavior | supported |
| CSS.disable | supported |
| CSS.enable | supported |
| Console.disable | supported |
| Console.enable | supported |
| DOM.describeNode | supported |
| DOM.disable | supported |
| DOM.enable | supported |
| DOM.focus | supported |
| DOM.getBoxModel | supported |
| DOM.getDocument | supported |
| DOM.getOuterHTML | supported |
| DOM.querySelector | supported |
| DOM.querySelectorAll | supported |
| DOM.requestNode | honest error -32000: no node object "rapidon-cdp-obj-1" |
| DOM.scrollIntoViewIfNeeded | supported |
| DOMDebugger.setBreakpointsActive | supported |
| Debugger.disable | supported |
| Debugger.enable | supported |
| Emulation.clearDeviceMetricsOverride | supported |
| Emulation.setCPUThrottlingRate | supported |
| Emulation.setDeviceMetricsOverride | supported |
| Emulation.setEmulatedMedia | supported |
| Emulation.setFocusEmulationEnabled | supported |
| Emulation.setGeolocationOverride | supported |
| Emulation.setLocaleOverride | supported |
| Emulation.setScrollbarsHidden | supported |
| Emulation.setTimezoneOverride | supported |
| Emulation.setTouchEmulationEnabled | supported |
| Emulation.setUserAgentOverride | honest error -32000: userAgent override after launch is not supported; set rapidon:options platform/b |
| Fetch.continueRequest | honest error -32000: no such paused Fetch request "nope" |
| Fetch.continueResponse | honest error -32000: no such paused Fetch request "nope" |
| Fetch.continueWithAuth | honest error -32000: no such paused Fetch request "nope" |
| Fetch.disable | supported |
| Fetch.enable | supported |
| Fetch.failRequest | honest error -32000: no such paused Fetch request "nope" |
| Fetch.fulfillRequest | honest error -32000: no such paused Fetch request "nope" |
| HeapProfiler.disable | supported |
| HeapProfiler.enable | supported |
| IO.close | supported |
| IO.read | honest error -32000: no stream handle "missing-stream" |
| Input.dispatchKeyEvent | supported |
| Input.dispatchMouseEvent | supported |
| Input.dispatchTouchEvent | supported |
| Input.insertText | supported |
| Inspector.disable | supported |
| Inspector.enable | supported |
| Log.disable | supported |
| Log.enable | supported |
| Network.clearBrowserCookies | supported |
| Network.deleteCookies | supported |
| Network.disable | supported |
| Network.emulateNetworkConditions | supported |
| Network.enable | supported |
| Network.getAllCookies | supported |
| Network.getCookies | supported |
| Network.setBypassServiceWorker | supported |
| Network.setCacheDisabled | supported |
| Network.setCookie | supported |
| Network.setCookies | supported |
| Network.setExtraHTTPHeaders | supported |
| Overlay.disable | supported |
| Overlay.enable | supported |
| Page.addScriptToEvaluateOnNewDocument | supported |
| Page.bringToFront | supported |
| Page.captureScreenshot | supported |
| Page.createIsolatedWorld | supported |
| Page.disable | supported |
| Page.enable | supported |
| Page.getFrameTree | supported |
| Page.getLayoutMetrics | supported |
| Page.getNavigationHistory | supported |
| Page.handleJavaScriptDialog | honest error -32000: no such alert: no alert is open |
| Page.navigate | supported |
| Page.printToPDF | supported |
| Page.reload | supported |
| Page.removeScriptToEvaluateOnNewDocument | supported |
| Page.setInterceptFileChooserDialog | supported |
| Page.setLifecycleEventsEnabled | supported |
| Page.stopLoading | supported |
| Performance.disable | supported |
| Performance.enable | supported |
| Profiler.disable | supported |
| Profiler.enable | supported |
| Runtime.callFunctionOn | supported |
| Runtime.disable | supported |
| Runtime.enable | supported |
| Runtime.evaluate | supported |
| Runtime.getIsolateId | supported |
| Runtime.getProperties | supported |
| Runtime.releaseObject | supported |
| Runtime.releaseObjectGroup | supported |
| Runtime.runIfWaitingForDebugger | supported |
| Runtime.setAsyncCallStackDepth | supported |
| Runtime.setCustomObjectFormatterEnabled | supported |
| Security.disable | supported |
| Security.enable | supported |
| ServiceWorker.deliverPushMessage | honest error -32000: no active service worker registration |
| ServiceWorker.disable | supported |
| ServiceWorker.dispatchPeriodicSyncEvent | honest error -32000: no active service worker registration |
| ServiceWorker.dispatchSyncEvent | honest error -32000: no active service worker registration |
| ServiceWorker.enable | supported |
| Storage.clearCookies | supported |
| Storage.clearDataForOrigin | supported |
| Storage.getCookies | supported |
| Storage.getUsageAndQuota | supported |
| Storage.setCookies | supported |
| Storage.setQuotaForOrigin | supported |
| Storage.trackCacheStorageForOrigin | honest error -32000: storage content-change tracking events              (Storage.cacheStorageContent |
| Storage.trackIndexedDBForOrigin | honest error -32000: storage content-change tracking events              (Storage.cacheStorageContent |
| Target.activateTarget | supported |
| Target.attachToTarget | supported |
| Target.createBrowserContext | supported |
| Target.createTarget | supported |
| Target.detachFromTarget | supported |
| Target.getTargetInfo | supported |
| Target.getTargets | supported |
| Target.setAutoAttach | supported |
| Target.setDiscoverTargets | supported |
| IO.read (real stream) | supported |
| IO.close (real stream) | supported |
| Target.closeTarget | supported |
| Target.disposeBrowserContext | supported |

## I8 — DNS rebinding + redirect-to-private, live fixture

Host-resolver rules (`RAPIDON_HOST_RESOLVER_RULES` /
`OBSCURA_HOST_RESOLVER_RULES`, `MAP <host> <ip>` comma/semicolon
entries, `host=ip`, `*.example.test` subdomains only) map a
name to exactly one IP and never bypass the SSRF deny-set; the
guarded resolver rejects when any resolved address is
forbidden (loopback, RFC1918, link-local incl. 169.254.169.254,
CGNAT, benchmarking, documentation, ULA, mapped embeddings).
The wreq stealth resolver delegates to the same guarded path.

Live fixture (k test, driver without `--allow-private-network`,
`MAP rebind.test 127.0.0.1`): rebinding navigation blocked with
zero hits on the private fixture; literal private navigation
blocked; proxied `public.test` 302 → `127.0.0.1/private` blocked
(proxy saw exactly 1 request, private hits 0); proxied control
page loads; fetch redirect-to-private blocked with no secret in
the result; control driver with `--allow-private-network`
loads the rebinding name (private hits 1), proving the block is
policy, not a dead fixture. 6/6 I8 checks pass on both builds.

Declared limit: with a proxy, target-host DNS happens at the
proxy, so the resolver guard cannot see rebinding names; the
direct-connection leg is guarded, and redirect-to-literal-
private is blocked by per-hop URL validation before the second
request. Environment note: no public-IP alias could be created
in this sandbox (`ip addr add` → Operation not permitted,
`/etc/hosts` read-only), so the rebinding name is supplied by
host-resolver rules — the same code path a hostile DNS answer
takes after resolution.

## N2 — BiDi response-phase interception, screencast, CSP

Engine intercept phases: beforeRequestSent, responseStarted,
authRequired (phase mask; response/auth pauses only occur when
a BiDi or CDP intercept asked for them). Pause points:
document navigations and fetch/XHR (initial + redirect hops).
Subresource response-phase pause is not implemented and the
stealth fetch path has no response/auth pause — declared.

- `network.addIntercept` accepts all three phases;
  `network.responseStarted` / `network.authRequired` events
  carry `isBlocked`, intercept ids, response status/headers and
  auth challenges.
- `network.continueResponse` overrides status/headers the page
  sees; `provideResponse` at the response phase replaces the
  response; `failRequest` blocks.
- `network.continueWithAuth`: Basic always; Digest MD5
  (qop=auth or legacy, opaque; MD5 verified against RFC 1321
  vectors and a fixture that checks the response server-side);
  unsupported scheme/algorithm delivers the 401. Cancel
  delivers the 401. Navigation auth retry preserves method/
  body/content-type. 120s safety timeout resolves
  phase-appropriately.
- `network.setCacheBehavior` default/bypass, scoped by
  contexts and userContexts (both filters applied).
- `browsingContext.setBypassCSP`: a minimal real CSP gate was
  added first (none existed): `script-src`/`script-src-elem`
  else `default-src` from the response header; inline only with
  `'unsafe-inline'`; external `'none'`/`*`/`'self'`/scheme/host
  (with `*.` wildcard and port) sources, enforced for inline
  and external classic scripts. Declared partial: nonce/hash
  sources, other directives (connect-src, img-src, style-src,
  frame-src…), meta-delivered CSP, module scripts, eval and
  dynamic insertion are not enforced. Live: `script-src 'none'`
  blocks inline+external, bypass + reload lets both run,
  `script-src 'self'` blocks inline and allows external.
- `browsingContext.startScreencast`/`stopScreencast`: PNG
  frames on change (hash-detected, 150ms poll), first frame
  delivered immediately when subscribed. Norender fails at
  start with the real render reason (probed frame). Non-PNG
  mimeType and quality/resize are honest unsupported errors.
  Render live: PNG magic frame, second frame after DOM change,
  stop. Frames are full-size; no frame-rate guarantee.

## N5 — service workers

Persisted per registration (survives documents): navigation
preload state, push subscription, sync tags, periodic-sync
registrations, notifications, worker state, importScripts
cache.

- pushManager: `subscribe` rejects `userVisibleOnly:false`,
  validates `applicationServerKey` (65-byte uncompressed P-256
  point); real ECDH P-256 keypair + 16-byte auth secret;
  endpoint is a declared local
  `https://push.rapidon.invalid/subscriptions/<random>` — no
  external push service is faked. `getSubscription`,
  `unsubscribe`, `permissionState`, `getKey`/`toJSON`.
  Delivery is via CDP `ServiceWorker.deliverPushMessage`
  (push event with text/json/arrayBuffer data, waitUntil
  awaited). No real push-service delivery — declared.
- sync: `register`/`getTags` persisted; dispatch when online,
  tag removed on success, kept on handler rejection; pending
  tags re-scheduled on init. CDP `dispatchSyncEvent` too.
- periodicSync: `register`/`getTags`/`unregister` persisted;
  timer while a document is alive; declared deviation:
  minInterval honoured with a 250ms floor instead of Chrome's
  12h floor, for testability. CDP `dispatchPeriodicSyncEvent`.
- navigationPreload: real enable/disable/setHeaderValue/
  getState; preload fetch starts with
  `Service-Worker-Navigation-Preload` header,
  `event.preloadResponse` is that response; if the worker does
  not respondWith, the preload response becomes the navigation
  result instead of double-fetching. Live: server saw the
  header, document came from preload.
- POST navigation interception: form POST reaches the worker
  fetch handler with method and body; live check passes.
- Persistent worker state: own enumerable JSON-serializable
  scope properties (≤64KiB each) snapshotted after
  install/activate/fetch/message/push/sync/periodicsync/
  navigation dispatches and restored over script defaults.
  Declared: JSON-serializable state only, not the full JS heap.
  Live: counter increments across documents.
- Notifications: `showNotification` stores a serializable
  record, `getNotifications({tag})` returns objects with
  `close()`. notificationclick dispatch is not implemented —
  declared.
- importScripts cache: same-origin sources cached per
  registration, cleared when the worker source changes.

## Remaining partials (named, not hidden)

1. D10 phases are null for proxied/stealth/auth-retry traffic
   (by design, never invented); rapidon-network SDK records
   total only.
2. N2: subresource response-phase pause absent; stealth fetch
   response/auth pause absent; CSP gate is script-src only
   (no nonce/hash/meta/other directives/modules/eval);
   screencast is render-only PNG change-frames, no
   quality/resize.
3. N5: push delivery is CDP/local-endpoint only (no external
   push service); periodic-sync 250ms floor deviation; worker
   state JSON-only; notificationclick absent.
4. H4 honest errors remain for Storage tracking events,
   file-chooser interception, CPU throttling ≠ 1, and
   post-launch UA override (named reasons in the matrix).
