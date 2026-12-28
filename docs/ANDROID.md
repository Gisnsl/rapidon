# Android ARM64 — UPDATE 2026-12-27 (Round 7 + owner device run)

V8 was built from source for aarch64-linux-android; rapidon-driver
norender (53.5 MB, xz 12.1 MB) and render (72.4 MB, xz 24.5 MB) build
and pass 20/20 under qemu+Bionic. See docs/ROUND7_REPORT.md and
docs/round7-a.md.

**Real-device evidence (owner, 2026-12-27, Termux on his phone):**
he downloaded the Termux norender package
(`rapidon-termux-arm64-norender.tar.xz`, 13,244,844 B, SHA-256
`a4b5c7867439bb7d9ffe8f3b84e9ab3665cb0409bf9daacf851f0dc5f8ebd878`;
render package `rapidon-termux-arm64-render.tar.xz`, 26,019,844 B,
SHA-256 `6a80df851931530c70a6166c7768561d9412be7a2c44b02516c90e24e828a62a`)
and ran on-device: `rapidon-http --help` and `rapidon-driver --help`
both correct, an HTTPS request over HTTP/2, and WebDriver session
creation. That is the extent of the device proof — no full
status→goto→find→click→screenshot→quit smoke, no render-variant
device run, and no on-device timings have been recorded yet; do not
claim more than the four items above.
The 2026-12-26 attempt below is kept as history.

---

# Android ARM64 — cross-compile attempt (2026-12-26)

Measured attempt, not a support claim. **The browser engine does not
build for Android today** because its V8 dependency publishes no
Android prebuilt archive. RAPIDON's own HTTP/capture layers do
cross-compile, and the HTTP layer was built, linked and **run** for
aarch64 Android under qemu + a real Bionic runtime (emulation, not a
device).

## Toolchain used

- Rust 1.100.0, target `aarch64-linux-android`
  (`rustup target add aarch64-linux-android`; first download timed
  out with a 0-byte partial, retry succeeded).
- Android NDK r27d (27.3.13750724), API 24 clang as linker/CC/CXX:
  `aarch64-linux-android24-clang{,++}`, `llvm-ar`, `llvm-ranlib`
  via `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER`,
  `CC_aarch64_linux_android`, `CXX_aarch64_linux_android`,
  `AR_aarch64_linux_android`. `CARGO_BUILD_JOBS=2`.
- No RAPIDON source was modified for this attempt.

## Stage results (in order)

| Stage | Command | Result |
|---|---|---|
| 1 | `cargo check -p rapidon-network --target aarch64-linux-android` | ✅ pass, 57 s |
| 2 | `cargo check -p rapidon-capture --target aarch64-linux-android` | ✅ pass, 1.9 s |
| 3 | `cargo check -p rapidon-engine --no-default-features --target aarch64-linux-android` | ❌ exit 101, `v8` build script (below) |
| 4 | `cargo check -p rapidon-engine --target aarch64-linux-android` (render) | ❌ exit 101, identical `v8` failure |

Stage 3 first run hit a 900 s timeout while unrelated jobs were
still compiling on this 1.5-CPU VM after the `v8` failure; the
re-run with warm caches failed cleanly in 25 s (render: 23 s) with
the same error. The blocker is not render, layout or RAPIDON code.

## The exact blocker

`rapidon-engine` → `obscura-browser` → `obscura-js` →
`deno_core 0.412` → `v8 150.4.0`. The `v8` crate build script
downloads a prebuilt static V8 archive per target; none is
published for Android:

```
error: failed to run custom build command for `v8 v150.4.0`
  static lib URL: https://github.com/denoland/rusty_v8/releases/download/v150.4.0/librusty_v8_simdutf_release_aarch64-linux-android.a.gz
  Downloading https://github.com/denoland/rusty_v8/releases/download/v150.4.0/librusty_v8_simdutf_release_aarch64-linux-android.a.gz...
  HTTP Error 404: Not Found
  thread 'main' panicked at .../v8-150.4.0/build.rs:852:5:
  Failed to download V8 prebuilt archive from https://github.com/denoland/rusty_v8/releases/download/v150.4.0/librusty_v8_simdutf_release_aarch64-linux-android.a.gz
  This is usually because no prebuilt archive is published for your target, in which case you should compile V8 from source by setting V8_FROM_SOURCE=1.
```

Verified independently with `curl -I` on the rusty_v8 v150.4.0
release: both `librusty_v8_simdutf_release_aarch64-linux-android.a.gz`
and the non-simdutf `librusty_v8_release_aarch64-linux-android.a.gz`
return **404**, while the `aarch64-unknown-linux-gnu` archives
return 200. So disabling simdutf would not help; there is simply no
Android archive in this release. (Note: `deno_core` enables
`v8/simdutf` unconditionally.)

`V8_FROM_SOURCE=1` was **not** attempted: it needs GN/Ninja/
depot_tools (none installed here) and a full V8 cross-build for
Android, which on this VM is a multi-hour job with its own Android
toolchain requirements. That is a deliberate, documented stop, not
a silent skip.

## What does work for Android today

`rapidon-network` was fully built and linked for Android
(release-dist profile: opt-level=s, fat LTO, strip), using the
`bench` example as the linkable binary:

```
cargo build --profile release-dist -p rapidon-network --example bench \
  --target aarch64-linux-android      # 1m59s, exit 0
target/aarch64-linux-android/release-dist/examples/bench
  2,741,464 bytes, ELF 64-bit LSB pie executable, ARM aarch64,
  dynamically linked, interpreter /system/bin/linker64, stripped
```

And it **ran** under qemu-aarch64 with the real Android 35 Bionic
sysroot from `~/workspace/chromium-termux/harness/` (host symlinks
`/system`, `/apex`, `/linkerconfig` created for the run and removed
afterwards, per that harness's documented method):

```
$ qemu-aarch64 -L <harness>/sysroot \
    target/aarch64-linux-android/release-dist/examples/bench 200 10
linker: Warning: failed to find generated linker configuration from "/linkerconfig/ld.config.txt"
rapidon-network local bench: 200 requests, concurrency 10, elapsed 0.107s, 1863 req/s, 0.54 ms/req avg
exit 0
```

That is 200 real HTTP requests through reqwest+rustls/ring on
Bionic aarch64. The req/s figure is qemu emulation speed, **not**
device performance. `rapidon-capture` is check-verified only (it is
a library with no binary of its own).

## Practical alternatives, in order

1. **HTTP/capture-only on Termux now**: `rapidon-network` +
   `rapidon-capture` cross-compile today (2.7 MB example binary);
   a small Termux HTTP-automation binary on top of them is buildable
   without V8. No browser/JS/WebDriver in that variant — say so
   plainly if shipped.
2. **Build V8 from source for Android** (`V8_FROM_SOURCE=1` with
   depot_tools/GN/Ninja and the NDK): the only path to the full
   engine on Android with the current dependency stack. Needs a
   dedicated round and a much bigger build budget; success is not
   guaranteed until measured (deno_core's Android support is not
   something this attempt verified).
3. **Wait for / pin a deno_core+v8 release that publishes an
   Android archive**, then re-run stages 3–4 unchanged.
4. Building on the device itself (Termux `cargo build`) hits the
   same missing-archive wall for the engine; it only helps option 1.

## Not verified

- No physical Android device run of anything RAPIDON.
- No `rapidon-driver` Android binary exists (engine blocked above),
  so no `--version`/`--help`/session test on Android was possible.
- TLS to a real HTTPS endpoint from the Android binary (the qemu
  run was loopback HTTP; rustls+ring linked and loaded, certificates
  were not exercised).
- Windows: untouched by this attempt.
