# RAPIDON packaging 2026-12-28 — Android ARM64 + Windows x86_64

Built from the current source (after the 2026-12-28 stabilization
round), render + norender, profile `release-dist` (opt-level s, fat
LTO, codegen-units 1). Outputs in
`release-2026-12-28/staging/{android,windows}/{render,norender}/`.
Nothing published. Build/test logs and scripts:
`target-packaging-2026-12-28/` (separate `CARGO_TARGET_DIR` per
platform: `android-target/`, `windows-target/`; the shared `target/`
was only read, for the prebuilt/from-source V8 archives below).

Common environment: `RUSTUP_HOME=~/workspace/tools/rustup`,
`CARGO_HOME=~/workspace/tools/cargo`, PATH starts with
`~/workspace/tools/cargo/bin`, `ulimit -v unlimited`,
`CARGO_INCREMENTAL=0`, `TMPDIR` on disk. Builds used
`--config 'profile.release-dist.strip=false'` so strip could be done
explicitly per platform and measured before/after (the profile
normally strips itself).

## Results

| Binary | Before strip | After strip | SHA-256 (staged) |
|---|---:|---:|---|
| android/render/rapidon-driver | 98,791,824 | **73,333,792** | `e16ebe078831b9b638fdae905c34c43633f3d24467e262fe79e9401800f68687` |
| android/norender/rapidon-driver | 78,497,144 | **54,426,656** | `869f67b6071b239bcf528bf3d776b7549551970007f67bf2283edaae7fdf4291` |
| windows/render/rapidon-driver.exe | 77,181,952 | **77,181,952** | `d2e398bf7df927e117541a75c3751208f389721ae1413f40ab21179f326c42cf` |
| windows/norender/rapidon-driver.exe | 56,835,584 | **56,835,584** | `8e6cb92945a0ded03e09623537da9f8e40ead81400b2ddddda2f9a26ec42344f` |

Windows strip is a measured no-op: lld-link emits no COFF symbol
table (`SymbolCount: 0`, debug info lives in the separate `.pdb`,
not staged), so `llvm-strip` (llvm-23) left both files byte-identical
(same size, same SHA-256 before/after). Android strip used the NDK
r27d `llvm-strip`; ELF LOAD segment alignment was verified unchanged
after strip (alignments 0x1000/0x4000/0x1000/0x4000 before and after,
i.e. max 16 KiB), then both binaries were executed (below).

## Android ARM64

Recipe from `docs/round7-a.md` / `docs/ANDROID.md`, with V8 reused
instead of rebuilt:

- The from-source `librusty_v8.a` (151,201,602 B, SHA-256
  `1a246df5dd366c1e4d0a517c6b5732817c06a06dc786859040c046cbf87ac5cd`,
  exactly the round7-a archive) was copied read-only from
  `target/aarch64-linux-android/release-dist/build/gn_out/obj/` into
  the separate target dir at the path the `v8` crate's build script
  checks (`<target>/aarch64-linux-android/release-dist/build/gn_out/obj/librusty_v8.a`),
  together with a `librusty_v8.sum` containing the would-be prebuilt
  URL (`.../librusty_v8_simdutf_release_aarch64-linux-android.a.gz`).
  The build script treats a matching `.sum` as "already downloaded"
  and returns without network or a GN/Ninja V8 rebuild. Note the URL
  is fictional (no Android prebuilt exists upstream, HTTP 404 per
  docs/ANDROID.md) — it is only a cache key; the archive bytes are
  the genuine round7 from-source build, hash-verified above.
- `RUSTY_V8_SRC_BINDING_PATH` pointed at a copy of the bindgen output
  from that same from-source build
  (`target/aarch64-linux-android/release-dist/build/gn_out/src_binding.rs`,
  SHA-256 `ad5715b2b36ba73a85faba2bfb390575cdfe1b0e7d782da85f1e46dce5adb395`),
  because the crate ships no `gen/src_binding_*_aarch64-linux-android.rs`.
  This env also applies to the host build-dependency instance of the
  v8 crate; it compiled and linked fine there (same binding.hpp API,
  no pointer-compression/sandbox), and the host archive was likewise
  pre-seeded from `target/release-dist/build/gn_out/obj/` with its
  real `.sum`, so no downloads happened at all.
- Linker/CC/CXX/AR/RANLIB: NDK r27d API-24 clang
  (`aarch64-linux-android24-clang{,++}`, `llvm-ar`, `llvm-ranlib`),
  plus `-C link-arg=<NDK>/libclang_rt.builtins-aarch64-android.a`
  for `__clear_cache` (round7-a). No `V8_FROM_SOURCE`.
- Commands:
  `cargo build --profile release-dist -p rapidon-webdriver --target aarch64-linux-android -j 1 --config 'profile.release-dist.strip=false'`
  and the same with `--no-default-features` for norender.
- OOM note: the first attempts (13:13–14:47 UTC, `-j 2`, several
  platform workers building in parallel on this 8 GB VM) had both
  final fat-LTO rustc processes SIGKILLed by the OOM killer
  (exit 101, all dependency crates cached). Retried at `-j 1` when
  ~4.9 GB was available: render finished in 7m28s, norender in
  3m44s, both exit 0. Logs: `logs/android-build.log`,
  `logs/android-retry.log`.
- Both: `ELF 64-bit LSB pie executable, ARM aarch64, dynamically
  linked, interpreter /system/bin/linker64, stripped`.
  DT_NEEDED (complete, both): `libdl.so`, `liblog.so`, `libm.so`,
  `libc.so` — no `libc++_shared`, no RUNPATH/RPATH. API floor 24.

### Android test (after strip, qemu+Bionic)

`python3 tests/android_harness_test.py <staged binary>` —
qemu-aarch64 `-cpu cortex-a76`, Android 35 Bionic sysroot from
`~/workspace/chromium-termux/harness/sysroot`:

- norender: **20/20** (`RESULT 20/20 (ANDROID/qemu)`,
  cold_open 0.320 s, session 0.056 s, goto+JS 2.886 s — emulation
  timings, not device performance). Log
  `logs/android-harness-norender.log`.
- render: **20/20** (cold_open 0.219 s, session 0.042 s,
  goto+JS 2.772 s). Log `logs/android-harness-render.log`.

Covered: /status (`os.name == "android"`), session create, goto /js
+ title, execute JS (arithmetic + DOM), click + JS mutation,
goto /elements, clear, send_keys + value readback, counter click,
network capture, HAR 1.2, session delete, driver still ready,
SIGTERM exit 0.

## Windows x86_64

Recipe from `docs/round8-windows.md`: target
`x86_64-pc-windows-msvc` via cargo-xwin 0.25.0 (binary copied from
`target/round8-windows/tools/bin/`; the 1.2 GB MSVC CRT/SDK
`xwin-cache` was copied, not shared, into
`target-packaging-2026-12-28/xwin-cache`, `XWIN_CACHE_DIR` pointing
there; llvm-23 clang-cl/lld-link on PATH). The official rusty_v8
MSVC prebuilt (`rusty_v8.lib`, 222,067,788 B) and the host archive
were pre-seeded into the separate target dir with their real `.sum`
files, same mechanism as Android, so no downloads happened.

- Commands:
  `cargo xwin build --target x86_64-pc-windows-msvc --profile release-dist -p rapidon-webdriver --no-default-features -j 1 --config 'profile.release-dist.strip=false'`
  (norender, 9m29s) and without `--no-default-features` (render,
  9m23s). Both exit 0. Log: `logs/windows-build.log`.
- Both: `PE32+ executable (console) x86-64, for MS Windows`,
  subsystem 6.0, unsigned. 22 imported DLLs, identical both
  variants; all in-box on Windows 10/11 except `VCRUNTIME140.dll` +
  `VCRUNTIME140_1.dll` (VC++ Redistributable 2015–2022 x64,
  https://aka.ms/vs/17/release/vc_redist.x64.exe) — same as round 8.

### Windows test (after strip, Wine)

Wine is present: `wine-9.0 (Ubuntu 9.0~repack-4build3)`
(`/usr/bin/wine`; no `wine64` binary). Prefix in
`target-packaging-2026-12-28/wine-prefix` (not /tmp, not shared
target). `python3 tests/windows_wine_test.py <staged exe> --wine
/usr/bin/wine --prefix ... --expect-no-screenshot|--expect-screenshot`:

- norender: **23/23** (`RESULT 23/23 (WINE - not real Windows)`,
  cold_open 1.527 s under Wine). Log `logs/windows-wine-norender.log`.
- render: **23/23**, screenshot is a valid PNG (21,383 B),
  cold_open 1.319 s under Wine. Log `logs/windows-wine-render.log`.

Covered: `--version` (`rapidon-driver 0.1.0`), /status
(`os.name == "windows"`), session create + platformName, goto /js +
title, execute JS, click mutation, /elements clear/send_keys/value,
counter, capture, HAR 1.2, screenshot (PNG on render, honest
unsupported error on norender), session delete, still ready.

## Limits of proof

- **qemu+Bionic ≠ device.** Android evidence is emulation against a
  real Bionic sysroot; no physical Android/Termux run of these
  2026-12-28 binaries, no on-device timings, nothing below the
  API-24 floor, 16 KiB-page devices unverified (segment alignment
  max is 0x4000, but that is not a device run).
- **Wine ≠ real Windows.** No physical Windows machine has run
  these binaries: real Microsoft DLL behavior, VC++ redist
  presence, Defender/SmartScreen on the unsigned exe, firewall
  prompt, NTFS path handling and Windows timings remain unverified
  (same list as docs/round8-windows.md).
- V8 was not rebuilt in this round: Android links the round7
  from-source archive (hash above), Windows/host link the official
  rusty_v8 150.4.0 prebuilts. RAPIDON source is current; V8 is the
  same version the current source pins.
- Timings quoted are qemu/Wine on a contended VM — not performance
  claims for either platform.

## zstd rebuild (2026-12-28, later same day)

After zstd support was added in `crates/rapidon-network`
(`zstd = "0.13"` + reqwest `zstd` feature) and `vendor/obscura`
(reqwest/wreq `zstd`, `obscura-net` `zstd = "0.13"`), the four
Android/Windows binaries above were rebuilt with the identical
recipes (same separate `target-packaging-2026-12-28/` target dirs,
pre-seeded `librusty_v8.a`/`rusty_v8.lib` + `.sum`, xwin-cache,
NDK r27d API-24, cargo-xwin, profile `release-dist`,
`strip=false` then explicit strip, `-j 1` throughout) and
**replace** the staged files; the table above is superseded for
Android/Windows. Scripts: `build-android-zstd.sh`,
`build-android-render-zstd-retry.sh`, `build-windows-zstd.sh`;
logs: `logs/{android,windows}-zstd-build.log`,
`logs/android-zstd-render-retry.log`,
`logs/{android-harness,windows-wine}-{render,norender}-zstd.log`;
unstripped copies kept as `rapidon-driver-*-zstd-unstripped[.exe]`
in `target-packaging-2026-12-28/`. Both build logs show
`zstd-sys v2.2.1+zstd.1.6.0`, `zstd-safe 8.5.0/7.4.2`,
`zstd 0.14.6/0.13.6` compiling for the target; the Android
unstripped render binary carries 81 `ZSTD_*` symbols.

| Binary | Before strip | After strip | Δ vs previous staged | SHA-256 (staged) |
|---|---:|---:|---:|---|
| android/render/rapidon-driver | 99,033,120 | **73,546,784** | +212,992 | `6e8180dc74845fb8e0cc37fc6b1d17cf46ad722b0ae88659ded1b084a97f8364` |
| android/norender/rapidon-driver | 78,722,320 | **54,623,264** | +196,608 | `34caca1413af91cc9d03309d1f2d8b00983a8395cf9d55ba25f7a2f51513f93b` |
| windows/render/rapidon-driver.exe | 77,428,736 | **77,428,736** | +246,784 | `be06ea232a1c072563021d7aa9c14db5535c92a0b6ac21da07aec859bdd1e633` |
| windows/norender/rapidon-driver.exe | 57,086,464 | **57,086,464** | +250,880 | `8312af26ccb059d4ddcb80a9cc80791c41aa7c935ecb77ea1bbd630bbc65e4af` |

Windows strip again a measured no-op (byte-identical size/SHA-256,
`SymbolCount: 0`, subsystem 6.0, 22 imported DLLs). Android strip
(NDK `llvm-strip`) kept LOAD alignments 0x1000/0x4000/0x1000/0x4000
and DT_NEEDED exactly `libdl.so`, `liblog.so`, `libm.so`, `libc.so`
(no RUNPATH/RPATH), interpreter `/system/bin/linker64`.

Build notes: parallel platform workers left <1 GB available, so the
first Android render fat-LTO rustc was SIGKILLed by the OOM killer
(exit 101, 15:51–16:15 UTC; the stale binary copied by the script
was discarded, never staged). Android norender then finished
(17m19s cargo time), and the Android render retry at ~4.35 GB
available finished in 4m48s. Windows norender 4m58s, render 6m16s,
both exit 0 first try.

Smoke tests after strip, on the staged files:

- Android qemu+Bionic (`tests/android_harness_test.py`):
  norender **20/20** (cold_open 0.427 s, goto+JS 2.259 s),
  render **20/20** (cold_open 0.328 s, goto+JS 2.125 s) —
  emulation timings, not device performance.
- Windows Wine 9.0 (`tests/windows_wine_test.py`, absolute
  `--prefix` required): norender **23/23** (cold_open 1.633 s),
  render **23/23** (cold_open 1.432 s, screenshot PNG 21,383 B).

Limits of proof unchanged from above: qemu+Bionic ≠ physical
Android/Termux device, Wine ≠ real Windows, V8 archives reused not
rebuilt, and these smoke suites do not exercise a live
`Content-Encoding: zstd` response — zstd presence is proven by the
target build logs/symbols and size delta, not by a decoded-zstd
runtime test on these two platforms.
