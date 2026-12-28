# RAPIDON — Round 8: Windows x86_64 driver

Date: 2026-12-27. Nothing published. Real-Windows run still
UNVERIFIED — all execution evidence is Wine 9.0 on Linux.

## Headline

`rapidon-driver.exe` now builds for Windows x86_64 in both variants
(norender + render), release-dist profile (opt-level s, fat LTO,
codegen-units 1, strip), and passes the full WebDriver harness
**23/23 under Wine 9.0** in both variants, including a real PNG
screenshot on render. This is not yet proof on a physical Windows
machine (see "Honest limits").

## Build path (and why)

- Target: `x86_64-pc-windows-msvc` via **cargo-xwin 0.25.0**
  (downloads the MSVC CRT + Windows SDK), compiling C/C++ deps
  (ring etc.) with clang-cl 23 and linking with lld-link.
- Why not `x86_64-pc-windows-gnu` (mingw): the `v8` crate (150.4.0)
  downloads a rusty_v8 prebuilt named by the literal target triple.
  Verified 2026-12-27: `rusty_v8_release_x86_64-pc-windows-msvc.lib.gz`
  exists (HTTP 200), `rusty_v8_release_x86_64-pc-windows-gnu.lib.gz`
  is 404. So gnu would mean building V8 from source for mingw
  (unsupported upstream configuration); msvc uses the official
  prebuilt, same as Deno's own Windows builds.
- No stealth/wreq in the driver tree, so no BoringSSL/CMake cross
  build was needed. Native deps were ring (cc/clang-cl) and the
  rusty_v8 static lib.
- Cross-compilation automatically selects the runtime bootstrap in
  obscura-js `build.rs` (same as Android, round 7): no V8 snapshot,
  bootstrap parsed per isolate/frame. Desktop Linux build
  unchanged.
- Commands (from `~/workspace/RAPIDON`, rustup/cargo in
  `~/workspace/tools`, llvm-23 on PATH):

  ```bash
  rustup target add x86_64-pc-windows-msvc
  cargo install cargo-xwin --locked   # 0.25.0 used here
  cargo xwin build --target x86_64-pc-windows-msvc \
      --profile release-dist -p rapidon-webdriver \
      --no-default-features          # norender
  cargo xwin build --target x86_64-pc-windows-msvc \
      --profile release-dist -p rapidon-webdriver   # render
  ```

  Build logs: `target/round8-windows/logs/build-{norender,render}.log`
  (11m53s / 11m56s on the contended 1.5-CPU VM, incl. SDK download
  and V8 prebuilt download on the first build).

## One code change

`crates/rapidon-webdriver/src/main.rs`: `/status` `os.name`, the
session capability `platformName`, and the platformName capability
check were hardcoded to `"linux"`. They now report/accept the real
host (`std::env::consts::OS`, W3C spelling `windows`/`linux`/`mac`/
`android`). Linux behavior is unchanged; on Windows a client asking
for `platformName: "windows"` is accepted and `"linux"` is rejected
with a named error. No other source changes were needed — the
unix-only code paths (file modes, SIGTERM handling) were already
`cfg(unix)`-gated.

## Binaries

PE32+ console (CUI) x86-64, subsystem 6.0, in `dist-windows/`:

| Binary | Size | xz-9 | SHA-256 |
|---|---:|---:|---|
| rapidon-driver-windows-x86_64-norender.exe | 55,344,640 B | 14,857,844 B | `79974990…3edc0` |
| rapidon-driver-windows-x86_64-render.exe | 75,645,952 B | 27,566,724 B | `440826ce…d8d01aa` |

For scale: Linux round6 norender 60,230,736 B / xz 15,404,944 B;
render 79,912,024 B / xz 28,108,164 B. The Windows builds are
slightly smaller. The `.pdb` files (~40 MB) are build artifacts and
are not shipped.

## DLL dependencies (objdump -p, both variants identical)

22 imported DLLs. All ship with Windows 10/11 **except two**:

- `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` — Microsoft Visual C++
  Redistributable 2015–2022 (x64). Most machines already have it.
  If missing, Windows shows a "VCRUNTIME140.dll was not found"
  dialog at startup; install from
  https://aka.ms/vs/17/release/vc_redist.x64.exe . This requirement
  is stated in the README inside each zip. (App-local bundling of
  the two DLLs is permitted by Microsoft but was not done: the only
  copies reachable here were Wine's own implementations, which must
  not be redistributed as Microsoft's.)
- In-box: `kernel32.dll`, `ntdll.dll`, `ws2_32.dll`, `bcrypt.dll`,
  `bcryptprimitives.dll`, `ADVAPI32.dll`, `winmm.dll`,
  `dbghelp.dll` (the last two are linked by the v8 crate),
  `api-ms-win-core-synch-l1-2-0.dll`, and 11 `api-ms-win-crt-*.dll`
  (UCRT, in-box since Windows 10; on Windows 7/8 they would need
  the UCRT update KB2999226 — Windows 7/8 are not a target).
- No `MSVCP140.dll`/`msvcprt` import: nothing from the C++ standard
  library is needed at load time despite the v8 crate asking the
  linker for it.
- No delay-load imports.

## Wine evidence (23/23 both variants)

Harness: `tests/windows_wine_test.py` (new; same checks as the
Android harness plus --version, os.name/platformName, and
screenshot). Wine `wine-9.0 (Ubuntu 9.0~repack-4build3)`, win64
prefix, `DISPLAY`/`WAYLAND_DISPLAY` unset (fully headless), project
test server on loopback. Logs:
`target/round8-windows/logs/wine-{norender,render}-final.log`.

Both variants PASS all 23: `--version` prints
`rapidon-driver 0.1.0` exit 0; `/status` ready with
`os.name == "windows"`; session create with
`platformName == "windows"`; goto `/js` + title; execute JS
(arithmetic + DOM); click mutates DOM; goto `/elements`;
clear + send_keys + value readback; counter click; network capture
contains `/js` and `/elements`; HAR 1.2 entries include `/js`;
session delete; driver still ready after delete. Variant leg:
norender screenshot returns the honest unsupported error; render
screenshot is a valid PNG (21,383 B).

Timings under Wine (emulation/translation layer, contended VM —
not Windows performance): cold spawn→/status 2.229 s (norender) /
2.025 s (render), session create 0.013 s / 0.008 s, first goto
0.106 s / 0.116 s. Wine process startup dominates the cold number;
no Windows speed claim is made from these.

Gotcha found and fixed in the harness: a Wine prefix does not fit
this VM's 512M `/tmp` tmpfs — prefix creation fails halfway and
then `api-ms-win-crt-*.dll` imports fail to resolve
(`c0000135`). The harness default prefix now lives under
`target/round8-windows/wine-prefix`.

## Packages (in `~/workspace/`)

Zip (deflate-9, so Windows Explorer opens it natively; xz sizes
above are for scale only). Each contains `rapidon-driver.exe`,
`README-WINDOWS.txt` (requirements incl. VC++ redist, run
instructions, honest verification status), `SHA256SUMS`.
Contents verified by re-reading the zips and re-hashing the exe.

| Package | Size | SHA-256 |
|---|---:|---|
| `rapidon-driver-windows-x86_64-norender-round8.zip` | 21,004,502 B | `3b2a7781…b7b129` |
| `rapidon-driver-windows-x86_64-render-round8.zip` | 35,440,014 B | `bb9a2604…a9e3fe` |

## Honest limits — what Wine does not prove

- **No real Windows machine has run this binary.** Wine proves the
  PE loads, imports resolve against Wine's DLL implementations,
  and the WebDriver surface works through Wine's Win32 layer. It
  does not prove: real Microsoft DLL behavior (incl. the actual
  VC++ redist present/absent), Windows Defender/SmartScreen
  reaction to an unsigned exe, the Windows Firewall prompt on
  first bind (expected when binding beyond loopback; loopback
  usually prompts too on first run for a new program), real path
  handling (`C:\...`, userDataDir/downloadDir on NTFS), console
  codepage behavior for non-ASCII output, long-session stability,
  or startup/session speed on Windows.
- The exe is **unsigned**; SmartScreen will warn on first download
  run ("Windows protected your PC" → More info → Run anyway) until
  a code-signing certificate exists.
- Runtime bootstrap (no V8 snapshot) applies on Windows as on
  Android; its startup cost on real Windows is unmeasured.
- Windows wheel / `rapidon.exe` CLI / librapidon DLL were not in
  this round's scope; only `rapidon-driver.exe` (both variants).
- M2 in `docs/COMPLETION.md` therefore stays ⛔ (excluded from the
  denominator) until a real-Windows run is verified; the row now
  records what is proven.

## Real-Windows checklist (for the owner's machine)

1. Unzip, run `rapidon-driver.exe --version` → `rapidon-driver 0.1.0`.
   (Missing VCRUNTIME140.dll dialog ⇒ install the VC++ redist
   above, retry.)
2. `rapidon-driver.exe --port 4444 --allow-private-network`, allow
   through Windows Firewall if prompted.
3. Open http://127.0.0.1:4444/status → `ready: true`,
   `os.name: "windows"`.
4. Drive one session (Selenium Remote or the Python SDK): goto a
   page, execute JS, find/click/type, capture + HAR; render:
   screenshot PNG.
5. Report timings (cold start, session, goto) from that machine.
