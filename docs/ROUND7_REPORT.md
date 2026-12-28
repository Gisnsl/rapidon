# RAPIDON — Round 7: Android / Termux ARM64

Date: 2026-12-27. Nothing published. Device run still UNVERIFIED —
all execution evidence is qemu-aarch64 + real Android 35 Bionic.

## Headline

V8 was built from source for `aarch64-linux-android` and the full
`rapidon-driver` now builds and runs for Android ARM64 in both
variants. The Round 6 blocker (rusty_v8 publishes no Android
prebuilt, 404) is closed by building, not by waiting.

## V8 from source

- `librusty_v8.a` (Android arm64, release): 151,201,602 B,
  SHA-256 `1a246df5…ac5cd`. GN graph 4,337 actions, ninja `-j2`.
- Seven upstream crate-packaging gaps were hit literally and worked
  around (NDK path symlinks, empty gclient_args, missing .pydeps,
  host sysroot, missing ICU data fetched at the exact DEPS revision,
  missing vendored Rust crates populated from crates.io, obscura-js
  cross-mksnapshot path patch). Detail: `docs/round7-a.md`.
- Cross-mksnapshot is impossible with the Obscura bootstrap (it reads
  `globalThis.Deno.core` at load), so Android uses a runtime
  bootstrap: parsed per isolate/frame instead of snapshot restore.
  Desktop build unchanged. This is the main Android startup cost to
  measure on device.
- Registry patches (v8 build.rs, deno_core errno) live in
  `target/round7-a/patch-*.py`; a clean registry needs them reapplied.

## Binaries (API 24+, Android 7+)

| Binary | Size | xz-9 | SHA-256 |
|---|---:|---:|---|
| rapidon-driver norender | 53,509,664 B | 12,076,832 B | `22748153…21c4` |
| rapidon-driver render | 72,351,264 B | 24,461,568 B | `91b924b3…1cb3` |
| rapidon-http (CLI) | 2,839,904 B | 1,177,144 B | — |

ELF aarch64 PIE, interpreter `/system/bin/linker64`, DT_NEEDED only
`libdl/liblog/libm/libc` (driver) and `libdl/libc` (http) — Android
system libraries, no Termux packages, no `libc++_shared`.

## qemu + Bionic evidence (re-run by coordinator)

`tests/android_harness_test.py` against the norender driver:
**20/20 PASS** — status, session, goto, JS execute, click/DOM
mutation, send_keys, network capture, HAR 1.2, session delete,
SIGTERM rc=0. Timings are emulation speed (cold open 0.128 s,
session 0.034 s, goto+JS 1.782 s), not device performance.
Render variant also 20/20 plus a valid PNG screenshot (7,994 B).
qemu-user shares the host network; external DNS hangs in the
harness (no netd), localhost works — device DNS is normal.

## Termux packages

- `rapidon-termux-arm64-norender.tar.xz` — 13 MB,
  SHA-256 `a4b5c786…878` (driver + rapidon-http + Python wheel)
- `rapidon-termux-arm64-render.tar.xz` — 25 MB,
  SHA-256 `6a80df85…a62a`

Python: pure wheel `rapidon-0.5.0-py3-none-any.whl` verified in a
clean venv; PyO3 `_native.abi3.so` cross-built for Android but its
import in Termux Python is UNVERIFIED (optional installer tests and
self-removes on failure). `rapidon-http` verified under qemu/Bionic
incl. HTTPS with a local CA, proxy, dead-proxy no-fallback, HAR.

## UNVERIFIED — needs the user's device

Real Termux run, startup/session speed incl. bootstrap parse cost,
16 KB page devices, long-session stability/memory, W^X/noexec and
background-kill behaviour. Device checklist with literal commands:
`docs/round7-c.md`.
