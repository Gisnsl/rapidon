# RAPIDON — macOS build attempt + `rapidon` name check

Date: 2026-12-28. Nothing published. No name was reserved anywhere;
availability below is a point-in-time observation, not a reservation.

## 1. Name check (checked live 2026-12-28)

### PyPI

```
GET https://pypi.org/pypi/rapidon/json
HTTP 404
{"message": "Not Found"}
```

`rapidon` is **free on PyPI** at check time (same result as the
2026-12-26 check in `docs/PUBLISHING.md`).

### crates.io

```
GET https://crates.io/api/v1/crates/rapidon            HTTP 404  {"errors":[{"detail":"crate `rapidon` does not exist"}]}
GET https://crates.io/api/v1/crates/rapidon-network    HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/rapidon-capture    HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/rapidon-engine     HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/rapidon-webdriver  HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/rapidon-ffi        HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/rapidon-native     HTTP 404  (does not exist)
```

All seven RAPIDON crate names are **free on crates.io** at check time.

The vendored Obscura names, re-checked the same day:

```
GET https://crates.io/api/v1/crates/obscura-dom     HTTP 200  max_version 0.1.1
    repository https://github.com/aphrody-labs/obscura
    description "Aphrody platform crate obscura-dom."
    published_by login "aphrody-dev" (2026-10-09)
GET https://crates.io/api/v1/crates/obscura-net     HTTP 200  max_version 0.1.1
    repository https://github.com/aphrody-labs/obscura
    published_by login "aphrody-dev" (2026-10-09)
GET https://crates.io/api/v1/crates/obscura-ssrf    HTTP 200  max_version 0.1.0
    repository https://github.com/aphrody-labs/obscura
    published_by login "aphrody-dev" (2026-10-09)
GET https://crates.io/api/v1/crates/obscura-browser HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/obscura-js      HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/obscura-render  HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/obscura-webgl   HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/obscura-cdp     HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/obscura-mcp     HTTP 404  (does not exist)
GET https://crates.io/api/v1/crates/obscura         HTTP 200  max_version 0.0.2, "A simple raytracing library" (unrelated)
GET https://crates.io/api/v1/crates/obscura-cli     HTTP 200  max_version 0.1.0,
    repository https://github.com/Crash0v3rrid3/obscura (unrelated JS-obfuscator port)
```

**Effect on publishing crates (from `docs/PUBLISHING.md`, still
accurate today):** `obscura-dom`, `obscura-net` and `obscura-ssrf` are
taken by a third party (`aphrody-dev`), so the vendored Obscura crates
**cannot** be published under their current names. Consequently
`rapidon-engine` and `rapidon-webdriver`, which depend on the vendored
`obscura-browser`/`obscura-net`, cannot be published to crates.io as
they stand: publishing only the still-free `obscura-*` names would make
the published engine silently bind to the third party's
`obscura-dom`/`obscura-net`/`obscura-ssrf` builds (untested code,
without RAPIDON's in-tree patches). The options remain those in
`docs/PUBLISHING.md`: (A) publish the leaf stack only
(`rapidon-network` → `rapidon-capture` → `rapidon-ffi`) and ship the
driver as release binaries; (B) rename the vendored crates
(e.g. `rapidon-obscura-*`) in a dedicated code round, then publish
engine + webdriver; (C) keep engine/driver unpublished (git +
binaries). The `rapidon` name itself is not the blocker on either
registry.

### GitHub

Unauthenticated `api.github.com` search, 2026-12-28:

```
GET /search/repositories?q=rapidon+in:name&per_page=100   HTTP 200
    total_count 31, returned 31
    exact repo name "rapidon": NONE
    (closest: linkingvision/rapidonvif, crispin81/RapidOne,
     rapidonindonesia/rapidonindonesia, edwinduran077-dotcom/rapidon-legal,
     Rapidonet/RAPIDONET, loko087/LeerRapidon, ... all 31 are
     rapidon* / RapidOn* / RapidOne* variants, none exactly "rapidon")
GET /search/repositories?q=rapidon                        HTTP 200, total_count 31 (same set)
GET /search/users?q=rapidon                               HTTP 200, total_count 32
    first hit: Rapidon (User), then RapidOnGfuel, Rapidonet (Organization), ...
GET /users/rapidon                                        HTTP 200
    {"login":"Rapidon","id":33003561,"type":"User",
     "html_url":"https://github.com/Rapidon","public_repos":0,
     "followers":0,"created_at":"2017-10-22T15:08:29Z", ...}
GET /orgs/rapidon                                         HTTP 404 {"message":"Not Found", ...}
GET /search/users?q=rapidon+type:org                      HTTP 200, total_count 6
    Rapidonet, RapidoNZ, rapidonetech, rapidonet-sistemas-ltda,
    RapidOneTelephony, rapidonika — no org named exactly "rapidon"
```

So: **no GitHub repository named exactly `rapidon` exists** (a repo
`Gisnsl/rapidon` or under any other owner is nameable), but the
top-level account namespace **`github.com/Rapidon` is taken** by an
unrelated user account created 2017-10-22 with 0 public repos — it
cannot be registered as a user or organization name. That only
affects the account name, not a repository name under the owner's
existing account.

## 2. macOS build

### Result: aarch64-apple-darwin render + norender BUILT

Both variants built from the current source on this Linux VM and
staged (already stripped by the `release-dist` profile,
`strip = true`; no post-strip was applied because that would
invalidate the ad-hoc code signature arm64 macOS requires):

| Variant | Path | Size | SHA-256 |
|---|---|---:|---|
| render | `release-2026-12-28/staging/macos/render/rapidon-driver` | 71,743,056 B | `fee70356c43742fee7cd2f9d8a6af1877e79c09cac6220d2409e83a02af1843f` |
| norender | `release-2026-12-28/staging/macos/norender/rapidon-driver` | 52,833,680 B | `fc240534e8cc3dc26dd4619703cd38b73585dea5a94572d235d9ec991d5a7125` |

`file`: `Mach-O 64-bit arm64 executable, flags:<NOUNDEFS|DYLDLINK|
TWOLEVEL|BINDS_TO_WEAK|NO_REEXPORTED_DYLIBS|PIE|HAS_TLV_DESCRIPTORS>`
(both). `LC_BUILD_VERSION`: platform macos, sdk 27.0 (zig's embedded
value), **minos 11.0**. `LC_CODE_SIGNATURE` present (ad-hoc signature
from the zig linker). Dynamic dependencies (both, identical, all
ship with macOS):

```
/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation
/usr/lib/libSystem.B.dylib
/usr/lib/libiconv.2.dylib
```

**Running on a real Mac is NOT proven here** — there is no macOS
machine or emulator in this environment; the evidence is a clean
cross-link of the full driver (fat LTO, `release-dist`) plus Mach-O
inspection. First run on Apple Silicon (macOS 11+) is still owed.
The binaries are ad-hoc signed, not Developer ID signed or
notarized, so Gatekeeper will quarantine-flag a downloaded copy
until the owner signs/notarizes or the user clears quarantine.

x86_64-apple-darwin was **not** built in this round (the task allowed
aarch64 and/or x86_64). Everything it needs is verified present (see
below) and the same recipe applies with the x86_64 wrappers already
in `target-macos/tools/`; it is a full second cross-build, not a
relink.

### Toolchain facts found on this machine

- Rust: `rustc 1.100.0`, `cargo 1.100.0` (`RUSTUP_HOME=
  ~/workspace/tools/rustup`, `CARGO_HOME=~/workspace/tools/cargo`).
  `aarch64-apple-darwin` and `x86_64-apple-darwin` were not installed
  but are available: `rustup target add aarch64-apple-darwin
  x86_64-apple-darwin` succeeded 2026-12-28.
- V8 prebuilt: the tree pins `deno_core 0.412.0` → `v8 150.4.0`.
  Verified by HTTP HEAD against the exact URL the `v8` crate's
  build.rs constructs:
  `librusty_v8_release_aarch64-apple-darwin.a.gz` **HTTP 200**
  (39,030,318 B) and `librusty_v8_release_x86_64-apple-darwin.a.gz`
  **HTTP 200** (39,084,654 B) under
  `github.com/denoland/rusty_v8/releases/download/v150.4.0/`, plus
  `src_binding_release_<target>.rs` HTTP 200 for both. So no V8
  source build is needed for either Mac arch.
- Linker/SDK: **no macOS SDK, no osxcross, no zig** was present
  initially (clang 23 and `ld64.lld-23` exist, but without an SDK
  they have no libSystem/framework stubs to link against; rustc
  warns `invoking "xcrun" ... failed: No such file or directory`).
  The Apple SDK is not redistributable, so it was not downloaded
  from a mirror. Instead **zig 0.17.1** (official
  `zig-x86_64-linux-0.17.1.tar.xz` from ziglang.org, SHA-256
  `3581863e…b17a` verified against the published index) was
  installed to `~/workspace/tools/zig-0.17.1/`. Zig ships its own
  `libSystem.tbd` and Mach-O linker, which is the standard
  SDK-free cross-link path.
- Two gaps in zig's stubs had to be closed with hand-written
  `.tbd` stubs in `target-macos/stubs/` (symbol names only, no
  Apple SDK content):
  - `libiconv.tbd` — the `v8` crate emits `-liconv`; zig has no
    libiconv stub (`error: unable to find dynamic system library
    "iconv"` was the first link failure).
  - `CoreFoundation.framework/CoreFoundation.tbd` — analysis of
    `librusty_v8.a` (llvm-nm undefined symbols minus libSystem.tbd
    exports) showed exactly six external system symbols:
    `_CFRelease`, `_CFStringGetCString`, `_CFStringGetLength`,
    `_CFStringGetMaximumSizeForEncoding`, `_CFTimeZoneCopyDefault`,
    `_CFTimeZoneGetName`. The stub exports exactly those.
  - `libc++.tbd` (empty exports, install-name
    `/usr/lib/libc++.1.dylib`) — the `v8` crate emits `-lc++`;
    without a stub zig starts building its own libc++ from source.
    No `std::__1` symbols are actually needed (V8's archive carries
    its internal libc++), so the linker drops the dependency.
- `ring`'s build fails through a naive zig wrapper: cc-rs passes
  `--target=arm64-apple-macosx` and zig rejects it
  (`error: unknown architecture: 'arm64'`). The wrappers in
  `target-macos/tools/zig-{cc,cxx}-<target>.sh` pin
  `-target <arch>-macos.11.0-none` themselves and strip
  `--target=*` / `-arch` from the argument list, and append the
  stub search paths (plus `-framework CoreFoundation` on the final
  link, detected via `-nodefaultlibs`).

### Build commands used

Separate `CARGO_TARGET_DIR=~/workspace/RAPIDON/target-macos`,
`CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`,
`MACOSX_DEPLOYMENT_TARGET=11.0`, linker/CC/CXX/AR/RANLIB pointed at
the wrappers above:

```bash
cargo build --profile release-dist -p rapidon-webdriver \
    --target aarch64-apple-darwin --no-default-features   # norender
cargo build --profile release-dist -p rapidon-webdriver \
    --target aarch64-apple-darwin                          # render
```

Logs: `target-macos/logs/build-aarch64-{norender,render}.log`
(norender log includes the two failed attempts documented above:
ring/`arm64` and missing libiconv stub, then `Finished ...
PIPESTATUS=0`; render `Finished in 15m 21s`, after one restart
interrupted the first render attempt). No source files were
changed for the macOS build.

## 3. zstd rebuild (2026-12-28, later same day)

After zstd support was added in `crates/rapidon-network` and
`vendor/obscura` (reqwest/obscura-net `zstd` features; `zstd 0.13.6`
+ `zstd 0.14.6`, `zstd-sys 2.2.1+zstd.1.6.0` bundled C compiled
through the same zig cc wrapper), both aarch64-apple-darwin variants
were rebuilt with the exact recipe above and **replace** the staged
binaries from §2 (the §2 sizes/hashes are superseded):

| Variant | Path | Size | Δ vs §2 | SHA-256 |
|---|---|---:|---:|---|
| render | `release-2026-12-28/staging/macos/render/rapidon-driver` | 71,941,296 B | +198,240 B | `10438fc17a290b619e97ab9308e70fad669b0d646d9a97b4690bd16f20ce2fd8` |
| norender | `release-2026-12-28/staging/macos/norender/rapidon-driver` | 53,048,448 B | +214,768 B | `30c5ac9c003287c669460c1e9dcd89e5417e20abb3c367fcca5d4910b077a661` |

Build evidence: norender `Finished ... in 13m 40s`
(`target-macos/logs/build-aarch64-norender-zstd.log`, includes
`Compiling zstd-sys v2.2.1+zstd.1.6.0`, `zstd v0.13.6`,
`zstd v0.14.6`); render's first attempt was OOM-killed (SIGKILL in
the final fat-LTO rustc, while other platform builds ran in
parallel — `target-macos/logs/build-aarch64-render-zstd.log`), and
the retry with `CARGO_BUILD_JOBS=1` finished in 8m 13s
(`target-macos/logs/build-aarch64-render-zstd-retry.log`). No source
files were changed for this rebuild.

Mach-O inspection (both, identical): `Mach-O 64-bit arm64
executable, flags:<NOUNDEFS|DYLDLINK|TWOLEVEL|BINDS_TO_WEAK|
NO_REEXPORTED_DYLIBS|PIE|HAS_TLV_DESCRIPTORS>`, `LC_BUILD_VERSION`
platform macos, sdk 27.0, **minos 11.0**, `LC_MAIN` and
`LC_CODE_SIGNATURE` (ad-hoc) present. Dynamic dependencies are
unchanged from §2 — zstd is statically linked, there is **no**
libzstd dylib dependency:

```
/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation
/usr/lib/libSystem.B.dylib
/usr/lib/libiconv.2.dylib
```

The string `gzip, br, deflate, zstd` is present in both binaries.

**Running on a real Mac is still NOT proven** — no macOS machine or
emulator exists in this environment; evidence remains a clean
cross-link (fat LTO, `release-dist`) plus Mach-O inspection. First
run on Apple Silicon (macOS 11+) is still owed, and the binaries
remain ad-hoc signed, not Developer ID signed or notarized
(Gatekeeper quarantine note from §2 still applies).
