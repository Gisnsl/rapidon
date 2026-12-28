# RAPIDON Round 6 — Agent A closure report (H6 Puppeteer)

Date: 2026-12-26. Scope honoured: `crates/rapidon-webdriver/**`,
`benchmarks/puppeteer/**`, the browser-level section of
`tests/round5_k_cdp_matrix.py`, dist binaries, and this file.
`docs/COMPLETION.md` untouched (coordinator flips H6).

## Verdict

**H6 closed as a measured subset.** Real Puppeteer 26.3.0
`puppeteer.connect({browserURL})` against RAPIDON's own CDP
endpoint: **20/20** (`test_puppeteer.mjs`, unmodified), plus a
new browser-context isolation suite **21/21**
(`test_browser_context.mjs`). Playwright `connectOverCDP` still
passes. This is not a claim of full Puppeteer/Chrome
compatibility — only the surfaces the suites exercise.

## What was in the tree, what this round added

When this round started, the browser-level CDP surface was
already present in `crates/rapidon-webdriver/src/cdp.rs`
(comments marked "round 5m, H6", no report on file) and the
prebuilt `target/release/rapidon-driver` already passed
`test_puppeteer.mjs` 20/20. This round verified that surface
end to end, found two real defects by testing browser contexts
through Puppeteer's own API, fixed them, and locked the whole
flow into the CDP matrix:

1. **Phantom page in fresh contexts.** A WebDriver session
   starts with one `about:blank` window, so a context created
   by `Target.createBrowserContext` reported one page before
   any `newPage()` (and `ctx.pages()` returned 2 after one
   `newPage()`). Chrome contexts start empty. Fix: the
   connection layer closes the initial window of a
   context session before registering it.
2. **Zero-window session death.** Closing a session's last
   window ended the session (classic WebDriver semantics), so
   the first `createTarget` inside a fresh context — and
   `browser.newPage()` after closing every default page —
   failed with `no such session`. Fix: sessions created by
   the CDP layer (default context and `createBrowserContext`,
   flagged `rapidon:options.cdpBrowserContext`) survive with
   zero pages until disposed/closed; bound WebDriver sessions
   keep classic last-window-ends-session semantics.

## Browser-level CDP surface (connection layer, `cdp.rs`)

Served on `/cdp` (and the bound `/session/{id}/cdp`) before any
`Target.createTarget`, exactly the sequence Puppeteer runs at
connect:

- `Target.getBrowserContexts` — non-default context ids from
  the server registry (default context omitted, as in Chrome).
- `Target.setDiscoverTargets` / `Target.setAutoAttach` —
  per-connection state, honouring the client's `TargetFilter`.
  Target model is one `tab` target with one `page` child per
  window: Puppeteer 26 auto-attaches tabs at browser level
  (pages excluded by its filter) then the page from the tab
  session; Playwright auto-attaches pages directly. Both flows
  served from the same filter logic.
- `Target.createTarget` — browser level, with or without
  `browserContextId`; creates the default-context session
  lazily on first use. Emits `Target.targetCreated` /
  `Target.attachedToTarget` (and `targetInfoChanged` on
  navigation for discover clients,
  `detachedFromTarget`/`targetDestroyed` on close/dispose).
- `Target.createBrowserContext` / `disposeBrowserContext` —
  each context is a real isolated session (own cookies,
  storage, capture). `proxyServer` is honoured via the
  session proxy; `proxyBypassList` returns an honest
  `-32000` not-supported error.
- `Target.getTargets`, `getTargetInfo`, `attachToTarget`,
  `detachFromTarget`, `closeTarget`, `activateTarget`,
  `Browser.getVersion`, `Browser.setDownloadBehavior`
  (queued until a default session exists), `Browser.close`.

## Measured results (literal)

Against `dist-variants/rapidon-driver-round6a-norender` and
`-render` (release-dist, headless, `DISPLAY` unset), and the
release build where noted:

| Suite | Result |
|---|---|
| `benchmarks/puppeteer/test_puppeteer.mjs` (Puppeteer 26.3.0, unmodified) | **20/20**, `PUPPETEER-OK` (norender + render) |
| `benchmarks/puppeteer/test_browser_context.mjs` (new) | **21/21**, `PUPPETEER-CONTEXT-OK` (norender + render) |
| `tests/round5_f_playwright_test.mjs` (`connectOverCDP`) | **PLAYWRIGHT-OK** (norender + release) |
| `tests/round5_k_cdp_matrix.py` norender | **23/23**; declared=132 probed=132 supported=117 honest-error=15 broken=0 |
| `tests/round5_k_cdp_matrix.py` render (`RAPIDON_EXPECT_RENDER=1`, release) | **23/23**; declared=132 probed=134 supported=121 honest-error=13 broken=0 |
| `tests/round5_h_driver_test.py` norender dist | **59/59** |
| `tests/round5_k_driver_test.py` norender dist | 45 PASS, then **1 FAIL + abort**: `I8 redirect-to-private blocked (proxy session)` — SSRF/proxy area being edited concurrently by another agent (`vendor/obscura/crates/obscura-net`), outside this scope; the abort cascades from that check. Not H6-related: no CDP/context check failed before it. Coordinator should re-run after that agent lands. |

The matrix gained a browser-level section (9 checks): the
Puppeteer connect sequence before any `createTarget`,
`targetCreated`/`attachedToTarget` events, context
create/list/no-phantom-page/createTarget-inside/dispose, and
`Browser.close` closing only its own connection's targets.

Context isolation proven by the new suite: cookie jar and
`localStorage` do not cross between default and created
contexts in either direction, pages are scoped per context,
a fresh context has 0 pages, `ctx.close()` disposes it, the
default context keeps working, and closing every default page
still allows `browser.newPage()`.

## Size (release-dist, xz -9)

| variant | bytes | xz bytes | vs round5h |
|---|---:|---:|---:|
| norender `dist-variants/rapidon-driver-round6a-norender` | 60,230,736 | 15,407,056 | +557,056 / +172,536 |
| render `dist-variants/rapidon-driver-round6a-render` | 79,912,024 | 28,105,336 | +548,864 / +171,424 |

SHA-256 norender `2d017c21…1c20`, render `26ef786a…e143b`.
Growth is **not** attributable to H6 alone: these binaries
were built from a tree other closing agents were editing
concurrently (obscura-net timed transport, crypto, SSRF).
Norender remains the small default; headless throughout.

## Named remaining limits

- **Measured subset only**: connect, pages, evaluate, click,
  type, fetch, second page, browser contexts. Untested
  Puppeteer surfaces (e.g. `page.screenshot` on norender —
  render build only, request interception via Puppeteer API,
  workers, `browser.close()` from Puppeteer itself) are not
  claimed.
- `Browser.close` closes only sessions its own connection
  opened; a pre-existing bound WebDriver session is left
  alive (declared deviation from Chrome, where close kills
  the browser process — RAPIDON's driver process is shared).
- `Target.createBrowserContext` with `proxyBypassList`:
  honest `-32000` error, not implemented.
- Puppeteer `launch()` is out of scope by design: there is no
  Chrome binary; `connect()` to RAPIDON's CDP endpoint is the
  supported path.
- The BiDi `input` event-module gap from `docs/round5-l.md`
  was not in this scope and was not retested.

Suggested COMPLETION.md flip for the coordinator: H6 ✅
(measured Puppeteer 26.3.0 subset, 20/20 + 21/21 context
isolation; limits named above).
