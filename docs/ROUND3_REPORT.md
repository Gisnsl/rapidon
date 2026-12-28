# RAPIDON Round 3 Report (2026-12-26)

User said «وسع وسع»: expand driver + Python SDK (not Android/V8).
Size remains a hard requirement («اقل بيانات، صغير مش كبير»).

## WebDriver / engine expansion (all tested)
- Actions API complete: pointer move/down/up/cancel (hover, context/
  double/aux click, HTML5 drag-and-drop, click activation), key
  down/up (modifiers, Tab traversal, Enter submit, Ctrl+A), wheel,
  pause, release; explicit `move target out of bounds`.
- Frames: switch by null/index/name/id/element + parent, nested and
  cross-origin (driver evaluates inside the frame realm); element
  from another frame = stale.
- Multiple windows: new tab/window, switch/close by handle,
  `window.open`/`target=_blank` become real windows, closing the last
  ends the session.
- Alerts: text/accept/dismiss/send-text on a recording queue with
  full `unhandledPromptBehavior`. Limit: dialogs do not freeze JS
  (engine has no true modal); confirm/prompt return immediately.
- Shadow DOM: open roots findable/clickable, closed =
  `no such shadow root` (as in a real browser).
- File upload: send_keys on `input[type=file]` (multi via `\n`),
  `POST /file` + `se/file` (Selenium LocalFileDetector zip).
- Element screenshot and Print/PDF in render build; explicit
  `unsupported operation` in no-render build.
- Real send_keys (keydown/keyup, special keys), click checks
  displayed/enabled, implicit-wait polling proven (delayed element
  found at 0.82s), delete-all cookies scoped to current page.
- `webSocketUrl: true` fails session creation explicitly (no BiDi).

## Python SDK 0.2.0
- WebDriverWait + expected conditions (presence/visibility/clickable/
  text/title/url/staleness/selected/windows/alert), classified
  timeout exceptions.
- Full By + scoped element find, element refs in execute_script,
  active_element, tag_name.
- Async API (asyncio, commands via to_thread; heartbeat proven
  during an 800ms async script), context managers with real cleanup,
  full W3C error → exception mapping.
- Capture filters (domain/method/status/url/resource_type) client-side
  over real capture; per-session proxy (proven: proxied session seen
  by local proxy, direct session bypassed, dead proxy fails without
  silent fallback); Profile UA/viewport applied and proven,
  locale/timezone refused with UnsupportedOperationException instead
  of being faked. Type hints, full working example.

## Capture
- Engine callbacks verified to expose no request body, no HTTP
  version, no timing split, partial request headers, in any surface
  (callbacks/interception/CDP). HAR now documents these absences
  honestly (`-1` timings, `""` version, comments) instead of
  inventing values.
- Filters (status/classes/exclude, resource types, only_errors),
  per-direction BodyPolicy (limit/drop/unlimited), total-bytes budget
  with oldest eviction, streaming HAR export, import_har /
  export_json / import_json round-trips, stats. Zero new deps.
- Engine now passes resource_type + request_body_known=false into
  capture, so `_resourceType` appears in real session HAR.

## CDP
rapidon-driver exposes no CDP; the engine binary does
(`obscura serve`). Documented in docs/CDP.md, probed live:
44/45 steps pass (Target/Page/Runtime/DOM/Network/Fetch/Emulation/
Input). Only failure: Network.setExtraHTTPHeaders reaches navigation
but not JS fetch(). No Playwright/Puppeteer compatibility claimed.

## Tests (measured, final binaries)
- Selenium Remote 4.55: **34/34 steps** (was 16/16) — measured
  subset, not full compatibility.
- Python SDK: **62 tests, 61 passed, 1 skipped** against the round-3
  render driver (was 27).
- Rust workspace: **54 tests passed** (capture 27, network 14,
  engine 8, webdriver 5; was 27).

## Size before/after (release-dist)
| Binary | Round 2 | Round 3 | Delta |
|---|---:|---:|---:|
| render | 77,794,392 | 77,962,328 | +167,936 (+0.22%) |
| render xz -9 | 27,435,684 | 27,494,680 | +58,996 |
| no-render | 58,076,240 | 58,203,216 | +126,976 (+0.22%) |
| no-render xz -9 | 14,722,620 | 14,759,120 | +36,500 |

Packages (~/workspace): RAPIDON-source-round3.tar.xz 163,780 B;
rapidon-driver-linux-x86_64-norender-round3.tar.xz 14,907,816 B;
rapidon-driver-linux-x86_64-render-round3.tar.xz 27,741,512 B.

## Benchmark (loopback medians, docs/BENCHMARK.md)
Startup ~6.2ms, session ~11ms, goto ~54ms floor, execute ~0.5ms,
find ~1.1ms, capture HAR (30 entries) ~3.1ms, RSS 34-43MiB.
No Selenium/Chrome comparison performed or claimed.

## Remaining limits
Dialogs don't freeze JS; window.open return value is a stub; inline
element rect can be 0x0 (engine layout; displayed/click still work,
element screenshot of such elements raises element-not-interactable);
Actions events are not isTrusted/OS input; no BiDi, no clipboard;
print is raster-backed without headers/footers; capture has no
request bodies/HTTP version/timing split (engine does not expose
them); locale/timezone profiles not applied by engine; Android
engine still blocked on V8 prebuilt; Windows unverified.
Nothing published to GitHub/PyPI.
