# RAPIDON Round 5 — Agent A report (vendor/engine/capture)

Scope honoured: `vendor/obscura/**` (Apache-2.0 fork, patches below),
`crates/rapidon-engine/**`, `crates/rapidon-capture/**`, and this file.
No WebDriver/Python/final-docs edits, no Android, no publishing.
Priorities kept: fully headless, no mocks/fake values, no
CAPTCHA/Cloudflare bypass, SSRF private-network gate preserved,
proxy never silently falls back to direct.

## Closed, with evidence

Live proof is one integration test against a local HTTP/WebSocket
server (one test function: the engine holds one V8 isolate per
process):

`crates/rapidon-engine/tests/round5_live.rs::round5_live_features`

plus partitioned-cookie unit tests in
`vendor/obscura/crates/obscura-net/src/cookies.rs` and the CDP
test `round5_network::round5_cdp_network_surface`.

Measured runs (2026-12-26, debug profile, this VM):
`round5_live_features` ok (3.71 s); 3 partitioned-cookie unit
tests ok; `round5_cdp_network_surface` ok; `rapidon-capture`
suite ok; vendor `service_worker` test ok; 6/7 `js_fetch`
CDP tests ok. The seventh
(`network_get_response_body_uses_chromium_mime_encoding_rules`)
fails with V8 `Maximum call stack size exceeded` during runtime
creation on the libtest thread — verified pre-existing by
stashing all round-5 vendor changes and re-running it at HEAD,
where it fails identically. Production threads run with a
512 MiB stack (`CDP_CONN_STACK_BYTES`/`CLI_STACK_BYTES`).

### 1. Modal dialogs freeze JS

- Vendor: synchronous `op_dialog` in `obscura-js` ops; bootstrap
  `alert`/`confirm`/`prompt` call it. With a handler installed the
  V8 thread blocks inside the op until the handler returns, exactly
  like a real modal dialog. Without a handler the non-interactive
  defaults return at once (headless scraping never hangs).
  Panicking handlers are caught and treated as dismiss.
- `Page::set_dialog_handler` (obscura-browser); frame realms inherit
  the handler.
- Engine: shared `DialogState`/`DialogHandle`
  (`Browser::dialog_handle()`, `Page::dialog_handle()`), usable from
  any thread. Notify behaviours register a pending dialog and block;
  auto accept/dismiss return immediately. `pending()`, `accept()`,
  `dismiss()`, `send_text()` (prompt only) resolve it. The preload
  no longer overrides `alert`/`confirm`/`prompt`.
- Proof: prompt blocks `execute_sync` for >=150 ms while a second
  thread observes the pending dialog, sends text `ahmed`, accepts;
  page receives `ahmed` and ordering `before,after` is preserved.

**Integration required (WebDriver agent):** alert endpoints must be
served off the session thread through `dialog_handle()` — the
session thread is the one blocked in page JS, so queuing
`alert/text|accept|dismiss|send_text` behind the triggering command
deadlocks until a watchdog fires. Commands that trigger a dialog
also need W3C `unexpected alert open` handling in the driver.
CDP `Page.javascriptDialogOpening`/`handleJavaScriptDialog` for
page dialogs is not wired (only the existing beforeunload flow);
the vendor default (dismiss) applies there.

### 2. Request bodies in capture / interception / CDP

- `RequestInfo.body: Option<Vec<u8>>` (`None` = genuinely unknown,
  `Some(empty)` = known bodyless) threaded through navigation,
  subresources, JS fetch/XHR (including redirect hops and fulfilled
  interceptions), stealth transport, and module loads.
- Fixed `on_response` putting response headers into
  `RequestInfo.headers`; it now carries effective request headers
  and the exact body. JS network events likewise carry request
  headers/body (previously discarded).
- Capture: pending/completed records store the exact body;
  `requests_json()` exposes `body`/`bodySize`/`bodyTruncated`;
  HAR `postData` is populated. Interception log exposes
  `requestBodyKnown`/`requestBody`/`requestBodySize`.
- CDP: `Network.requestWillBeSent` and `Fetch.requestPaused` carry
  `hasPostData`/`postData` (lossy UTF-8 only for non-UTF-8 bytes,
  as CDP defines `postData` as a string; sizes stay exact).
- Proof: POST `hello-body` appears in `requests_json` and HAR;
  intercepted POST `intercept-me` appears in the interception log
  with `requestBodyKnown=true`.

### 3. Real WebSocket client + live capture

- The bootstrap shim that fabricated `open` after a microtask and
  dropped `send()` is gone. `vendor/obscura/crates/obscura-js/src/websocket.rs`
  dials a real TCP stream (direct, HTTP CONNECT proxy incl. basic
  auth, SOCKS5 incl. user/pass; HTTPS proxy via TLS+CONNECT),
  wraps `wss://` in rustls with webpki roots, and runs RFC 6455
  via tokio-tungstenite. A configured proxy that cannot be used
  fails the connection — never a silent direct fallback.
- SSRF: literal private IPs/localhost refused unless private
  networking is allowed; direct dials also reject resolved private
  addresses (DNS-rebinding). Cookies (incl. CHIPS partition =
  initiating document site), Origin, UA, Accept-Language, CDP extra
  headers and subprotocols are sent; `Set-Cookie` is stored.
  Offline/latency/throughput conditions apply.
- JS surface: CONNECTING/OPEN/CLOSING/CLOSED, `send` text/binary/
  Blob/ArrayBuffer/views, `bufferedAmount` decremented on real
  send completion, `binaryType` blob/arraybuffer, close code/reason
  validation, error+close(1006, wasClean=false) on failure. Events
  are polled per-realm by connection id (5 ms interval only while
  sockets live).
- Capture: `CallbackRegistry::on_websocket` ->
  `Page::on_websocket` -> engine `CaptureState::on_websocket` ->
  `CaptureStore::record_websocket_event`; `CaptureState::websocket_json()`
  exposes the feed. Open fires only after the upgrade handshake.
- Proof: echo server round-trip `open:chat|message:echo:hello-ws|close:1000:done:true`;
  capture kinds exactly `[open, message_sent, message_received, close]`
  with negotiated protocol and close code; dead-port socket yields
  `error|close:1006:false` and no fake open.
- Limits: stealth (wreq) transport is not used for WebSocket;
  `EventSource` is still a stub (not in this round's list).

### 4. Partitioned cookies (CHIPS)

- Jar key is `(name, path, partition_key)`; partitioned and
  unpartitioned same name/path coexist, as do multiple partitions.
  `Partitioned` requires `Secure` + `SameSite=None` + a known
  partition, otherwise the cookie is rejected, never stored loose.
  Expiry deletes only its own partition. Unknown partition context
  never sends partitioned cookies (no cross-site leak).
  Persistence/import preserve the partition; import without a
  partition key drops the cookie. `document.cookie` validates and
  keys to the document site.
- Wiring: navigation partition = target site; subresources/fetch/
  XHR/WebSocket partition = initiating document site.
- CDP: `partitionKey {topLevelSite, hasCrossSiteAncestor}` parsed
  on set and emitted on get. Engine `Cookie.partitioned` is
  preserved end to end; `add_cookie` validates Secure+SameSite=None.
- Proof: unit tests for isolation/coexistence/rejection/expiry;
  live test stores a partitioned cookie via the engine, lists it,
  and sees it sent same-site; invalid partitioned cookie rejected.
- Limit: partition is the initiating document site, not the true
  top-level site (engine request state does not carry it), so a
  cross-site iframe under different top sites may share a
  partition. Stealth `send_single_headers_with_context` does not
  send/store partitioned cookies (no initiator available there).

### 5. Bandwidth throttling + network conditions

- HTTP client carries `download_bps`/`upload_bps`/`offline`/
  `latency_ms` atomics. Download paces chunk delivery
  (backpressure); upload paces total body size before send
  (correct total time, not streamed chunk pacing). JS fetch/XHR
  and WebSocket messages pace the same way. Offline returns
  `net::ERR_INTERNET_DISCONNECTED`; latency sleeps before send.
- CDP `Network.emulateNetworkConditions` applies offline/latency/
  downloadThroughput/uploadThroughput (bytes/sec, non-positive =
  unlimited) to the session page client.
- Engine: `InterceptState.download_bps/upload_bps` sync into the
  client via `Page::sync_network_conditions()` (also called from
  `set_interception_engine_enabled`), so the driver only needs to
  set the fields and sync.
- Proof: 20 KB download at 20 KB/s and 10 KB upload at 10 KB/s
  each take >=700 ms in the live test.
- Limits: stealth/wreq transport and some render-resource paths
  do not pace; upload is total-size pacing, not streaming.

### 6. CDP `Network.setExtraHTTPHeaders` reaches JS fetch/XHR

- Root cause: `op_fetch_url` built wire headers only from
  JS/interception headers and never merged
  `http_client.extra_headers`, where CDP stores the values.
- Fix: extra headers are merged at the network layer, win on name
  clash, are visible to interception/capture, and do not trigger
  CORS preflight (preflight decision uses page headers alone).
  WebSocket handshakes also carry them.
- Proof: `round5_cdp_network_surface`
  (`vendor/obscura/crates/obscura-cdp/tests/round5_network.rs`)
  sets the header over CDP and echoes it back through both
  `fetch()` and XHR, asserts `postData` on
  `Network.requestWillBeSent`, round-trips a partitioned cookie
  through `Network.setCookie`/`getCookies`, and proves
  `emulateNetworkConditions` offline fails fetch and clearing it
  recovers. `Fetch.requestPaused` postData is implemented but not
  yet asserted.

### 7. Service workers (real subset) + Cache Storage

- Registrations and cache entries persist in a context-owned
  Rust store (`BrowserContext.service_workers`, like
  localStorage; `op_service_worker`, keyed by origin/scope),
  surviving navigation and runtime replacement. The first live
  run failed exactly here (`0|false|not found|miss` after
  navigation) because the store was realm-owned; moving it to
  the context fixed it and the test passes. `register()` validates secure context, same-origin
  script/scope, max scope (incl. `Service-Worker-Allowed`), HTTP
  status and JS MIME type; fetches the real script; evaluates it
  in a dedicated scope; dispatches `install` (waitUntil,
  skipWaiting) and `activate` (waitUntil, `clients.claim()`);
  waiting state when an active worker exists without skipWaiting.
- `navigator.serviceWorker`: `ready` (pending until an active
  registration matches), `controller`, `getRegistration(s)`,
  `unregister`, `update`, controllerchange/message events.
  Registration/worker objects carry real state transitions and
  `updatefound`/`statechange`; `postMessage` both ways.
- Fetch interception: controlled-page `fetch()` dispatches a
  FetchEvent to the active worker; `respondWith()` really answers
  it; no respondWith falls through to the network.
- Cache Storage: `caches.open/has/delete/keys/match` and
  `Cache.match/matchAll/add/addAll/put/delete/keys` over the Rust
  store with exact response bytes/headers/status.
- Proof: register `/sw.js` -> `activated`, ready resolves to the
  registration, controller set after claim, `/sw-echo` answered
  `from-sw:/sw-echo`, cache add/match round-trips, and after
  navigation the registration, controller, fetch handler and
  cache are all still live.
- Limits (honest): worker is re-instantiated per document
  (in-memory worker state does not survive navigation);
  navigation requests themselves are not intercepted;
  `importScripts` throws NotSupportedError; push/sync/periodic-sync
  and navigation preload are not implemented (preload state
  honestly reports disabled).

### 8. Bootstrap snapshot

Already present upstream and verified in tree, not re-implemented:
`build.rs` creates a V8 startup snapshot of the whole bootstrap
(deno_core `create_snapshot`, with cross-mksnapshot handling) and
`runtime.rs` restores it via `startup_snapshot: Some(SNAPSHOT)`;
frame realms restore contexts from the same snapshot instead of
re-parsing. Bootstrap is now 1,035,437 bytes; the generated
snapshot is ~2.62 MB. The remaining ~13 ms goto cost is therefore
snapshot restore + document work, not bootstrap parse. No further
code-cache work was done; shrinking restore further would need a
measured profile of restore vs. document init, which is owed
before claiming a win.

## Remaining / owed

- `Fetch.requestPaused` postData assertion and
  `emulateNetworkConditions` throughput timing over CDP
  (offline is proven; throughput is proven at engine level).
- CDP page-dialog events (`Page.javascriptDialogOpening` /
  `handleJavaScriptDialog`) not wired; vendor default dismiss.
- Stealth transport gaps: WebSocket not on wreq; throttling and
  partitioned cookies not applied on stealth send paths.
- Service worker limits listed above; EventSource still a stub.
- Size/speed (measured 2026-12-26 on the combined round-5 tree,
  so agent B's driver changes are included and the delta is not
  attributable to agent A alone): release-dist norender driver
  59,046,992 B (round 4: 58,424,400 B, +622,592 B / +1.07%),
  xz -9 15,040,904 B (round 4: 14,830,284 B, +210,620 B).
  Headless (DISPLAY unset) median of 5: cold spawn->/status
  5.7 ms, session create 1.7 ms, first goto 27.6 ms, warm goto
  17.2 ms (round 4: 3.9 / 1.2 / 20.1 / 13.8 ms). The goto delta
  is measured under parallel-agent load with a larger bootstrap
  (1,035,437 B) and the fetch-interception wrapper; a clean
  same-machine A/B against round 4 is still owed before calling
  it a regression or optimizing blind.

## Vendor patch notes (fork changes, by file)

- `obscura-net/src/client.rs`: `RequestInfo.body`; WebSocket
  callback registry (`WebSocketEventInfo`); throughput/offline/
  latency state + `pace_bytes`; partitioned cookie send/set wiring.
- `obscura-net/src/cookies.rs`: CHIPS partition keying, validation,
  `site_key`, persistence/import, `document.cookie` handling.
- `obscura-net/src/wreq_client.rs`: request body in callbacks,
  partitioned cookie wiring on main transport.
- `obscura-net/src/lib.rs`: exports (`site_key`, `pace_bytes`,
  WebSocket callback types).
- `obscura-js/src/ops.rs`: dialog op + handler state; request
  bodies/headers in interception and network events; extra-header
  merge for fetch/XHR; throttle/offline/latency in fetch;
  WebSocket ops; service-worker/cache store op.
- `obscura-js/src/websocket.rs` (new): real WebSocket client.
- `obscura-js/js/bootstrap.js`: modal dialogs via op; real
  WebSocket class; service workers + Cache Storage; fetch
  interception wrapper.
- `obscura-js/src/runtime.rs`: `set_dialog_handler`.
- `obscura-js/src/module_loader.rs`: known-empty request body on
  module GET events.
- `obscura-js/Cargo.toml`: tokio-tungstenite, futures-util,
  tokio-rustls, webpki-roots.
- `obscura-browser/src/page.rs`: dialog handler storage/apply,
  `on_websocket`/`off_websocket`, request-body propagation in
  navigation/interception/network events, service-worker store
  install in `init_js`.
- `obscura-browser/src/context.rs`: context-owned
  `service_workers` store (shared for persistent contexts).
- `obscura-cdp/tests/round5_network.rs` (new) +
  `tests/integration.rs` registration.
- `obscura-browser/src/lib.rs`: dialog type re-exports.
- `obscura-cdp/src/server.rs`, `domains/page.rs`: postData in
  Fetch/Network events.
- `obscura-cdp/src/domains/network.rs`: `emulateNetworkConditions`,
  partitioned cookie emission.
- `obscura-cdp/src/cookie_params.rs`: partitionKey parsing.
- `obscura-cdp/src/domains/storage.rs`, `obscura-mcp/src/lib.rs`:
  `CookieInfo` literal fields only.

## RAPIDON files changed

- `crates/rapidon-engine/src/lib.rs`: dialog state/handle, preload
  dialog override removal, capture request bodies + WebSocket
  feed + `websocket_json()`, partitioned cookie handling,
  throughput sync, stale doc updates.
- `crates/rapidon-engine/tests/round5_live.rs` (new),
  `crates/rapidon-engine/Cargo.toml` (dev-dependencies only).
- `crates/rapidon-capture/src/lib.rs`, `src/websocket.rs`,
  `README.md`: stale honesty notes updated to the live feed.

## Integration notes for other agents

- WebDriver: route alert commands through `dialog_handle()` off
  the session thread (see Dialogs). Set
  `InterceptState.download_bps/upload_bps` then
  `page.sync_network_conditions()` (or the existing interception
  sync) for throttling. `CaptureState::websocket_json()` is the
  live WebSocket feed surface; HAR already includes the events.
- BiDi `network.setExtraHeaders` can now be implemented on the
  extra-headers mechanism (it reaches JS fetch); interception
  pause/continue already carries exact request bodies.
