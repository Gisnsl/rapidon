# RAPIDON Round 5 — Agent G report (Python SDK + testserver)

Date: 2026-12-26. Scope honoured: `python/**`, `python-native/**`,
`tests/testserver/**`, this file. No engine/driver/network/capture
crate code touched. SDK version **0.5.0** (was 0.4.0). No mocks:
every claim below ran against the real driver / test server / wheel.

## D19 — Capture objects ✅

New `python/rapidon/capture.py`: `CapturedRequest`
(`.url/.method/.headers/.body/.response/.pending/.resource_type`),
`CapturedResponse` (`.status_code/.status/.headers/.text/.json()/
.body/.content/.mime_type/.request/.ok/.raise_for_status()`),
`Headers` (case-insensitive dict), `NavigationResult`,
`WebSocketEvent`. `page.requests/responses/get_requests/
get_responses/wait_for_request/wait_for_response` return paired
objects (pairing by capture id only). Backward compatibility:
objects are `dict` subclasses holding the raw driver payload, so
`entry["url"]`, `entry.get("status")`, `entry["body"]` (raw string),
`dict(entry)` and JSON serialisation keep working; attribute
`.body` is `bytes`, `.text` is `str`. `page.websocket_events()`
exposes engine-fed WS events from HAR `_webSocketMessages`.

## F2 — `page.goto` returns a real navigation result ✅

`goto/get/back/forward/refresh` (sync, async, Browser) return
`NavigationResult`: final `url`/`title` read back from the driver,
`status_code/response/request/redirect_chain` from capture entries
recorded during that navigation (pre-navigation id snapshot),
`elapsed` measured, `.text/.json()/.body/.headers` delegate to the
captured response. Capture off ⇒ `status_code is None`, never
invented. Verified: 200/404/redirect-to-final against testserver.

## F5 — Async parity ✅

Surface audit (public names, sync vs async) is now empty-diff for
Page/Element/Browser/ActionChains/Select/Alert/ShadowRoot/Session,
enforced by a test. Added: `AsyncActionChains`, `AsyncSelect`
(`await AsyncSelect.create(el)`), `AsyncAlert`, `AsyncShadowRoot`,
`page.switch_to`/`browser.switch_to` async helper,
`page.actions()`, missing Page methods (network connection,
contexts, WebAuthn credential management, websocket events) and
full AsyncBrowser delegations (capture, emulation, interception,
storage, downloads, frames, alerts, windows, …). Async HTTP:
`rapidon.aget/apost/AsyncSession`. Live async test covers goto result,
windows, storage, select, actions, capture, frames, browser
delegations. Live modal-alert is excluded (see gaps).

## F6 — py.typed + type check ✅

`rapidon/py.typed`, `rapidon/_native.pyi` shipped in the
wheel. `uvx mypy rapidon` (mypy downloaded via uv):
**Success, no issues, 12 source files** (2 pre-existing errors
fixed). `compileall` clean.

## F9 — Native inside the `rapidon` package ✅

`python/pyproject.toml` is now a maturin mixed project:
one wheel `rapidon-0.5.0-cp39-abi3-manylinux_2_34_x86_64.whl`
(2,569,192 B) containing `rapidon/` SDK +
`py.typed` + stubs + `rapidon/_native.abi3.so` (crate renamed
module `rapidon_native` → `rapidon._native`, version 0.5.0;
`captured()` now returns full request/response payloads).
`rapidon.get/Session` use native by default (`response.backend ==
"native"`, pooling/cookies/SOCKS5/capture/HAR); labelled stdlib
fallback only for unbuilt checkout, `verify=False`, `stream=True`.
`Session(backend="native")` refuses fallback. Multipart `files=`,
streaming `iter_content/download_to`, `Session(capture=True)`
capture objects added.

## F11 — Clean build/install in venv ✅

Wheel + sdist (`rapidon-0.5.0.tar.gz`, 190,307 B; maturin includes
the path-dependency crates) in `python/dist/`. Clean venv:
`pip install python/dist/*.whl` → `rapidon.__version__ 0.5.0`,
`rapidon.native_available() True`, `_native.__version__ 0.5.0`,
native `rapidon.get` 200, capture session objects + HAR, cookie
persistence, dead-proxy error (no direct fallback), gzip decoded.
`python-native/tests/test_native.py` against testserver in the
venv: **ALL PASS** (14 checks). Final wheel rebuilt after all
fixes (cargo lock wait ~3 min). manylinux_2_34
tag = this VM's glibc floor, not a portable manylinux2014 build.

## D20 — Capture matrix ✅ (2 engine gaps locked as xfail)

Testserver `/capture-matrix` + `/assets/{app.css,app.js,logo.svg,
pixel.png}`; test drives fetch JSON, XHR, POST form (request
method/headers/body asserted), redirect fetch, CSS/JS subresources
with MIME, image via fetch (`image/svg+xml`), WebSocket echo
events, download file content. Two measured engine gaps, locked
as `expectedFailure` so an engine fix flips them loudly:
`<img>` subresources are not loaded/captured (`img.complete`
false), and downloads appear in `page.downloads()` but not as
capture entries. Also fixed in SDK: `wait_download` now returns
an already-completed download instead of the driver's error.

## K2 — React/Next-like fixtures ✅ (structural, labelled)

`/react{,/items,/about}`: component state (useState-like),
controlled input, pushState routing, effect fetch.
`/next{,/items,/about}` + `/_next/static/chunks/main.js` +
`/_next/data/<build>/<page>.json`: `__NEXT_DATA__` hydration,
Link client navigation. Plain JS simulations — no React/Next
code vendored, no CDN; they prove RAPIDON drives apps shaped
like React/Next output, not the real frameworks. Tests + example
drive counter/input/routing/capture on both.

## K3 — WebSocket fixture ✅

Testserver `/ws/echo`: real RFC 6455 (handshake accept, masked
frames, 16/64-bit lengths, fragmentation reassembly, ping→pong,
close handshake, `welcome` push frame) + `/websocket` page.
Verified end-to-end in the browser (open/welcome/echo/close 1000)
and in capture (`websocket_events`, HAR connections = 1).

## K4 — Large streaming download ✅

`/download/large` + `/stream/large?bytes=&chunk=&delay_ms=`:
deterministic body (byte i = i % 251) written in flushed chunks.
Test streams 4 MiB via `rapidon.get(stream=True).iter_content`,
asserts chunk count, byte count and SHA-256 without buffering.

## Examples updated

`full_example` (goto result, capture objects, locale applied),
`spa_example`, `login_example`, `async_example` (aget),
`websocket_capture_example` (real WS), new
`capture_matrix_example.py`, `react_next_example.py`. All run
against driver+testserver (capture-matrix HTTP-capture part
needs the wheel; in a source checkout it says so plainly).

## Tests (measured)

- New `python/tests/test_round5_g.py`: **15 tests, OK,
  2 expected failures** (the D20 engine gaps above).
- Full Python suite: **97 tests**. With the current
  `target/release/rapidon-driver` on this VM: 3 errors, 1 skipped,
  2 expected failures. Root causes are driver-build state, not
  SDK: (1) modal-alert click deadlocks (click and `alert/text`
  both time out — verified sync with 10 s timeout; the two alert
  tests + one cascade), (2) screenshot returns "requires render
  feature" from the current binary. Excluding the 2 alert tests:
  95 run, 91 passed, 1 error (screenshot/render), 1 skipped,
  2 expected failures, 19.8 s.
- mypy clean (13 files); native test script ALL PASS in venv;
  HTTP client tests 13/13 in venv.

## Remaining / for coordinator

- Driver: modal-dialog click/alert deadlock + render-feature
  binary for screenshot (outside G scope; B reported both working
  earlier — binary on disk may predate/regress that).
- Engine: `<img>` subresource loading/capture; download entries
  in capture (xfail tests ready).
- Publish is the owner's hand.
- `python/build/` + `rapidon.egg-info/` are stale setuptools
  artefacts from before the maturin switch; safe to delete.
