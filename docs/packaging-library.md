# RAPIDON packaging — library worker report (2026-12-28)

Scope: `python/` SDK packaging — one universal wheel with every
platform binary + embedded source, a light `rapidon-core` + extras
path, self-build fallback, usage/README/assets, and the wheel build
script. Binary workers stage drivers in parallel under
`release-2026-12-28/staging/<platform>/<variant>/`; this report
states exactly what the final merge must run. **No final wheel was
built from incomplete staging, and nothing was published.**

## Version: 2027-1-0.1 → `2027.1.0.1` (PEP 440)

The developer named the release **2027-1-0.1**. Verified with pip's
vendored packaging library:

```
Version("2027-1-0.1")  -> InvalidVersion
Version("2027.1-0.1")  -> InvalidVersion
Version("2027.1.0.1")  -> 2027.1.0.1
```

pip/PyPI reject the written form, so every package carries the
closest valid form with the same numbers, **`2027.1.0.1`**
(`pyproject.toml`, `rapidon.__version__`, User-Agent, wheel
filenames, `Requires-Dist` pins). README/USAGE state both forms:
2027-1-0.1 as named, 2027.1.0.1 as displayed by pip/PyPI.

## Distribution design (tested, not asserted)

pip extras can only **add** dependencies; they cannot subtract
binaries from the base package. A light `rapidon[android]` therefore
cannot coexist with a full `rapidon` in one distribution. The
shipped design:

| Install | Wheel(s) | Contents |
|---|---|---|
| `pip install rapidon` (default, everything) | `rapidon-2027.1.0.1-py3-none-any.whl` | SDK + drivers for android/linux-arm64/linux-x86_64/macos/windows × render/norender (`rapidon/bin/<platform>/<variant>/rapidon-driver[.exe]`) + embedded source (`rapidon/other/source_code`) |
| `pip install "rapidon-core[android]"` (light, one platform) | `rapidon_core-2027.1.0.1-py3-none-any.whl` + `rapidon_bin_android-2027.1.0.1-py3-none-any.whl` | SDK + embedded source + self-build; extra pulls exactly one `rapidon-bin-<platform>` |
| `pip install rapidon-core` | core only | SDK + source; self-builds on first driver use |

Extras: `[android] [windows] [linux-arm64] [linux-x86_64] [macos]`,
each `Requires-Dist: rapidon-bin-<platform>==2027.1.0.1`.
`rapidon-bin-<platform>` ships only
`rapidon/bin/<platform>/{render,norender}/rapidon-driver[.exe]`
(no `__init__.py`), merging into `rapidon-core`'s package directory
at install time. `rapidon` and `rapidon-core` both provide the
`rapidon` package — install one, never both (documented in
README/USAGE). All seven wheels are `py3-none-any`, same version.

The embedded source is **inside every SDK wheel** (full and core),
so the «جاري التجميع» self-build works from the wheel alone with no
external source download. It is a clean tree: `Cargo.toml`,
`Cargo.lock`, `crates/`, `vendor/` (Obscura), `cpp/`, `LICENSES`,
`NOTICE` — no `target/`, no `.git`, vendored non-build material
(sponsor images, docs, skills, scoop, render-repros, scripts,
tools) pruned, and the `python-native` workspace member removed
from the copied `Cargo.toml` (driver build does not need the PyO3
crate). The PyO3 extension `rapidon._native` is **not** in the
universal wheel; HTTP uses the labelled stdlib backend there
(`response.backend`), native when separately built/importable.

## Runtime resolution (`rapidon/_bootstrap.py`, `_variant.py`)

Interface unchanged: `from rapidon.norender import webdriver, By`,
`driver = webdriver.Rapidon()` (same for `render`).
`detect_platform()`: `RAPIDON_PLATFORM_OVERRIDE` verbatim, else
win32→windows, darwin→macos, Android/Termux (`sys.platform ==
"android"`, `$ANDROID_ROOT`/`$ANDROID_DATA`, Termux `$PREFIX`,
`/data/data/com.termux`)→android, linux+aarch64→linux-arm64,
linux+x86_64→linux-x86_64, else `None` (self-build).

Resolution order (explicit-but-invalid is an error; the other
variant is never substituted): `driver_path=` →
`$RAPIDON_<VARIANT>_DRIVER_PATH` → `$RAPIDON_DRIVER_PATH` → bundled
`rapidon/bin/<platform>/<variant>/rapidon-driver[.exe]` → cached
self-built binary → legacy package `bin/rapidon-driver-<variant>`,
`PATH`, `./`, checkout `target/…` (skipped under
`RAPIDON_PLATFORM_OVERRIDE`) → self-build. `rapidon.launch()` /
`selenium_driver()` use the bundled/cached/self-built **render**
binary by default. `driver.requests` / `driver.responses` were
added to the Selenium driver (in-engine capture endpoints, same
objects as `page.requests`).

Two real bugs found by the install tests and fixed:

1. pip does not preserve the executable bit on package data: the
   bundled driver arrived mode 0644 and resolution fell through to
   self-build. `ensure_executable()` now chmods it back on lookup
   (best effort; read-only site-packages falls through honestly).
   The wheel also sets Unix `create_system` + `0o755` external
   attrs for installers that do honour them.
2. `_find_cargo` ignored the passed environment's `PATH`.

## Self-build («جاري التجميع»)

When no bundled/cached binary exists: prints «جاري التجميع…»,
finds cargo (`PATH`, `~/.cargo/bin`, `$CARGO_HOME/bin`, cache) or
installs a private rustup+stable into the cache
(`<cache>/rustup`, `<cache>/cargo`), copies embedded source to
`<cache>/source_code`, runs `cargo build --profile release-dist
-p rapidon-webdriver` (norender: `--no-default-features`) with
`CARGO_TARGET_DIR=<cache>/target-<variant>`, caches the result at
`<cache>/bin/<platform>/<variant>/rapidon-driver[.exe]`. Cache root:
`$RAPIDON_CACHE_DIR` or `~/.cache/rapidon`
(`%LOCALAPPDATA%\rapidon\cache` on Windows). Lock file serialises
parallel builds. `RAPIDON_NO_SELF_BUILD=1` disables (error lists
searched locations); `RAPIDON_FORCE_REBUILD=1` rebuilds and
refreshes the cached source. A C linker is required (Termux:
`pkg install clang`); failure raises `DriverNotFoundError` with
cargo output above it.

### Real self-build test (this machine)

Clean venv, full trial wheel installed, empty `~/.cache/rapidon`,
no cargo on `PATH`: resolution printed «جاري التجميع», installed a
private rustup (stable, rustc 1.101.0) into the cache, copied the
embedded source to `~/.cache/rapidon/source_code`, and ran
`cargo build --profile release-dist -p rapidon-webdriver
--no-default-features`. **Result: success** —
`~/.cache/rapidon/bin/linux-x86_64/norender/rapidon-driver`,
61,197,392 B, `GET /status` → `ready: true`. Total wall time
3,344.2 s (55.7 min) including rustup install, crates.io downloads
and heavy contention from the parallel binary workers on this
1.5-CPU-quota VM (cargo itself reported 50m 54s); an uncontended
machine will be far faster, but no uncontended number is claimed.
Note: this run was triggered by bug (1) above before its fix; after
the fix the bundled binary is selected directly and the cached
self-built binary is the fallback. The unknown-platform override
path (`RAPIDON_PLATFORM_OVERRIDE`) is covered by unit tests with a
fake cargo; the real compile above is the one full norender build.

## Wheel build script

`tools/build_wheel.py` (stdlib only, no maturin/setuptools/network):

```bash
python3 tools/build_wheel.py --mode all     # full + core + 5× bin, strict
python3 tools/build_wheel.py                # full only
python3 tools/build_wheel.py --mode core
python3 tools/build_wheel.py --mode bin --platform android
python3 tools/build_wheel.py --allow-missing  # TRIAL only -> dist-trial/
```

Strict mode refuses incomplete staging and names every missing
`platform/variant` binary. Default staging:
`release-2026-12-28/staging/`, output `python/dist/` (trial:
`python/dist-trial/`). It syncs `assets/` → `python/assets/`,
embeds `python/USAGE.md` as `rapidon/USAGE.md`, writes proper
METADATA/WHEEL/RECORD (sha256), and prints per-component sizes.
`python/pyproject.toml` is setuptools-based (pure package +
package-data) for `pip install .` from a staged tree; version
2027.1.0.1.

## Measured sizes

Trial build (`--mode all --allow-missing`, staging = real
linux-x86_64 norender binary 60,370,000 B + tiny fake scripts for
the other nine slots — trial only, never a release):

| Component | Uncompressed | In wheel (deflate) |
|---|---:|---:|
| SDK (`rapidon/*.py` + USAGE.md) | 301,934 B | ~77 KB |
| Embedded source (`rapidon/other/source_code`, 608 files) | 33,847,773 B | 16,947,328 B |
| One real norender binary (linux-x86_64) | 60,370,000 B | 22,447,084 B (bin/ total) |

| Trial wheel | Size |
|---|---:|
| `rapidon-2027.1.0.1-py3-none-any.whl` (full, 1 real + 9 fake) | 39,658,813 B |
| `rapidon_core-2027.1.0.1-py3-none-any.whl` (SDK + source) | 17,209,785 B |
| `rapidon_bin_linux_x86_64-2027.1.0.1-…` (real norender + fake render) | 22,448,678 B |
| `rapidon_bin_<other>-…` (fake binaries) | ~1.8 KB each |

Final-size estimate (labelled estimate, to be replaced by measured
numbers at merge): documented round-11 linux binaries are render
81,001,560 B / norender 61,262,928 B; at the measured deflate ratio
(~0.37) one platform's bin wheel ≈ 52 MB, so the full wheel
(core 17.2 MB + 5 platforms) ≈ **275 MB**, and
`rapidon-core[<platform>]` ≈ **69 MB** total download. The embedded
source's share of every SDK wheel is 16.9 MB compressed — the price
of self-build-from-the-wheel, per the developer's direction.

## Tests run

- `python/tests/test_bootstrap.py` (new, 8 tests): platform matrix
  (win/darwin/android/Termux/linux-arm64/linux-x86_64/unknown/
  override), cache dir, bundled lookup + no variant substitution,
  chmod restoration, self-build logic with a fake cargo (real
  subprocess/files: exact cargo arguments per variant, source copy,
  cache reuse, render omits `--no-default-features`),
  `RAPIDON_NO_SELF_BUILD`, override→self-build resolution, explicit
  paths win + wrong-variant refusal. **8/8 OK.**
- `test_norender_render_imports.py`: updated for bundled path
  naming + `RAPIDON_NO_SELF_BUILD` in resolution test. Import/
  resolution legs OK; live legs skip without Selenium here (run
  for real in the venv test below).
- Clean venv + local `--find-links`:
  `pip install "rapidon-core[linux-x86_64]" selenium` installed
  exactly `rapidon-core` + `rapidon-bin-linux-x86_64` (+selenium);
  `site-packages/rapidon/bin/` contains only `linux-x86_64`.
  Real session: bundled norender binary auto-selected, page load,
  `execute_script` → 42, `driver.requests`/`driver.responses`
  captured both the document and a `fetch('/api/data')` (200).
  **SESSION OK.**
- Clean venv, final-code trial wheels (2027.1.0.1):
  `pip install "rapidon-core[linux-x86_64]"` from `--find-links`
  → only `linux-x86_64` under `rapidon/bin/`, real session OK
  (title, `execute_script` 42, requests/responses captured).
  Full trial wheel in another clean venv → all five platform
  dirs present, bundled linux-x86_64 norender auto-selected,
  real session OK. (Trial staging: real linux-x86_64 norender +
  fake scripts elsewhere; the other platforms' binaries were not
  yet staged, so their wheels are logic-tested only.)

## Final merge checklist (coordinator)

1. Wait for all ten staged binaries:
   `release-2026-12-28/staging/{android,linux-arm64,linux-x86_64,macos,windows}/{render,norender}/rapidon-driver[.exe]`
   (at report time only `linux-x86_64/norender/rapidon-driver`
   (61,307,984 B) had landed; android/linux-arm64/windows dirs
   existed empty and macos was absent).
2. `python3 tools/build_wheel.py --mode all` (strict; no
   `--allow-missing`) → seven wheels in `python/dist/`; record the
   printed sizes and replace the estimate above.
3. Smoke-test the final full wheel in a clean venv (install,
   `find_binary()` per variant, one real session) and one
   `rapidon-core[<platform>]` install.
4. Assemble the **single delivery archive**
   `RAPIDON-2027-1-0.1.tar.xz` (developer direction: one file, no
   multiple assets/links): top-level `android/ linux-arm64/
   linux-x86_64/ macos/ windows/` (each `render/` + `norender/`),
   `other/source_code/`, `wheels/` containing the full `rapidon`
   wheel + `rapidon-core` + five `rapidon-bin-<platform>` wheels,
   plus `README.md`, `USAGE.md` and the icon/banner assets. The
   GitHub Release carries this one archive as its sole asset.
   Publishing (PyPI and/or Release) is by the developer's hand
   only; never publish a trial/`dist-trial` wheel.

## Files changed

- `python/rapidon/_bootstrap.py` (new), `_variant.py`,
  `browser.py` (bundled render default), `selenium_driver.py`
  (`driver.requests/responses`), `__init__.py`, `http_client.py`
  (version 2027.1.0.1, native-backend honesty)
- `python/pyproject.toml` (setuptools, pure, 2027.1.0.1),
  `python/MANIFEST.in` (new), `python/USAGE.md` (new),
  `python/README.md`, `README.md` (banner/icon, install paths,
  measured comparison, honest limits, developer line)
- `assets/icon.svg`, `assets/banner.svg` (+ `python/assets/` copies)
- `tools/build_wheel.py` (new), `python/tests/test_bootstrap.py`
  (new), `python/tests/test_norender_render_imports.py`
- Trial artifacts under `python/build/` (fake staging, trial
  wheels, test venvs) — scratch, not deliverables.
