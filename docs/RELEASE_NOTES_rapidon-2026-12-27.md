# Corrected GitHub release description — `rapidon-2026-12-27` (READY, NOT APPLIED)

Status: prepared 2026-12-27 (task 17). The live release description
was **not** touched — applying this text is the owner's/coordinator's
step on his explicit order. The old description named only the 3
round-6 packages; the release actually carries 9 assets including
the round-8 Linux aarch64 and Windows packages. Paste everything
below the line as the release body.

---

## RAPIDON — native headless browser + own W3C WebDriver + HTTP automation

Rust core, Python SDK. No Selenium wrapper, no ChromeDriver, no
external Chromium process, no Node.js at runtime. Fully headless.
Developer: AHMED ALHRRANI — https://t.me/maho_s9

Completion: **179/179 = 100% of the project's strict internal
denominator** (docs/COMPLETION.md in the source package; 7
out-of-scope rows excluded). This is not a WPT figure — the official
WPT `webdriver/tests` result is not published yet. Measured Selenium
Remote subset: 41/41 (Selenium 4.55).

### Assets (9)

| Asset | Size (B) | SHA-256 | Verification |
|---|---:|---|---|
| `rapidon-driver-linux-x86_64-norender-round6.tar.xz` | 15,548,268 | `30d34680550bf54b3d3521f581ba436c4964dab782f1621b59dbfbc07e9bbb0b` | Full driver suites headless (round 6) |
| `rapidon-driver-linux-x86_64-render-round6.tar.xz` | 28,353,440 | `58efb99ed4ca5fe79583e2001bcdaa2ab322cdcdc67fe92f30ee67e7016eb697` | Full driver suites headless (round 6) |
| `RAPIDON-source-round6.tar.xz` | 18,891,408 | `4608aa9c3bcf28098b698a8d6aca2d00c00b30333a06ffe432b8ff7de2d2e45d` | Source of the round-6 line |
| `rapidon-termux-arm64-norender.tar.xz` | 13,244,844 | `a4b5c7867439bb7d9ffe8f3b84e9ab3665cb0409bf9daacf851f0dc5f8ebd878` | qemu+Bionic 20/20; **owner device run 2026-12-27**: `rapidon-http --help`, `rapidon-driver --help`, HTTPS/HTTP2 request, session creation OK on Termux |
| `rapidon-termux-arm64-render.tar.xz` | 26,019,844 | `6a80df851931530c70a6166c7768561d9412be7a2c44b02516c90e24e828a62a` | qemu+Bionic 20/20 incl. screenshot; device run pending |
| `rapidon-driver-linux-aarch64-norender-round8.tar.xz` | 13,722,672 | `46af64ce3d52c71a4423a1ce10cbf8c3f9adf4075c29c10fa23e57c571018ed0` | qemu-aarch64 smoke 22/22 (status→session→goto→find→click→screenshot-unsupported→quit); glibc ≥ 2.34; real ARM64 hardware unverified |
| `rapidon-driver-linux-aarch64-render-round8.tar.xz` | 26,217,188 | `dfc470f4329ca87ea2df9d8101ddcffb9e150a8e56088994fa8bc6f8b7fc6cbb` | qemu-aarch64 smoke 22/22 incl. PNG screenshot 21,438 B; glibc ≥ 2.35; real hardware unverified |
| `rapidon-driver-windows-x86_64-norender-round8.zip` | 21,004,502 | `3b2a7781c7a8848ff910db9657215f25309cf57add35bde2a3dbea5b34b7b129` | Wine 9.0 smoke 23/23; real Windows unverified; needs VC++ Redistributable 2015–2022 x64; unsigned exe |
| `rapidon-driver-windows-x86_64-render-round8.zip` | 35,440,014 | `bb9a2604084cec174fbb0085269ef46b0e246f3a6812e6423c13323cfaa9e3fe` | Wine 9.0 smoke 23/23 incl. PNG screenshot 21,383 B; real Windows unverified; VC++ redist; unsigned |

`norender` = smaller build, screenshot/print return an honest
`unsupported operation`; everything else (navigation, DOM, JS,
capture/HAR, WebDriver, BiDi, CDP) is identical. `render` adds
screenshot/print.

### Honest limits

- No CAPTCHA/Cloudflare bypass, no "undetectable" claims.
- Unsupported commands return explicit `unsupported operation`.
- Linux aarch64 proven under qemu and Windows under Wine only —
  neither is a real-device proof yet. Termux render variant and
  full on-device smoke are pending.
- Proxy failure is an error, never a silent direct fallback.
