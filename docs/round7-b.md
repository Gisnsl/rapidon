# RAPIDON Android round 7-b — Termux practical package (HTTP/capture + Python SDK)

Date: 2026-12-27. Agent B, in parallel with the V8-from-source attempt
(agent A). Nothing published. Engine/driver code untouched (read-only);
the only source changes are the new CLI binary and one dependency line
in `rapidon-capture` (below).

## What was built

### 1. `rapidon-http` CLI (new, real)

`crates/rapidon-capture/src/bin/rapidon-http.rs` — a curl-shaped CLI on
the real `rapidon-network` client wired to the real `rapidon-capture`
store via `client_with_capture`. No mocks, no browser/JS/WebDriver
(honest scope while V8 has no Android prebuilt, see `docs/ANDROID.md`).

Features: GET/POST/PUT/DELETE/HEAD/custom `-X`; `-H` headers,
`--query`; `-d/--data/--data-binary @file|@-`, `--json`, multipart
`-F name=value` / `-F name=@file`; `-A` user-agent; `-i/-I` header
printing; `--proxy` http/https/socks5/socks5h with auth and **no
silent direct fallback** (dead proxy = exit 1, proven); `--timeout`,
`--connect-timeout`, `--max-redirs`, `--cacert` (extra root CA,
verification always on), `--no-compression`, `--repeat`; cookies via
`-b` and Netscape-format `-c` jar (load before, save Set-Cookie
after); `--har` HAR 1.2 export of every request; `-o/--output-dir`;
`-s`, `--fail` (exit 22 on status ≥ 400). Multiple URLs share one
client (cookies + pool) and one HAR file. Status line (status,
HTTP version, bytes, ms) on stderr, body on stdout. Env:
`RAPIDON_PROXY/TIMEOUT/USER_AGENT/HAR/COOKIE_JAR` (flags override);
ambient `HTTP_PROXY` deliberately ignored by the network layer.
`current_thread` tokio runtime for smallest/fastest cold start.

Source change besides the new file: `tokio` (rt/time/net) added to
`rapidon-capture` dependencies for the binary's runtime — already in
the tree via `rapidon-network`, no new transitive dependency.

### 2. Android build + qemu/Bionic proof

Built with NDK r27d, API 24 clang linker/CC, separate
`CARGO_TARGET_DIR=target-b7` (agent A building in parallel):

```
cargo build --profile release-dist -p rapidon-capture \
  --bin rapidon-http --target aarch64-linux-android   # 4m26s, exit 0
rapidon-http: 2,839,904 bytes (xz 1,177,144; gzip 1,503,809)
ELF 64-bit LSB pie, ARM aarch64, interpreter /system/bin/linker64, stripped
DT_NEEDED: libdl.so, libc.so   (Android system libraries only)
```

Run under `qemu-aarch64-static` 7.2.0 + the real Android 35 Bionic
sysroot in `~/workspace/chromium-termux/harness/` against a local
Python test server (echo/set-cookie/gzip/redirect/404/HTTP-proxy
endpoints). All passed on the Android binary:

- `--version`, GET with header+query, POST `--json` — 200, exact echo.
- Cookies: `set-cookie` then `echo` in one run carried
  `session=abc123`; jar file written in Netscape format and reloaded
  in a second run.
- Proxy: `--proxy http://127.0.0.1:18080` to `127.0.0.2` returned the
  proxy's `X-Via-Proxy` marker; dead proxy (`127.0.0.1:9`) exited 1
  with a connection error — no direct fallback.
- `--har`: 2 exchanges exported, valid HAR JSON, creator
  `RAPIDON 0.1.0`, statuses [200, 200] (incl. gzip endpoint).
- `--fail` on 404 → exit 22. `-I` HEAD → headers, 0-byte body.
- **HTTPS on the Android binary**: local TLS origin with the repo's
  test CA — with `--cacert test-ca-cert.pem` → 200 `{"tls": true}`;
  without it → verification failure, exit 1. This closes the
  "TLS from the Android binary" unverified row in `docs/ANDROID.md`
  for a local CA (public-web TLS still needs a device/real network).
- Cold start under qemu: `--version` 476–603 ms — **emulation speed,
  not a device number.** Per-request times in the log (2–200 ms) are
  likewise qemu figures.

The same CLI test set also passed on the host (x86_64 debug build),
including multipart file upload.

### 3. Python SDK on Termux

`python/` already has an honest dual backend: `native` (PyO3
`rapidon._native`) when importable, else labelled `stdlib` (urllib).
`python-native/` is HTTP+capture only — no V8 — so it is
Android-buildable in principle. Both paths were prepared:

**a) Pure-Python wheel (works today, proven).**
`rapidon-0.5.0-py3-none-any.whl`, 60,206 bytes, built from
`python/rapidon/` (17 files). Installed into a
clean venv with `pip install --no-index` and exercised against the
local server: `native_available: False`, `backend: stdlib`, GET 200.
Direct source-tree test also passed: GET with header, POST JSON,
cookie carried across requests, gzip decoded. Limits of stdlib
backend (documented in README): no SOCKS (raises, never goes
direct), no in-Python HAR capture (`Session(capture=True)` requires
native) — HAR is available via `rapidon-http --har`.

**b) Native extension cross-built for Android (built, not device-run).**

```
PYO3_CROSS_PYTHON_VERSION=3.13 RUSTFLAGS="-L /tmp/pystub" \
cargo build --profile release-dist -p rapidon-native \
  --target aarch64-linux-android
```

First attempt failed at link: `ld.lld: error: unable to find library
-lpython3.13` (PyO3 Android linking expects a libpython to link
against). A stub `libpython3.13.so` (SONAME only) on the link path
satisfied the linker; `--as-needed` then dropped it, so the result
has `DT_NEEDED: libdl.so, libm.so, libc.so` only, exports
`PyInit__native`, and leaves 85 undefined `Py*` symbols to resolve
from the host Termux Python process at import (abi3-py39). Size
2,983,744 bytes. Shipped optionally as `native/_native.abi3.so` with
`install-native.sh`, which copies it into the installed package,
proves the import, and **removes itself on failure** (stdlib backend
keeps working). Import on a real Termux Python is **UNVERIFIED** —
no Android Python exists in this VM/harness; the script is the
on-device proof. If it fails there, the documented fallback paths
are: build on-device (`pkg install rust python`, `pip install
maturin`, `maturin develop` in `python/`) or stay on stdlib +
`rapidon-http` for capture/SOCKS.

### 4. Termux package: `dist-android/`

```
dist-android/
  rapidon-http                        2,839,904 B  aarch64, API 24+
  rapidon-0.5.0-py3-none-any.whl         60,206 B  pure-Python SDK
  native/_native.abi3.so              2,983,744 B  optional, unverified on device
  install.sh                                     binary + SDK install
  install-native.sh                              optional native, self-testing
  README.md                                      Arabic + English, step-by-step
  LIBS.txt                                       DT_NEEDED inventory
  SHA256SUMS
```

`install.sh` copies the binary to `$PREFIX/bin`, chmods, runs
`--version` as proof, and pip-installs the wheel if `python3`
exists. README covers unpack → install → use, env vars, the
no-ambient-proxy rule, and the honest no-browser limit, in Arabic
and English. A `rapidon-termux-arm64.tar.gz` tarball of this
directory is the delivery form named in the README; creating it is
left to the coordinator's packaging step.

## Limits / unverified

- No physical Android device run of anything here; qemu+Bionic only.
- `_native.abi3.so` import under Termux Python: UNVERIFIED (above).
- Public-internet HTTPS from the Android binary: UNVERIFIED (local
  CA proven; webpki roots are compiled in).
- Cookie jar file: redirects collapse to the final exchange in the
  network layer, so intermediate `Set-Cookie` headers live in the
  in-run jar but cannot be written to the jar file (documented in
  code).
- HTTP/3 not in this build (feature off by default, as measured in
  round 5-d); requesting it errors explicitly in the library.
- Sizes: binary 2.84 MB (1.18 MB xz), optional native .so 2.98 MB,
  wheel 60 KB. The binary alone is the small, fast, headless core.
