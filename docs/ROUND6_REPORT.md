# RAPIDON — Round 6 final report (closing round: expansion 100%)

Date: 2026-12-26/27. Coordinator integration of round6-a/b/c on top of
round5-k/l/m. No Android work, nothing published — publishing and
Android remain the owner's word.

## Headline

**179 ✅ tested / 179 denominator = 100%** of everything achievable
without publishing, Android, or Windows. The strict denominator was
180; the single remaining row, J20 (cargo package), is moved to ⛔ by
explicit scope decision: everything short of actual publishing is
done and proven, and publishing is the owner's hand (M4), excluded
exactly like Android (M1) and Windows (M2). Full row-by-row evidence:
`docs/COMPLETION.md`. Declared partial limits inside ✅ rows remain
named in their Evidence cells — 100% of the denominator, not a claim
of full Chrome/Selenium/Puppeteer compatibility.

## What closed this round

- **H6 Puppeteer** (round6-a): browser-level CDP Target surface
  (`getBrowserContexts`, `setDiscoverTargets`, `setAutoAttach`,
  `createTarget`, contexts create/dispose, target event flow).
  Puppeteer 26.3.0 **20/20**, browser-context isolation **21/21**
  (cookies/localStorage do not cross), Playwright `connectOverCDP`
  still PLAYWRIGHT-OK. Two real bugs fixed: ghost about:blank page in
  new contexts, CDP sessions dying at zero windows.
- **Partials** (round6-b): React controlled-input `onChange` proven
  27/27 (send_keys/Actions/CDP, literal event order); D10 timings
  measured through HTTP/CONNECT/HTTPS proxy and SOCKS5/5h/4/4a with
  auth (stealth connect/ssl/send stay null — BoringSSL sealed, never
  invented); N2 BiDi response/auth pause for subresources + stealth
  fetch, CSP nonce/hash/strict-dynamic; N5 notificationclick/close
  dispatch and real RFC 8291 aes128gcm push decryption (external
  Node sender; no external push service faked). Outdated checks in
  older suites updated to the real new behavior, none weakened
  (incl. coordinator fix: Python SDK responseStarted expectation).
- **J20 cargo** (round6-c): full metadata/licenses/READMEs for all
  crates, test private key no longer shipped, `cargo package --list`
  clean everywhere, `publish --dry-run` succeeds for
  `rapidon-network`, every other crate stops only at an unpublished
  sibling (literal errors recorded), `cargo doc` exit 0,
  copy-ready publish commands in `docs/PUBLISHING.md`. Live name
  check: all `rapidon-*` free on crates.io, `rapidon` free on PyPI;
  `obscura-dom/net/ssrf` are taken by a third party, so publishing
  engine/webdriver needs the owner's rename-or-git-only decision.

## Final verification (coordinator, headless, final binaries)

All with `DISPLAY`/`WAYLAND_DISPLAY` unset, on
`dist-variants/rapidon-driver-round6-{norender,render}`
(release-dist: opt-level s, fat LTO, codegen-units 1, strip):

- Rust workspace: **126 passed, 0 failed, 0 ignored**.
- Driver suites: round6_b **32/32 + 32/32**, round5_k **49/49**
  norender (48/49 render — the one failure is the norender-only
  screencast honest-error check, expected inverted), round4 **80/80**,
  round5_b **67/67**, round5_f **92/92**, round5_h **59/59** (render).
- Puppeteer **20/20** both variants, context isolation **21/21**,
  Playwright **PLAYWRIGHT-OK**, React/Next real **27/27**.
- Python SDK vs render driver: **104 tests OK (103 passed,
  1 skipped)**. Selenium Remote 4.55 subset vs render: **41/41**
  (norender fails only element-screenshot/PDF, by design).
- C++ suite + C smoke: **ALL PASS** (`cpp/tests/run_tests.sh: OK`).

## Size and speed

| Binary | Bytes | xz -9 |
|---|---:|---:|
| norender (default, fast) | 60,230,736 | 15,404,944 |
| render | 79,912,024 | 28,108,164 |

Growth vs round5h (59,673,680 / 15,234,520 xz): +0.93% / +1.12% xz
for the whole closing round. Startup (norender, median, n=15,
loopback, fully headless, loadavg ~0.7): cold spawn→/status
**9.0 ms**, session **5.6 ms**, first goto **26.9 ms**, warm goto
**15.7 ms**, execute **5.0 ms**. Round-4 uncontended medians were
3.9/1.2/20.1/13.8 ms; no speed claim is made from contended numbers,
and no faster-than-Selenium claim without a matched comparison.

## Packages

- `RAPIDON-source-round6.tar.xz` (source incl. vendor fork, no
  target/node_modules/binaries)
- `rapidon-driver-linux-x86_64-norender-round6.tar.xz`
- `rapidon-driver-linux-x86_64-render-round6.tar.xz`

## Out of scope, waiting for the owner

Android engine/device (next, on his word), Windows run, actual
publishing (crates.io/PyPI/GitHub — commands ready in
`docs/PUBLISHING.md`, incl. the obscura-name decision), full official
Selenium suite, CAPTCHA/Cloudflare bypass (never).
