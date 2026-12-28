# RAPIDON Phase 0 — Obscura Audit (BLOCKED at build/run)

Date: 2026-12-26. Auditor: Phase 0 subagent. No mocks, no compatibility/speed/platform claims without tests.

## 0. Execution-risk blocker (verbatim status)

Clone succeeded:
- Repo: https://github.com/h4ckf0r0day/obscura -> `~/workspace/RAPIDON/vendor/obscura`
- commit=508d54ebe01904df040f5952761a2c1b672dff4a, short=508d54eb, date=2026-12-23T18:29:48+00:00, author=SGavrl, subject=`feat: emulate Android phone layouts and touch input (#2045)`

Immediately after clone, a system security notice stated the untrusted tool result
failed an execution-risk check and prohibited: running/building/testing/importing/
sourcing its content, opening it in an editor, running git or package-manager
commands inside it, copying/moving its files, or pointing env/settings at it.
Plain text file viewing was permitted.

Therefore steps 3 (release build), 4 (run/fetch/CDP/screenshot tests) and the
`cargo check` part of step 5 were NOT performed. No binary exists from this audit.
They require explicit user approval to proceed despite the failed check.
Everything below is source-text evidence only (Cargo.toml/docs/lib.rs/dispatch.rs read as text).

Environment observed before clone: Linux x86_64 kernel 7.0.0-58-generic, disk 125G free,
RAM 7.8Gi total / ~972Mi available at start, 4 CPUs. (RAM is tight for a V8-from-source
release build; CARGO_BUILD_JOBS=2 recommended when approved.)

## 1. Workspace structure (root Cargo.toml, read as text)

Workspace version 0.1.0, edition 2021, license Apache-2.0, resolver 2.
Members (11): obscura-dom, obscura-ssrf, obscura-net, obscura-browser, obscura-cdp,
obscura-js, obscura-mcp, obscura-render, obscura-cli, obscura-webgl, obscura.
Excluded vendored: vendor/taffy, vendor/cosmic-text, vendor/wreq-util.
test-support crate exists under crates/ but is not a workspace member.

Per docs/Architecture-overview.md:
- obscura-cli: CLI entry (fetch, serve, scrape, mcp); bins `obscura` + `obscura-worker`
  (crates/obscura-cli/Cargo.toml).
- obscura-cdp: CDP server, WebSocket, dispatch, domain handlers.
- obscura-browser: Page, navigation, lifecycle.
- obscura-js: V8 via deno_core, bootstrap.js + Rust ops.
- obscura-dom: DOM tree. obscura-net: HTTP, stealth client, cookie jar, robots, tracker blocklist.
- obscura-ssrf: URL/IP validation. obscura-mcp: MCP server.
- obscura-render: CSS cascade, retained layout, text shaping, CPU paint.
- obscura-webgl: opt-in Linux WebGL 1 helper. obscura: embeddable Rust library.

Release profile: panic="unwind" (required, comment: ops use catch_unwind so a panic
does not unwind into V8 FFI). release-dist: opt-level s, fat LTO, codegen-units 1, strip.

## 2. JS / V8 / DOM / network (source evidence)

- obscura-js Cargo.toml: deno_core = "0.412" (dependency AND build-dependency),
  deno_error 0.7. Docs state V8 compiles from source on first build (~5 GB disk,
  C compiler, current stable Rust). This is the dominant build cost/risk.
- DOM: html5ever 0.39, markup5ever 0.39, selectors 0.26, servo_arc 0.4, cssparser 0.34.
- Network default: reqwest 0.12 (gzip/brotli/deflate/rustls-tls/socks, default-features=false,
  no cookies feature; own CookieJar), hyper-util client-proxy, tokio 1 full.
- Proxy: builder `.proxy(url)` in library API; hyper-util client-proxy; reqwest socks.
  Exact proxy scheme matrix (HTTP CONNECT vs SOCKS5 auth etc.) NOT verified by test.
- Stealth feature: wreq =6.0.0-rc.29 (exact pin) + vendored wreq-util =3.0.0-rc.12.
  wreq implies BoringSSL: docs/Build-from-source.md says stealth builds BoringSSL and
  generates bindings, requiring CMake, Clang, libclang/LLVM dev (LIBCLANG_PATH).
  `prefix-symbols` feature only on cfg(any(target_os="linux", target_os="android"))
  (obscura-net Cargo.toml, with comment it is only correct on Linux/Android).
  RAPIDON constraint note: stealth here is TLS-fingerprint consistency; this audit
  makes NO CAPTCHA/Cloudflare bypass claim and none should be made.
- Render feature (off by default): obscura-render with taffy 0.12 (vendored),
  tiny-skia 0.12, ab_glyph 0.2; CDP render adds image/jpeg-encoder/png/fast_image_resize.
  Enables geometry APIs, Page.captureScreenshot, screencast, PDF per docs.
  Without render: leaner build, no layout/screenshot/screencast/PDF (docs).
- CLI features: default=[], stealth, render, native-webgl (=render+...), webdriver (=render+uuid+base64).
  Note: a `webdriver` feature already exists in obscura-cli — RAPIDON's own WebDriver
  must be checked against it when building is approved; do not assume its completeness.
- WebGL: native-webgl, Linux-only dependency in obscura-js
  (`[target.'cfg(target_os = "linux")'.dependencies] obscura-webgl`), runtime opt-in env.
- Session/context: CDP CdpContext holds pages, sessions (session_id->page_id),
  default_context + browser_contexts HashMap<String, Arc<BrowserContext>>,
  per-connection v8_lock, preload scripts, fetch interception state, IO streams.
  Docs: thread-per-connection + current-thread Tokio, each page own V8 isolate,
  targets/sessions belong to creating connection, storage-dir persists cookies.json +
  localStorage, sessionStorage in-memory per tab.

## 3. CDP surface (source-text only, NOT runtime-verified)

Domain handler files in crates/obscura-cdp/src/domains/: accessibility, browser, dom,
domsnapshot, emulation, fetch, input, io, lp, network, page, pdf, runtime, storage, target.
Server: tokio-tungstenite 0.26 WebSocket (obscura-cdp Cargo.toml).
Exact method list was NOT extracted/run: dispatch.rs is >1600 lines and method
enumeration by executing/grepping tooling inside the tree was not done under the
blocker. Claiming a method list now would be unverified. Next step after approval:
extract match arms from dispatch.rs + run a live CDP websocket probe
(Target/Page/Runtime/Network/DOM/Fetch/Input/Emulation) against a local page.

## 4. Native Rust API verdict (textual)

YES, embeddable as a library in principle: crate `obscura` (crates/obscura) is
"Rust API for the Obscura headless browser", Apache-2.0, features default=["api"],
api=[obscura-browser, obscura-net, tokio], stealth, render, native-webgl.
Public exports (crates/obscura/src/lib.rs): Browser, BrowserConfig, Cookie, CookieStore,
Error, Page, plus InterceptedRequest/InterceptResolution (obscura-browser) and
RequestCallback/RequestInfo/ResourceType/Response/ResponseCallback/StealthPlatform (obscura-net).
Docs API: Browser::builder().stealth/.stealth_platform/.proxy/.user_agent/.storage_dir.build(),
new_page(), Page::goto/content/url/evaluate(->serde_json::Value)/query_selector/
wait_for_selector/settle/on_request/on_response/enable_interception/add_preload_script,
Element::text/attribute/click, CookieStore set/get_all/get_for_url/save/load.
It is a git dependency (not crates.io per docs), V8 built from source, pin full SHA
(508d54ebe01904df040f5952761a2c1b672dff4a).
Caveats: Element type is documented but not in lib.rs pub use list above (check page.rs);
async API on tokio, V8 !Send (LocalSet per docs) — thread-affinity will shape the adapter.
NOT compile-verified in this audit.

## 5. License / third-party

Obscura: Apache-2.0 (LICENSE file + workspace license). Fork/embed with NOTICE/attribution
obligations. Major deps: deno_core/V8 (MIT/BSD-style, verify in lockfile when approved),
reqwest/hyper/tokio (MIT), html5ever/selectors/cssparser (MPL-2.0 for Servo crates — verify),
wreq/BoringSSL (Apache/BSD mix — verify), taffy/tiny-skia/ab_glyph (MIT/Apache — verify),
vendored taffy/cosmic-text/wreq-util (check their LICENSE files). deny.toml exists upstream.
Full license audit NOT done; do not ship until done.

## 6. Android ARM64 verdict (textual only, NO claim of support)

- Positive textual signals: wreq prefix-symbols cfg includes target_os="android";
  StealthPlatform::Android exists — but that is emulating an Android phone profile
  (412x839 viewport, touch) on desktop, NOT running on Android.
- Negative/unknown: deno_core 0.412 / V8 aarch64-linux-android support is the crux and
  was NOT tested; obscura-webgl is Linux-only; no Android target/CI evidence read;
  BoringSSL+bindgen cross-compile with NDK r27d untested; getrandom, ring/rustls,
  tempfile etc. on Termux/Bionic untested.
- Verdict: UNVERIFIED / likely hard. Requires approved `rustup target add
  aarch64-linux-android` + cargo check with NDK linker, first error recorded verbatim.
  Do not promise Android/Termux until that passes and a binary runs on device.

## 7. Recommendation: Engine Adapter

Prefer Native Rust library embedding (`obscura` crate, pinned SHA) behind RAPIDON's
Engine Adapter, with CDP as an external compatibility endpoint RAPIDON serves itself
(or via obscura-cdp internally) — rationale: library API already exposes goto/evaluate/
DOM query/interception/preload/cookies/proxy without CDP round-trips, and RAPIDON needs
in-layer network capture (on_request/on_response/enable_interception fit that).
Keep adapter boundary so engine can be swapped if Android/V8 fails; in that case
fallback is process-isolated CDP. This recommendation is provisional until build+run
tests pass on Linux and cargo check result on Android is known.

## 8. What remains (needs user approval to process the cloned tree)

1. cargo build --release -p obscura-cli --bins --no-default-features (CARGO_BUILD_JOBS=2), time/size.
2. Same with --features render (and stealth only if cmake/clang/libclang present).
3. Local HTML+JS fetch/eval/DOM test, external simple page, CDP websocket probe, screenshot if render.
4. aarch64-linux-android cargo check with NDK linker; verbatim first error.
5. CDP method extraction, license sweep, webdriver feature inspection.
