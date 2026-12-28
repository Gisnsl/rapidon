# RAPIDON Round 8 — Linux ARM64 (aarch64-unknown-linux-gnu)

Date: 2026-12-27. Nothing published. Real-device run still UNVERIFIED —
all execution evidence is qemu-aarch64 + Debian bookworm glibc sysroot.

## Headline

`rapidon-driver` now builds and runs for Linux ARM64 glibc in both
variants (norender + render), harness **22/22 + 22/22** under
qemu-aarch64, including a valid PNG screenshot (21,438 B) on render
and an explicit unsupported error on norender. Unlike Android, V8
needed **no source build**: rusty_v8 publishes an official prebuilt
for this target and the v8 crate downloaded it through its normal
path.

## V8 prebuilt (verified, not assumed)

- URL (from v8 150.4.0 `build.rs` `static_lib_url()`):
  `https://github.com/denoland/rusty_v8/releases/download/v150.4.0/librusty_v8_simdutf_release_aarch64-unknown-linux-gnu.a.gz`
  — HTTP 200, 37,577,326 B gz, SHA-256 `539e2838…a527`.
- The archive cargo actually linked
  (`cargo-target/.../build/gn_out/obj/librusty_v8.a`, 184,763,082 B
  unpacked) hashes identically to a manual download of that URL:
  SHA-256 `7b266259…6245` both ways.
- Cross-compilation uses the runtime bootstrap (same as Android,
  `obscura-js/build.rs`): bootstrap JS is parsed per isolate/frame
  instead of snapshot restore. Desktop x86_64 build unchanged.

## Toolchain / sysroot

No apt cross-gcc was installed (system apt was busy); the sysroot was
assembled from official Debian bookworm arm64 `.deb`s extracted under
`target/round8-linux-aarch64/sysroot` (libc6/libc6-dev 2.36-9+deb12u14,
libgcc-12-dev/libgcc-s1/libstdc++-12-dev 12.2.0-14+deb12u1,
linux-libc-dev 6.1.176-1, libcrypt1/libcrypt-dev 4.4.33-2), linked
with clang 23 `--target=aarch64-linux-gnu --sysroot=… -fuse-ld=lld`
(wrapper scripts + `env.sh` in `target/round8-linux-aarch64/`, separate
`CARGO_TARGET_DIR` so the parallel Windows build was untouched).
`ring`'s C code was compiled through the same clang wrapper
(`CC_aarch64_unknown_linux_gnu`).

One real trap, hit literally: the extracted sysroot's dev symlinks
(`libm.so -> /lib/aarch64-linux-gnu/libm.so.6`, 9 of them) are
absolute and resolve on the **host**, so lld silently fell back to
static `libm.a` and the link failed with
`undefined symbol: __scalbnl` (from `e_powl.o`). Fix: rewrite those
symlinks to point inside the sysroot. (Linker-script absolute paths
in `libc.so` must stay as-is — lld sysroot-prefixes those itself.)

Build commands (release-dist: opt-level s, fat LTO, codegen-units 1,
strip — same profile as x86_64/Android):

```sh
source target/round8-linux-aarch64/env.sh
cargo build --profile release-dist -p rapidon-webdriver \
  --no-default-features --target aarch64-unknown-linux-gnu   # norender
cargo build --profile release-dist -p rapidon-webdriver \
  --target aarch64-unknown-linux-gnu                          # render
```

## Binaries

| Binary | Size | tar.xz (-9) | SHA-256 (binary) |
|---|---:|---:|---|
| rapidon-driver norender | 57,347,360 B | 13,722,672 B | `61edb162…142d` |
| rapidon-driver render | 76,221,728 B | 26,217,188 B | `d83057a3…6819` |

ELF aarch64 PIE, interpreter `/lib/ld-linux-aarch64.so.1`, stripped,
DT_NEEDED only `libgcc_s.so.1`, `libm.so.6`, `libc.so.6`,
`ld-linux-aarch64.so.1` — standard system libraries, nothing bundled.
Measured glibc floor from version needs: **norender GLIBC_2.34,
render GLIBC_2.35** (built against bookworm 2.36 headers), so Debian
12+, Ubuntu 22.04+ and Raspberry Pi OS bookworm+ all satisfy it.

For scale: x86_64 round6 norender was 60,230,736 B / xz 15,404,944 B;
Linux aarch64 norender is smaller on both (57.3 MB / 13.7 MB xz).
Android/Termux norender xz was 12,076,832 B (Bionic, V8 from source).

## qemu evidence (re-runnable)

New harness `tests/linux_aarch64_harness_test.py` (adapted from the
Android harness; `--render` switches the screenshot expectation):

```sh
python3 tests/linux_aarch64_harness_test.py <binary> \
  --sysroot target/round8-linux-aarch64/sysroot [--render]
```

qemu-aarch64 8.2.2, `-cpu cortex-a76` (same PAC reason as Android:
V8's PAC instructions SIGILL under qemu's PAC models; a76 treats them
as NOPs like pre-ARMv8.3 hardware), `DISPLAY`/`WAYLAND_DISPLAY` unset,
project test server on loopback (qemu-user shares host network).

Both variants **22/22 PASS**: `--version` (`rapidon-driver 0.1.0`),
testserver ready, `/status` ready, session create, goto `/js`, title,
execute JS (arithmetic + DOM), click + JS mutation, goto `/elements`,
clear, send_keys, input value, counter click/text, screenshot
(render: valid PNG 21,438 B; norender: explicit unsupported),
network capture has `/js` + `/elements`, HAR 1.2 entries include
`/js`, session delete, driver still ready, SIGTERM rc=0.

Emulation timings (NOT device performance): norender cold open
0.115 s, session 0.040 s, goto+JS 2.866 s; render cold open 0.117 s,
session 0.034 s, goto+JS 3.093 s. The goto cost under emulation is
dominated by runtime-bootstrap parse + JS execution in qemu; native
ARM64 speed must be measured on real hardware.

## Packages (in ~/workspace/, nothing published)

- `rapidon-driver-linux-aarch64-norender-round8.tar.xz` —
  13,722,672 B, SHA-256 `46af64ce…8ed0`
  (rapidon-driver 57,347,360 B + README.txt)
- `rapidon-driver-linux-aarch64-render-round8.tar.xz` —
  26,217,188 B, SHA-256 `dfc470f4…6cbb`
  (rapidon-driver 76,221,728 B + README.txt)

Clean-extract verified: extracted binary SHA-256 equals the
harness-tested binary in both packages. Copies also in
`dist-variants/rapidon-driver-linux-aarch64-{norender,render}-round8`.

## UNVERIFIED — needs a real Linux ARM64 device

Real hardware run (Raspberry Pi / ARM server / etc.), native startup
and session speed incl. bootstrap parse cost, long-session
stability/memory, behavior on glibc exactly at the 2.34/2.35 floor,
and musl (Alpine) builds — M3 stays ⛔ for musl + real-device proof.
Device check once a machine is available:

```sh
tar -xJf rapidon-driver-linux-aarch64-norender-round8.tar.xz
./rapidon-driver --version
./rapidon-driver --host 127.0.0.1 --port 4444 &
curl -s http://127.0.0.1:4444/status
```
