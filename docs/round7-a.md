# RAPIDON Round 7-A — V8 from source for aarch64-linux-android

Date: 2026-12-26/27. Agent A. Nothing published.

## Verdict (updated at end of round)

IN PROGRESS — see final section.

## 1. What `V8_FROM_SOURCE=1` does in v8 crate 150.4.0

Inspected `build.rs` (1424 lines) in the cargo registry copy of
`v8-150.4.0` (`deno_core 0.412` -> `deno_v8 0.4.0` -> `v8 150.4.0`,
features `simdutf` + `use_custom_libcxx` from deno_core defaults).

- `V8_FROM_SOURCE=1`: instead of downloading the (missing) Android
  prebuilt archive, it builds V8 with GN+Ninja from the crate's bundled
  Chromium/V8 tree, then runs bindgen (`build_binding`, needs
  `LIBCLANG_PATH`, Clang 19+).
- Supported env: `GN_ARGS` (forwarded verbatim, inserted before the
  build script's own later args), `EXTRA_GN_ARGS` (appended last, wins
  on duplicates), `GN`, `NINJA`, `PYTHON`, `CLANG_BASE_PATH`,
  `DISABLE_CLANG`, `SCCACHE`/`CCACHE`, `PRINT_GN_ARGS`,
  `RUSTY_V8_ARCHIVE`/`RUSTY_V8_MIRROR` (prebuilt path only),
  `CXXSTDLIB`. Ninja parallelism comes from cargo's `NUM_JOBS`.
- Android is explicitly handled: for a non-host `android` target it
  pushes `target_os="android"`, `target_cpu`/`v8_target_cpu="arm64"`,
  `use_sysroot=true`, `treat_warnings_as_errors=false`, downloads
  NDK r26c into `third_party/android_ndk`, and clones
  `third_party/android_platform` + `third_party/catapult`.
- GN/Ninja: auto-downloaded via `tools/ninja_gn_binaries.py` if absent
  from PATH/`GN`/`NINJA`. Chromium clang: auto-downloaded unless
  `CLANG_BASE_PATH` points at a compatible clang. Chromium's Rust
  toolchain: auto-downloaded by `tools/rust_toolchain.py` into
  `third_party/rust-toolchain`.
- `is_debug` follows cargo `PROFILE` (`release` for release-derived
  profiles incl. `release-dist`, verified empirically), so a
  release-dist build produces a release V8. A plain dev-profile build
  would produce a debug V8.
- `use_custom_libcxx=true` (deno_core default) means no dynamic
  `libc++_shared` link dependency for the final binary.

### Upstream gaps found (crate packaging, not RAPIDON code)

The published crate is not actually buildable from source for Android
as-is; each item below was hit literally and worked around:

1. **NDK path mismatch**: build.rs downloads NDK to
   `third_party/android_ndk`, but GN config
   (`build/config/android/config.gni`) expects
   `//third_party/android_toolchain/ndk`. Fix: symlinks for both paths
   to the existing NDK r27d (also skips the r26c download).
2. **Empty `build/config/gclient_args.gni`**: GN gen fails with
   `Undefined identifier android_ndk_version`. DEPS declares
   `gclient_gn_args = [android_ndk_version, checkout_src_internal]`.
   Fix: populated the file (`android_ndk_version = "r27d"`,
   `checkout_src_internal = false`).
3. **Missing `.pydeps` files**: `build/android/pylib/` is excluded from
   the crate; GN gen fails reading 6 pydeps files. Fix: empty stub
   files (python_library only reads them as data lists).
4. **Host sysroot**: `use_sysroot=true` (pushed by build.rs) makes the
   host linux toolchain demand a Debian sysroot that build.rs only
   installs for linux targets. Android uses the NDK sysroot regardless.
   Fix: `EXTRA_GN_ARGS='use_sysroot=false'` (appended last, wins).
5. **Missing ICU data**: `third_party/icu/android/icudtl.dat` and
   `.../common/icudtl.dat` are excluded from the crate; ninja fails
   with missing input. Fix: downloaded both from
   `chromium/deps/icu` at the exact DEPS revision
   `ee5f27adc28bd3f15b2c293f726d14d2e336cbd5`
   (android 9,242,032 B sha256 e4133e09..., common 10,822,192 B
   sha256 1cf67874...).
6. **Missing vendored Rust crates**: `third_party/rust/chromium_crates_io/vendor/`
   is entirely absent, but GN targets for Temporal/ICU4X (51 crates)
   reference it. Fix: populated from crates.io at the exact
   `cargo_pkg_version`s in the shipped `BUILD.gn` files (registry
   symlinks where present, `.crate` downloads otherwise). Script:
   `target/round7-a/populate-vendor.py`.
7. **Snapshot cross-compile path bug (vendored obscura-js)**:
   `find_cross_mksnapshot` looked in `<target>/release/gn_out`, but
   PROFILE is normalized and v8 puts gn_out in
   `<target>/release-dist/build/gn_out`. Patched
   `vendor/obscura/crates/obscura-js/build.rs` to scan sibling profile
   dirs (`*/gn_out` and `*/build/gn_out`). Also, cargo gives no
   ordering guarantee that the target V8 (and its cross-mksnapshot)
   exists before obscura-js's build script runs, so the build is done
   in two phases (target V8 first).

## 2. Tools prepared (durable, in ~/workspace/tools)

- `gn-ninja/` — gn 2407 (3357c4f51b1a), ninja 1.12.1, the exact
  CIPD versions from v8/DEPS. The upstream download script uses
  `http.client` directly and fails behind this VM's HTTP proxy
  (`SSL: WRONG_VERSION_NUMBER`); fetched via urllib/curl instead.
  Symlinked as `tools/bin/gn`, `tools/bin/ninja`.
- `chromium-clang-v8-150/` — Chromium clang
  llvmorg-23-init-10931-g20b6ec66-11 (the version update.py would
  download), fetched once with curl+resume, used via
  `CLANG_BASE_PATH` for both host and Android V8 builds.
- `downloads/rust-toolchain-v8-150.tar.xz` +
  `downloads/clang-v8-150.tar.xz` — verified with `xz -t`.
  Rust toolchain extracted into the crate's
  `third_party/rust-toolchain` with the sentinel file the script
  checks (its own download truncated through the proxy:
  `EOFError: Compressed file ended before the end-of-stream marker`,
  and `/tmp` is a 512 MB tmpfs: `OSError: [Errno 28] No space left
  on device`; `TMPDIR` is redirected to disk).
- `v8-python/python3` — stable PYTHON path. Note: system python3.12
  stdlib was initially stripped (no `json`); a PYTHONPATH overlay to
  `tools/python-stdlib` then caused a shutil/tempfile version mismatch
  inside V8 build actions
  (`TypeError: rmtree() got an unexpected keyword argument
  '_onexc_kwargs'`). System stdlib is complete now; wrapper is a plain
  exec of `/usr/bin/python3`.
- `v8-python/ninja-j2` — ninja wrapper forcing `-j2` regardless of
  cargo NUM_JOBS (RAM: ~8 GB total, ~0.6-1.1 GB available, shared).

## 3. Build environment

```sh
# target/round7-a/env.sh (summary)
PATH=tools/v8-python:tools/cargo/bin:tools/gn-ninja/{gn,ninja}:$PATH
CARGO_HOME=tools/cargo RUSTUP_HOME=tools/rustup   # cargo/rustc 1.100.0
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/aarch64-linux-android24-clang
CC/CXX/AR/RANLIB_aarch64_linux_android = NDK r27d API24 clang/llvm-ar
V8_FROM_SOURCE=1
GN=tools/gn-ninja/gn/gn NINJA=tools/v8-python/ninja-j2
PYTHON=tools/v8-python/python3
LIBCLANG_PATH=/usr/lib/llvm-23/lib
GN_ARGS='symbol_level=0 android_ndk_api_level=24 default_min_sdk_version=24 use_thin_lto=false'
EXTRA_GN_ARGS='use_sysroot=false'
CARGO_BUILD_JOBS=2 CARGO_INCREMENTAL=0
TMPDIR=target/round7-a/tmp
CLANG_BASE_PATH=tools/chromium-clang-v8-150
```

GN args rationale: `symbol_level=0` (crate default 1; less RAM/disk),
API level 24 to match the Rust/NDK link (GN default min SDK is 29,
which could reference newer libc symbols), `use_thin_lto=false`
(already default for non-official builds; explicit for RAM safety).
Resulting `args.gn` also contains build.rs's own
`is_debug=false use_custom_libcxx=true v8_enable_sandbox=false
v8_enable_pointer_compression=false v8_enable_v8_checks=false
rusty_v8_enable_simdutf=true target_os="android" target_cpu="arm64"
v8_target_cpu="arm64" treat_warnings_as_errors=false`.
`gn gen` result: `Done. Made 1118 targets from 230 files`.
Ninja graph for `obj/librusty_v8.a`: 4337 actions
(4064 CXX, 142 RUST, 73 ACTION, 24 COPY, 16 AR, 9 CC, 5 ASM, 4 LINK).

## 4. Build phases

- Phase 1: target V8 only, via a probe crate depending on
  `v8 =150.4.0` + `simdutf`, same profile/target dir, so
  `gn_out` + cross-mksnapshot exist before obscura-js's build script.
- Phase 2: `cargo build --profile release-dist -p rapidon-engine
  --no-default-features --target aarch64-linux-android`
  (also builds host V8 from source: obscura-js build-depends on
  deno_core for snapshot generation; V8_FROM_SOURCE applies to both).
- Phase 3: `rapidon-driver` norender, then render if feasible.

(Results appended below as phases complete.)

## 5. Final result (2026-12-27, agent أ3 continuation)

All phases completed. Nothing published.

### Environment repair

System Python 3.12 stdlib was stripped again after VM restart
(`ModuleNotFoundError: No module named 'http'`, `shutil` missing).
`tools/v8-python/python3` now execs a durable standalone CPython
3.12.12 in `tools/python-standalone` (tarball in `tools/downloads/`).
Do not revert to `/usr/bin/python3` or the partial PYTHONPATH overlay.
qemu-user 8.2.2 and gdb-multiarch were also extracted durably into
`tools/qemu-user` / `tools/gdb-multiarch` (apt state does not survive
restarts); the harness falls back to `tools/qemu-user/usr/bin/qemu-aarch64`.

### Phase 1 — V8 Android: DONE

Resumed with 450 ninja actions remaining; completed
`[450/450] AR obj/librusty_v8.a`, then bindgen initially failed on the
stripped host headers (`bits/wordsize.h` not found) because the v8
crate has no Android bindgen branch. Fix in `env.sh`:
`BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android=--sysroot=<NDK sysroot>
--target=aarch64-linux-android24`.

`PHASE1 EXIT rc=0 2026-12-27T03:07:42Z`
- `target/aarch64-linux-android/release-dist/build/gn_out/obj/librusty_v8.a`
  151,201,602 bytes, SHA-256
  `1a246df5dd366c1e4d0a517c6b5732817c06a06dc786859040c046cbf87ac5cd`

### Phase 2 — rapidon-engine norender Android: DONE

`PHASE2 EXIT rc=0 2026-12-27T03:13:34Z` after three fixes:

1. Host V8 must use the official prebuilt (only Android is from
   source). The `V8_FROM_SOURCE_ANDROID_ONLY` patch in the registry
   copy of `v8-150.4.0/build.rs` now discriminates on
   `CARGO_CFG_TARGET_OS` (cargo passes the final `--target` triple
   even for host build-dependencies, so `TARGET` cannot discriminate).
   Cargo does not recompile a registry build script when `build.rs`
   changes; delete `target/<profile>/build/v8/<host-hash>` to force it
   (preserve `gn_out`). Reproducible script:
   `target/round7-a/patch-v8-buildrs.py`.
2. `deno_core-0.412.0/uv_compat/tty.rs` had no Android errno branch
   (`errno_location not implemented`); added Bionic `__errno()`.
   Registry-copy patch; reproducible script:
   `target/round7-a/patch-deno-core-android.py`. A clean cargo
   registry loses both registry patches unless reapplied.
3. Cross-mksnapshot cannot snapshot the obscura bootstrap: it reads
   `globalThis.Deno.core` at load, bare mksnapshot has none, blob is
   null (`Check failed: blob.data`). Cross builds therefore use
   **runtime bootstrap**: `obscura-js/build.rs` ships the assembled
   bootstrap as source (`cargo:rustc-cfg=obscura_runtime_bootstrap`),
   `runtime.rs` executes it after `JsRuntime::new` and after
   `ObscuraState` is in op_state (running it as extension JS inside
   `JsRuntime::new` panics: bootstrap calls ops at load time before
   the state is registered — verified on device-target binary under
   qemu, panic at `gotham_state.rs:74`). Frame realms create a fresh
   context, stub `Deno.core.ops`, and execute the same source.
   Cost: bootstrap parse per isolate/frame instead of snapshot
   restore. Native builds unchanged (snapshot path).

### Phase 3 — rapidon-driver Android: DONE (norender + render)

Link needed compiler-rt builtins (`__clear_cache` from V8
`CpuFeatures::FlushICache`; rustc links Android `-nodefaultlibs`).
`env.sh` adds `-C link-arg=<NDK>/libclang_rt.builtins-aarch64-android.a`.

- norender: `PHASE3 NORENDER EXIT rc=0 2026-12-27T04:27:36Z`
  `target/round7-a/artifacts/rapidon-driver-android-norender`
  53,509,664 bytes, xz-9 12,076,832 bytes, SHA-256
  `22748153076886bf43971a32012b2f20247a6b25b7c963620354a05247a821c4`
- render: `PHASE3 RENDER EXIT rc=0 2026-12-27T04:35:06Z`
  `target/round7-a/artifacts/rapidon-driver-android-render`
  72,351,264 bytes, xz-9 24,461,568 bytes, SHA-256
  `91b924b3d10c2d91c45a3b9367525dec67e1577f1a3c2be350cc3ddde7f01cb3`

Both: `ELF 64-bit LSB pie executable, ARM aarch64, dynamically
linked, interpreter /system/bin/linker64, stripped`.
DT_NEEDED (both, complete): `libdl.so`, `liblog.so`, `libm.so`,
`libc.so` — no `libc++_shared` (custom libcxx is static), no
RUNPATH/RPATH. API level 24 (Android 7+) per GN/NDK flags.

### qemu+Bionic harness: 20/20 both binaries

`tests/android_harness_test.py` (Android 35 Bionic sysroot,
`qemu-aarch64 -cpu cortex-a76`; logs
`target/round7-a/harness-norender2.log`, `harness-render.log`):

```
RESULT 20/20 (ANDROID/qemu)   # norender, cold_open_s=0.23 goto_js_s=1.877
RESULT 20/20 (ANDROID/qemu)   # render,   cold_open_s=0.217 goto_js_s=1.844
```

Covered: /status, session create, goto /js + title, execute JS
(arithmetic + DOM), click + JS mutation, goto /elements, clear,
send_keys, counter click, network capture, HAR 1.2, session delete,
driver still ready. Timings are qemu emulation speed, not device
performance. Extra manual checks under qemu: render screenshot
endpoint returned a valid PNG (7,994 bytes,
`target/round7-a/artifacts/render-screenshot.png`); iframe srcdoc
page loaded without crashing (contentWindow access is cross-origin
blocked, same surface as desktop).

### Debugging notes (so nobody re-chases these)

- qemu `-cpu max`/PAC-capable models SIGILL at isolate creation:
  V8 Android arm64 defaults `arm_control_flow_integrity="standard"`
  (PAC+BTI in C++ and JIT). qemu-user PAC handling faults; on real
  hardware these are hint-space/NOP on older CPUs and supported on
  modern SoCs. Use `-cpu cortex-a76` (harness default) under qemu.
  Rebuilding V8 with CFI off was not done and is not recommended
  without device evidence.
- Isolated deno_core probe aborts on large scripts were **not** a V8
  bug: the probe created `JsRuntime` outside a tokio runtime, and
  deno_core aborts by design when V8 posts a delayed task (GC memory
  reducer) with no registered handle
  (`deno_core/runtime/setup.rs` `spawn_delayed_task`). Obscura's
  `enter_tokio_context()` fallback already covers the real driver.
- Bionic crash output (`failed to connect to tombstoned`,
  `libunwindstack: Timeout`) is harness noise adding ~10s to crash
  runs, not a driver defect.

### UNVERIFIED

- Real Android device / Termux run (only qemu+Bionic so far).
- On-device performance and cold-open time (runtime bootstrap parse
  cost included).
- Android versions below the API-24 floor; 16KB-page devices.
- Long-session stability, memory on device.
- Registry patches (v8 build.rs, deno_core tty.rs) are not vendored;
  a clean registry needs `target/round7-a/patch-*.py` reapplied.
