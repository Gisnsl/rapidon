# RAPIDON packaging — Linux x86_64 + Linux ARM64 (2026-12-28)

Built from the current source tree (after the 2026-12-28 stabilization
round) for the `release-2026-12-28` staging area. Nothing published,
no Release, no upload. Outputs, literally:

```
release-2026-12-28/staging/linux-x86_64/render/rapidon-driver
release-2026-12-28/staging/linux-x86_64/norender/rapidon-driver
release-2026-12-28/staging/linux-arm64/render/rapidon-driver
release-2026-12-28/staging/linux-arm64/norender/rapidon-driver
```

> **Superseded later on 2026-12-28 by the zstd rebuild** (last
> section of this file): the staged binaries, sizes and hashes in
> the first table below are the pre-zstd ones; the zstd section
> carries the current staged binaries.

Source fingerprint (sha256 over sorted per-file sha256 of
`crates/`, `vendor/`, `Cargo.toml`, `Cargo.lock` for
`*.rs/*.toml/*.lock/*.js/*.c/*.h/*.cpp`) was identical before the
first build and after the last test:
`0cd8bfce804d35725365c78d59133f2489bb377899ac3e9feb4c5755cc17545f`.

## Build commands

Common environment (per task): `ulimit -v unlimited`,
`RUSTUP_HOME=$HOME/workspace/tools/rustup`,
`CARGO_HOME=$HOME/workspace/tools/cargo`,
`PATH` starting with `$HOME/workspace/tools/cargo/bin`
(cargo/rustc 1.100.0), `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`.
Profile `release-dist` (opt-level `s`, fat LTO, codegen-units 1) per
`docs/WPT.md` / `Cargo.toml`. Separate `CARGO_TARGET_DIR` per
platform, never the shared `target/` for writing:

- x86_64: `CARGO_TARGET_DIR=release-2026-12-28/build-linux/target-x86_64`
- ARM64: `CARGO_TARGET_DIR=release-2026-12-28/build-linux/target-arm64`

(First attempt put the target dir under `/tmp`; that tmpfs is only
512 MB and the build died with `No space left on device`, so the
build dirs live under `release-2026-12-28/build-linux/` — a sibling
of `staging/`, **not** part of the deliverable; 5.5 GB, safe to
delete after packaging. Build/harness logs are in
`release-2026-12-28/build-linux/logs/`.)

```sh
# Linux x86_64 (native)
cargo build --profile release-dist -p rapidon-webdriver --no-default-features  # norender
cargo build --profile release-dist -p rapidon-webdriver                        # render

# Linux ARM64 — recipe from docs/round8-linux-aarch64.md
# (clang 23 wrapper + Debian bookworm arm64 glibc sysroot under
#  target/round8-linux-aarch64/, read-only use; CARGO_TARGET_DIR and
#  TMPDIR overridden after sourcing env.sh)
source target/round8-linux-aarch64/env.sh
cargo build --profile release-dist -p rapidon-webdriver --no-default-features \
  --target aarch64-unknown-linux-gnu   # norender
cargo build --profile release-dist -p rapidon-webdriver \
  --target aarch64-unknown-linux-gnu   # render
```

Build times on this VM (parallel workers active): x86_64 norender
60m52s, x86_64 render 33m23s, ARM64 norender 16m00s (resumed after a
service restart killed the first attempt; partial cache reused),
ARM64 render 11m11s.

### Strip

`release-dist` already sets `strip = true`. To record a genuine
before/after, cargo's own strip was disabled for these builds
(`CARGO_PROFILE_RELEASE_DIST_STRIP=false`) and each staged binary was
stripped manually after copying: GNU `strip` for x86_64,
`llvm-strip` (chromium-clang-v8-150) for ARM64. The staged binaries
are the stripped ones; the harness tests below ran on them after
strip.

## Sizes and SHA-256 (after strip = staged binary)

| Binary | Before strip (B) | After strip (B) | SHA-256 |
|---|---:|---:|---|
| linux-x86_64/norender | 98,057,912 | **61,307,984** | `223feb5625f107e8a718e2ab5c4105aa84685086d99eda85dc3bee2bf0acd312` |
| linux-x86_64/render | 118,800,864 | **81,050,712** | `0e713e0f6e897eaef977903b3b73837a4da5ca237eb27a151ff3f76066593ec3` |
| linux-arm64/norender | 97,651,064 | **58,329,992** | `837e18bcb33954618528f524283b41da8602a5ea715e4cce55c0604f16bb90ba` |
| linux-arm64/render | 117,905,720 | **77,204,360** | `ed132dd3aa66d200a2ad5901ae229c11fe80dd183abca1e5074bf1461e7cc7f0` |

ELF facts (all four): 64-bit LSB PIE, dynamically linked, stripped;
DT_NEEDED only `libgcc_s.so.1`, `libm.so.6`, `libc.so.6` and the
loader (`ld-linux-x86-64.so.2` / `ld-linux-aarch64.so.1`) — standard
system libraries, nothing bundled. Measured glibc floor from version
needs: **norender GLIBC_2.34, render GLIBC_2.35** on both
architectures (Debian 12+, Ubuntu 22.04+ satisfy it).

Note vs the round11 WPT x86_64 binaries in `docs/WPT.md`
(norender 61,262,928 B, render 81,001,560 B): these staged binaries
are +45,056 B / +49,152 B larger. Source fingerprint was unchanged
across my builds; the difference was not isolated (manual GNU strip
vs cargo's link-time strip and different build paths are the visible
variables). Function was verified by execution below, not assumed
from size.

## Run tests (after strip, on the staged binaries)

### Linux x86_64 — native, 23/23 + 23/23

Native harness with the same checks as
`tests/linux_aarch64_harness_test.py` plus `--help`
(`release-2026-12-28/build-linux/native_harness.py`, project test
server on loopback, `--allow-private-network`):

- norender **23/23 PASS**: `--version` (`rapidon-driver 0.1.0`),
  `--help`, `/status` ready, session create, goto `/js`, title
  `JS DOM Test`, execute JS (arithmetic + DOM), click + JS mutation,
  goto `/elements`, clear, send_keys, input value, counter
  click/text `1`, screenshot explicit unsupported error, network
  capture has `/js` + `/elements`, HAR 1.2 entries include `/js`,
  session delete, driver still ready, SIGTERM rc=0.
  Timings (VM under parallel load, not a benchmark): cold open
  0.101 s, session 0.008 s, goto+JS 0.507 s.
- render **23/23 PASS**: same, with screenshot = valid PNG
  **21,444 B** instead of the unsupported error.
  Timings: cold open 0.106 s, session 0.031 s, goto+JS 0.561 s.

### Linux ARM64 — qemu-aarch64, 22/22 + 22/22

Existing harness, exactly as documented in
`docs/round8-linux-aarch64.md`:

```sh
python3 tests/linux_aarch64_harness_test.py \
  release-2026-12-28/staging/linux-arm64/norender/rapidon-driver \
  --sysroot target/round8-linux-aarch64/sysroot
python3 tests/linux_aarch64_harness_test.py \
  release-2026-12-28/staging/linux-arm64/render/rapidon-driver \
  --sysroot target/round8-linux-aarch64/sysroot --render
```

qemu-aarch64 8.2.2, `-cpu cortex-a76`, bookworm glibc sysroot,
`DISPLAY`/`WAYLAND_DISPLAY` unset.

- norender **22/22 PASS** (screenshot: explicit unsupported).
  Emulation timings: cold open 0.121 s, session 0.048 s,
  goto+JS 3.286 s.
- render **22/22 PASS** (screenshot: valid PNG **21,438 B**).
  Emulation timings: cold open 0.118 s, session 0.060 s,
  goto+JS 2.975 s.

Logs: `release-2026-12-28/build-linux/logs/harness-linux-{x86_64,arm64}-{norender,render}.log`.

## Proof limits (UNVERIFIED)

- **ARM64 real hardware**: not run. All ARM64 execution evidence is
  qemu-aarch64 + bookworm sysroot; native speed, long-session
  stability/memory, and behavior exactly at the glibc 2.34/2.35
  floor remain unverified. Emulation timings are not device
  performance.
- **x86_64**: run natively only on this VM (its glibc); other
  distros / exact-floor glibc not tested.
- These are smoke-level WebDriver checks (session/goto/JS/click/
  capture/HAR/screenshot), not a WPT or project-suite re-run; the
  WPT numbers in `docs/WPT.md` belong to the round11 binaries, whose
  hashes differ from these staged ones (see size note above).
- musl (Alpine) builds: not built, not claimed.

## zstd rebuild (2026-12-28, later same day) — current staged binaries

After zstd support was added to the source (`crates/rapidon-network`:
reqwest `zstd` feature; `vendor/obscura`: `obscura-net` zstd decoder +
`Accept-Encoding: gzip, br, deflate, zstd`), all four Linux binaries
were rebuilt with the exact recipe above (same target dirs reused,
`CARGO_PROFILE_RELEASE_DIST_STRIP=false`, manual strip after copy:
GNU `strip` x86_64, `llvm-strip` ARM64) and replaced the staged
binaries in place. Script:
`release-2026-12-28/build-linux/rebuild-zstd.sh`; logs
`release-2026-12-28/build-linux/logs/{rebuild,build-linux-*,harness-linux-*,compression-*}-zstd.log`
(build logs carry the `-zstd` suffix). New source fingerprint (same
method as above, 813 files):
`ffa205c11cf6849527e19579163485f680f1b23a1e31f166fc183a33f20a64d0`.
Build times (parallel workers active): x86_64 norender 13m16s,
x86_64 render 22m13s, ARM64 norender 7m50s, ARM64 render 17m29s.

### Sizes and SHA-256 (zstd rebuild; supersedes the table above)

| Binary | Before strip (B) | After strip (B) | Δ vs pre-zstd staged (B) | SHA-256 |
|---|---:|---:|---:|---|
| linux-x86_64/norender | 98,309,336 | **61,533,264** | +225,280 | `39fe85f35efea7e0cfc48cccbdabcb0a52c9379a2bba552d538d474342694bcd` |
| linux-x86_64/render | 119,048,984 | **81,271,896** | +221,184 | `d77a734c436f512720e651df44cc3ca8cad3240cd9e7647c7539a0e009ae21ed` |
| linux-arm64/norender | 97,877,576 | **58,526,600** | +196,608 | `5d1e25cf50302a60c7ee4f53520162576fc0e1f0538611a678d1d5c5546f4de3` |
| linux-arm64/render | 118,201,376 | **77,466,504** | +262,144 | `40b8d731c09b004a9a0abca2e48d60d23af554202e46deaf73ea8b829cda2468` |

ELF facts unchanged: 64-bit LSB PIE, dynamically linked, stripped,
DT_NEEDED only `libgcc_s.so.1`, `libm.so.6`, `libc.so.6` and the
loader — zstd is linked in statically, no `libzstd` runtime
dependency. glibc floor unchanged: norender GLIBC_2.34, render
GLIBC_2.35, both architectures.

### Compression acceptance test (x86_64 norender, after strip) — 14/14

`release-2026-12-28/build-linux/compression_test.py`: a local HTTP
server serves an HTML page compressed with real encoders
(libbrotlienc / libzstd via ctypes) and the staged
`linux-x86_64/norender/rapidon-driver` navigates to both via raw
WebDriver HTTP (`--allow-private-network`):

- `GET /br` → `Content-Encoding: br`, 3,303 B plain → 216 B brotli.
  Decoded title `Brotli Decoded Title`, body marker
  `brotli-body-marker-7f3a`, all 60 filler `<p>` present.
- `GET /zstd` → `Content-Encoding: zstd`, 3,299 B plain → 259 B
  zstd frame (magic `28b52ffd`). Decoded title `Zstd Decoded Title`,
  body marker `zstd-body-marker-9c1e`, all 60 filler `<p>` present.
- `Accept-Encoding` as received by the server on both requests,
  verbatim: `gzip, br, deflate, zstd` — advertises both `br` and
  `zstd`.
- Session delete + SIGTERM rc=0. **RESULT 14/14.**
  Log: `logs/compression-linux-x86_64-norender-zstd.log`.

### Smoke re-run on the zstd binaries (after strip)

- linux-x86_64 native: norender **23/23**, render **23/23**
  (screenshot PNG 21,444 B; cold open 0.053 s both).
- linux-arm64 qemu-aarch64 (cortex-a76, bookworm sysroot):
  norender **22/22**, render **22/22** (screenshot PNG 21,438 B).
- Logs: `logs/harness-linux-{x86_64,arm64}-{norender,render}-zstd.log`.

Proof limits from the section above still apply (ARM64 real
hardware UNVERIFIED; compression decoding was exercised end-to-end
only on x86_64 norender — render/ARM64 share the same network code
but were not separately compression-tested).
