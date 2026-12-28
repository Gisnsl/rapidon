# RAPIDON — Round 8: Linux ARM64 + Windows x86_64 (2026-12-27)

Both architectures built, tested and packaged in parallel at the owner's
order. Detail: `docs/round8-linux-aarch64.md`, `docs/round8-windows.md`.
Nothing published.

## Linux ARM64 (aarch64-unknown-linux-gnu)

- Official rusty_v8 prebuilt exists for this target (unlike Android);
  no V8 source build. Cross: clang 23 + lld, Debian bookworm arm64
  glibc sysroot. release-dist profile, runtime bootstrap.
- ELF aarch64 PIE; deps only libgcc_s/libm/libc + loader; measured
  glibc floor: norender 2.34, render 2.35 (Debian 12+ / Ubuntu 22.04+).
- qemu-aarch64 8.2.2 + glibc sysroot, headless (no DISPLAY):
  **norender 22/22 PASS, render 22/22 PASS** incl. valid screenshot PNG.
  Emulation timings are not device performance.
- Sizes: norender binary 57,347,360 B, tar.xz 13,722,672 B;
  render binary 76,221,728 B, tar.xz 26,217,188 B.
- Packages in ~/workspace/:
  `rapidon-driver-linux-aarch64-norender-round8.tar.xz`
  (SHA-256 46af64ce3d52c71a4423a1ce10cbf8c3f9adf4075c29c10fa23e57c571018ed0),
  `rapidon-driver-linux-aarch64-render-round8.tar.xz`
  (SHA-256 dfc470f4329ca87ea2df9d8101ddcffb9e150a8e56088994fa8bc6f8b7fc6cbb).
  Clean-extract hash = tested binary hash.
- Honest limits: no real Linux ARM64 device run yet; musl/Alpine not
  built, so M3 stays out-of-scope in COMPLETION.md.

## Windows x86_64

- `rapidon-driver.exe` norender + render, target x86_64-pc-windows-msvc
  via cargo-xwin 0.25.0 + clang-cl 23 + lld-link. MSVC chosen because
  rusty_v8 prebuilt exists for windows-msvc (200) and not windows-gnu
  (404). One code fix: platformName/os.name now report the real OS.
- Wine 9.0, headless: **norender 23/23 PASS, render 23/23 PASS** incl.
  real screenshot PNG 21,383 B. Wine timings are not Windows performance.
- DLL deps (objdump): 22 imported, all in-box Windows 10/11 except
  VCRUNTIME140.dll + VCRUNTIME140_1.dll (VC++ Redistributable
  2015-2022 x64; link in README inside each zip). exe is unsigned.
- Sizes: norender exe 55,344,640 B, zip 21,004,502 B;
  render exe 75,645,952 B, zip 35,440,014 B.
- Packages in ~/workspace/:
  `rapidon-driver-windows-x86_64-norender-round8.zip`
  (SHA-256 3b2a7781c7a8848ff910db9657215f25309cf57add35bde2a3dbea5b34b7b129),
  `rapidon-driver-windows-x86_64-render-round8.zip`
  (SHA-256 bb9a2604084cec174fbb0085269ef46b0e246f3a6812e6423c13323cfaa9e3fe).
- Honest limits: Wine success is not real-Windows proof; SmartScreen,
  firewall, NTFS paths, console encoding, long-run stability and speed
  await a real Windows device (5-step checklist in round8-windows.md).
  No Windows wheel, rapidon.exe CLI or librapidon DLL this round.

## Completion

COMPLETION.md denominator unchanged at 179/179; M2 (Windows) and M3
(Linux aarch64/musl) remain out-of-scope rows updated with what is now
proven. Architectures with full driver: Linux x86_64, Android ARM64
(device-proven by owner), Linux ARM64 (qemu-proven), Windows x86_64
(Wine-proven).

## Independent package smoke re-run (task 16, 2026-12-27)

Re-run from the packaged files in ~/workspace/ themselves (clean
extract to /tmp, not the dist/ build binaries), headless
(DISPLAY/WAYLAND_DISPLAY unset), using the existing harnesses
`tests/linux_aarch64_harness_test.py` and `tests/windows_wine_test.py`.
Package SHA-256 re-verified before extraction and identical to the
values above (aarch64 norender 46af64ce…, render dfc470f4…;
Windows norender 3b2a7781…, render bb9a2604…). Smoke chain per
variant: --version → /status → session → goto /js → title → JS →
find/click → goto /elements → clear/send_keys/value → counter click
→ screenshot → capture/HAR → session delete (quit) → driver ready.

| Package | Runner | Result | Screenshot | Timings (emulation, not device) |
|---|---|---|---|---|
| linux-aarch64 norender round8 (13,722,672 B) | qemu-aarch64 8.2.2, -cpu cortex-a76, bookworm glibc sysroot | **22/22 PASS**, exit 0 | explicit unsupported (honest) | cold_open 0.264 s, session 0.044 s, goto_js 5.46 s |
| linux-aarch64 render round8 (26,217,188 B) | same | **22/22 PASS**, exit 0 | valid PNG 21,438 B | cold_open 0.195 s, session 0.095 s, goto_js 4.826 s |
| windows-x86_64 norender round8 (21,004,502 B) | Wine 9.0 (wine-9.0 Ubuntu 9.0~repack-4build3) | **23/23 PASS**, exit 0 | honest unsupported | cold_open 4.712 s, session 0.012 s, goto_js 0.322 s |
| windows-x86_64 render round8 (35,440,014 B) | same | **23/23 PASS**, exit 0 | PNG 21,383 B | cold_open 9.204 s, session 0.016 s, goto_js 0.457 s |

Environment note (measured, not hidden): no system `wine` binary was
present in this VM at re-run time; Wine 9.0 was extracted from the
cached Ubuntu .debs in ~/workspace/.apt/cache/archives/ into
target/smoke16-wine-root/ (wineserver wrapper path patched to the
extract, zlib1.dll from libz-mingw-w64 copied into the prefix
system32) and run with a fresh prefix. Same Wine version as the
original round-8 run; results above are from that setup.
qemu-aarch64 came from ~/workspace/tools/qemu-user/usr/bin/.

Termux (device, owner, 2026-12-27): norender package downloaded and
run on his phone — `rapidon-http --help`, `rapidon-driver --help`,
HTTPS request over HTTP/2, session creation all worked. No full
smoke chain, render-variant run, or timings on device yet; see
docs/ANDROID.md. Real Linux ARM64 hardware and real Windows remain
UNVERIFIED (qemu/Wine ≠ device).
