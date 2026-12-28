# RAPIDON — Usage

Light wheel (`rapidon-2027.1.0.1-py3-none-any.whl`), **no driver
binaries inside**: pure-Python SDK + the embedded Rust source
(`rapidon/other/source_code/`) for the self-build fallback. On
**first run** RAPIDON downloads the driver archive for your
platform (**android / linux-arm64 / linux-x86_64 / macos /
windows**, each with `render` + `norender`) from GitHub Releases,
verifies its SHA-256, and caches it in `~/.cache/rapidon`. No
ChromeDriver, no external Chromium, no Node.js at runtime.
Python ≥ 3.9 (`requires-python`; tested 2026-12-28 on CPython
3.9.25–3.15.2, every minor in between — see
`docs/packaging-python-compat.md`; 3.8 and older unsupported),
zero runtime dependencies (Selenium is optional, see below).

Developer: **AhmedAlhrrani** — https://t.me/maho_s9

> **Version:** release **2027-1-0.1** as named by the developer.
> PEP 440 (pip/PyPI) rejects that exact string
> (`packaging.version.Version("2027-1-0.1")` → `InvalidVersion`),
> so the packages carry the closest valid form with the same
> numbers: **`2027.1.0.1`** — that is what `pip show rapidon` and
> PyPI display, and what wheel filenames contain
> (`rapidon-2027.1.0.1-py3-none-any.whl`).

## Install

```bash
pip install rapidon            # light SDK; driver downloads on first run
pip install selenium           # only for the Selenium-shaped API
```

### Smart download (first run, SHA-256 verified)

`pip install rapidon` alone is enough. The first time a driver is
needed, RAPIDON downloads

```
https://github.com/Gisnsl/rapidon/releases/download/v2027.1.0.1/rapidon-<platform>.tar.xz
```

for the auto-detected platform, verifies the archive's **SHA-256**
against the manifest embedded in the wheel (`rapidon/_manifest.py`),
extracts `render/rapidon-driver[.exe]` + `norender/rapidon-driver[.exe]`
into `~/.cache/rapidon/bin/<platform>/`, and reuses the cache from
then on (both variants — switching import lines needs no second
download). Progress and the verification result print to stderr;
parallel processes wait on a lock instead of downloading twice.

> The download happens at **first run, not during `pip install`**:
> pip has no post-install hook a package may use for this — a real
> pip constraint, stated plainly.

If the download fails (offline, HTTP error) or the SHA-256 does not
match, RAPIDON prints a clear error, deletes the unverified
archive, **never executes it**, and falls back to the
embedded-source self-build below when possible.

### Pin a platform: `rapidon[<platform>]` extras

```bash
pip install "rapidon[android]"       # Termux/Android
pip install "rapidon[windows]"
pip install "rapidon[linux-arm64]"
pip install "rapidon[linux-x86_64]"
pip install "rapidon[macos]"
```

Each extra pulls a tiny marker package `rapidon-bin-<platform>`
(**no binary inside**) that makes first run download exactly that
platform's archive instead of auto-detecting. Same first-run timing
and SHA-256 verification as above.

The platform is otherwise auto-detected (`sys.platform` +
`platform.machine()`; Termux/Android via `sys.platform ==
"android"`, `$ANDROID_ROOT`, or a Termux `$PREFIX`). You never
download a driver separately by hand.

## Selenium-shaped API (the settled interface)

The import chooses the variant; everything after it is plain
Selenium usage. `norender` is the small, fast build (everything
except screenshot/print, which it refuses honestly with
`unsupported operation`). `render` adds screenshot + print-to-PDF.
Switching is changing one import line — never a silent substitution.

```python
from rapidon.norender import webdriver, By, Keys, Select
from rapidon.norender import WebDriverWait, expected_conditions as EC
# from rapidon.render import webdriver, By, Keys, Select   # + screenshot/PDF

driver = webdriver.Rapidon()          # spawns rapidon-driver (norender)
try:
    driver.get("https://example.com")
    box = WebDriverWait(driver, 10).until(
        EC.presence_of_element_located((By.ID, "q")))
    box.send_keys("rapidon", Keys.ENTER)

    # JavaScript, exactly like Selenium
    title = driver.execute_script("return document.title;")
    total = driver.execute_script(
        "return arguments[0] + arguments[1];", 20, 22)
    print(title, total, driver.current_url)

    # Network capture from inside the engine (not MITM)
    for req in driver.requests:
        print(req.method, req.url)
    for resp in driver.responses:
        print(resp.status_code, resp.url)
        if resp.url.endswith("/api/data"):
            print(resp.json())
finally:
    driver.quit()                     # session + driver process end
```

Render-only operations:

```python
from rapidon.render import webdriver, By

driver = webdriver.Rapidon()
driver.get("https://example.com")
driver.save_screenshot("page.png")    # render build only
pdf_base64 = driver.print_page()      # render build only
driver.quit()
```

Notes:

- `driver.requests` / `driver.responses` are capture objects
  (`.url`, `.method`, `.headers`, `.body`, `.response` /
  `.status_code`, `.text`, `.json()`, `.request`), also
  dict-compatible with the raw driver payload.
- For loopback/private test servers pass
  `webdriver.Rapidon(allow_private_network=True)` (the SSRF guard is
  on by default).
- `webdriver.Options()` and `webdriver.Remote(command_executor=...)`
  behave as in Selenium; `Remote()` with no executor spawns this
  variant's driver.
- Without Selenium installed the modules still import (RAPIDON's own
  Selenium-shaped classes stand in); creating a driver raises
  `ImportError` telling you to `pip install selenium`.

## Native API (no Selenium)

```python
import rapidon
from rapidon import expected_conditions as EC

# Direct HTTP
r = rapidon.get("https://example.com")
print(r.status_code, r.backend, r.text[:100])

s = rapidon.Session()
s.post("https://example.com/login", data={"user": "demo", "pass": "x"})
print(s.get("https://example.com/protected").text)

# Browser: real W3C WebDriver HTTP to a real rapidon-driver process
with rapidon.launch(profile=rapidon.Profile(
        user_agent="MyAgent/1.0", viewport=(1024, 768))) as browser:
    page = browser.new_page()
    result = page.goto("https://example.com")     # NavigationResult
    print(result.status_code, result.title)
    el = rapidon.WebDriverWait(page, 10).until(
        EC.element_to_be_clickable((rapidon.By.ID, "login-btn")))
    el.click()
    print(page.execute_script("return document.title;"))
    for resp in page.get_responses(url_contains="/api/", status=200):
        print(resp.status_code, resp.url, resp.json())
    page.screenshot("shot.png")                   # render driver
```

`rapidon.launch()` uses the **render** binary by default
(downloaded/cached exactly like the variant API).
Async equivalents (`launch_async`, `aget`, `AsyncSession`, …),
BiDi (`browser.bidi()`), CDP (`browser.cdp()`), HAR export/import,
profiles/identity, interception and the rest of the surface are
documented in the package README and `examples/`.

HTTP backend, honestly labelled: `response.backend` is `"native"`
when the optional PyO3 extension `rapidon._native` is importable,
otherwise `"stdlib"` (the wheel's backend). SOCKS proxies
need the native backend; on stdlib they raise instead of silently
going direct. A proxy never silently falls back to a direct
connection, in either backend.

## Self-build fallback (جاري التجميع)

If the first-run download fails (or no archive exists for your
platform/architecture), RAPIDON builds the driver itself from
the source embedded in the wheel
(`rapidon/other/source_code`) — no external source download:

```
جاري التجميع… building rapidon-driver (norender) from the embedded
source for platform <platform> — this happens once and the result
is cached in ~/.cache/rapidon
```

What it does, in order:

1. Finds `cargo` (`PATH`, `~/.cargo/bin`, `$CARGO_HOME/bin`, or a
   previous private install in the cache). If none exists, it
   installs a private rustup + stable toolchain into the cache
   (`<cache>/rustup`, `<cache>/cargo`; needs network, one time).
2. Copies the embedded source to `<cache>/source_code`.
3. Runs `cargo build --profile release-dist -p rapidon-webdriver`
   (norender adds `--no-default-features`) with
   `CARGO_TARGET_DIR=<cache>/target-<variant>`. A C linker is
   required (on Termux: `pkg install clang`).
4. Copies the result to
   `<cache>/bin/<platform>/<variant>/rapidon-driver[.exe]` and uses
   it. Later runs reuse the cache — the build happens once.

A lock file keeps parallel processes from building over each other;
later processes wait and then reuse the result. A failed build
raises `DriverNotFoundError` with cargo's output above it — never a
silent hang or a fabricated binary.

## Environment variables

| Variable | Effect |
|---|---|
| `RAPIDON_NORENDER_DRIVER_PATH` / `RAPIDON_RENDER_DRIVER_PATH` | Explicit binary for that variant (wins over everything except `driver_path=`; a path naming the other variant is refused) |
| `RAPIDON_DRIVER_PATH` | Explicit binary for either variant / `launch()` (refused if its name clearly names the other variant) |
| `RAPIDON_DRIVER_URL` | `launch()` connects to an already-running driver instead of spawning one |
| `RAPIDON_PLATFORM_OVERRIDE` | Force the platform whose archive downloads / cache is used (testing / unusual machines). Legacy PATH/checkout binaries are then skipped, since they declare no platform |
| `RAPIDON_NO_DOWNLOAD=1` | Never download; use cache/self-build only |
| `RAPIDON_DOWNLOAD_BASE_URL` | Mirror base URL replacing the GitHub Releases prefix (archive file name appended; embedded SHA-256 still enforced) |
| `RAPIDON_CACHE_DIR` | Cache root for downloaded/self-built binaries, copied source, cargo target and private rustup (default `~/.cache/rapidon`; `%LOCALAPPDATA%\rapidon\cache` on Windows) |
| `RAPIDON_NO_SELF_BUILD=1` | Never self-build; raise `DriverNotFoundError` listing every location searched |
| `RAPIDON_FORCE_REBUILD=1` | Rebuild from embedded source even if a cached binary exists (refreshes the cached source copy too) |
| `RAPIDON_DRIVER_TOKEN` | Auth token sent to the driver (`Authorization: Bearer …`) and passed as `--auth-token` when spawning |

Binary resolution order (variant API): `driver_path=` argument →
`$RAPIDON_<VARIANT>_DRIVER_PATH` → `$RAPIDON_DRIVER_PATH` → legacy
bundled `rapidon/bin/<platform>/<variant>/rapidon-driver[.exe]` →
cached downloaded/self-built binary → legacy
`rapidon/bin/rapidon-driver-<variant>`, `PATH`, `./`, checkout
`target/…` → first-run download from GitHub Releases (SHA-256
verified) → self-build from embedded source. An
explicit-but-invalid path is an error, never a silent fallthrough,
and the other variant is never substituted.

## Honest limits

- RAPIDON is its own engine (vendored Obscura core), not Chromium:
  pages that depend on exact Chrome behaviour may differ. Measured
  conformance is in `docs/WPT.md` (official WPT `webdriver/tests`:
  classic render 99.92%, total render 87.17% — not 100%).
- `norender` has no screenshot/print/layout geometry; it says
  `unsupported operation` instead of faking results.
- No CAPTCHA/Cloudflare bypass, no "undetectable" claims, Bluetooth
  is permanently out of scope.
- First run needs network once (the 37–45 MB platform archive from
  GitHub Releases) unless a driver is already cached, an explicit
  path is given, or the self-build fallback runs. After that,
  everything is offline from the cache.
