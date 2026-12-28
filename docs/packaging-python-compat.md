# RAPIDON Python compatibility — measured 2026-12-28

Declared floor, unchanged: **`requires-python = ">=3.9"`**
(`python/pyproject.toml`, and `Requires-Python: >=3.9` written by
`tools/build_wheel.py` into every wheel). Every CPython minor from
3.9 to 3.15 was installed and tested for real on 2026-12-28; the
table below is the evidence, not a claim. Python 3.8 and older are
**not supported** — see the named blocker below.

## Method

- Interpreters: `uv python install` (uv 0.13.10, installs kept in
  `~/workspace/tools/uv-python`) for 3.8.20, 3.9.25, 3.10.22,
  3.11.18, 3.13.18, 3.14.10, 3.15.2; the system CPython 3.12.3
  (`/usr/bin/python3.12`) for 3.12. 3.15.2 is a stable release in
  uv's catalogue, not an alpha; 3.16.0a2 was available and was
  **not** tested (pre-release, out of scope).
- Artifact under test: the light wheel
  `release-2026-12-28/wheels/rapidon_core-2027.1.0.1-py3-none-any.whl`,
  installed into a clean venv per version (`uv venv` + `uv pip
  install <wheel> selenium`). Its `rapidon/*.py` files were verified
  byte-identical (SHA-256) to the current `python/rapidon/` source
  before testing, so the results cover the shipped SDK code.
- Per version, one probe process (clean cwd,
  `RAPIDON_NO_SELF_BUILD=1`, empty `RAPIDON_CACHE_DIR`) checked:
  1. `import rapidon`, `from rapidon.norender import webdriver, By`,
     `import rapidon.render`, and import of all 16 SDK submodules,
     with warnings recorded (`simplefilter("always")`);
  2. variant surface (`VARIANT`, `By.ID == "id"`,
     `webdriver.Rapidon is Driver`);
  3. `_bootstrap.detect_platform()` on this host
     (`linux-x86_64`) plus 7 synthetic cases (override, win32,
     darwin/arm64, Termux prefix, linux/aarch64, linux/x86_64,
     unknown OS → `None`);
  4. `norender.find_binary(<staging linux-x86_64 norender binary>)`
     resolves the explicit path, and bare `find_binary()` on the
     core wheel (no bundled `bin/`, self-build disabled) raises
     `DriverNotFoundError` naming `bin/linux-x86_64/norender`;
  5. capture objects (`Headers` case-insensitive lookup,
     `CapturedRequest`);
  6. `rapidon.get()` against a local HTTP server (stdlib backend,
     status 200) and `asyncio.run(rapidon.aget(...))` (the
     `asyncio.to_thread` path);
  7. a **live Selenium session**: `webdriver.Rapidon(
     driver_path=<release-2026-12-28/staging/linux-x86_64/norender/
     rapidon-driver>, allow_private_network=True)`, `get()` a local
     page, assert title, `find_element(By.ID, "x").text`, and
     `execute_script("return 1 + 1") == 2`, then `quit()`.

## Results — version × outcome

| CPython | Selenium resolved | Install | Import (16 submodules, warnings) | detect_platform / find_binary | HTTP + async | Live norender session |
|---|---|---|---|---|---|---|
| 3.9.25 | 4.36.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.10.22 | 4.55.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.11.18 | 4.55.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.12.3 (system) | 4.55.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.13.18 | 4.55.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.14.10 | 4.55.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.15.2 | 4.55.0 | PASS | PASS, 0 warnings | PASS | PASS | PASS |
| 3.8.20 | 4.27.1 | **REFUSED** by resolver (`Requires-Python >=3.9`) | code-level only, see below | PASS (code-level) | HTTP PASS, **async FAIL** | PASS (code-level) |

Extra checks: on 3.15.2, `import rapidon` + both variants also pass
with `-W error::DeprecationWarning -W
error::PendingDeprecationWarning`. The repo test classes
`ImportSurfaceTest` + `test_bootstrap` (11 tests) pass on 3.9.25
and 3.15.2, and all 13 `python/tests/test_*.py` modules import on
3.9.25. `compileall` over `python/rapidon`, `python/tests`,
`python/examples` and `tools/build_wheel.py` passes on 3.9.25.

Selenium note: the resolver caps Selenium by Python version —
4.36.0 on 3.9, 4.27.1 on 3.8, current 4.55.0 on 3.10+. RAPIDON
itself has zero runtime dependencies; Selenium is only needed for
the Selenium-shaped driver creation.

## Python 3.8 — tested at code level, honestly unsupported

The wheel refuses to install on 3.8.20 (`uv pip` error: "the
current Python version (3.8.20) does not satisfy Python>=3.9").
To name the real blocker, the SDK files were extracted from the
wheel into a 3.8 venv by hand (not a supported install path) and
the same probe ran: import, surface, platform detection,
find_binary, capture, sync HTTP and the live Selenium session all
passed; the single failure was `async_aget_to_thread` —
`AttributeError: module 'asyncio' has no attribute 'to_thread'`.
`asyncio.to_thread` (new in 3.9) is used throughout
`rapidon/async_api.py`, so **3.9 is the true floor of the current
code**, not an arbitrary metadata choice. Lowering it would need a
`run_in_executor` shim across the async API plus metadata changes
in `pyproject.toml` and `tools/build_wheel.py`; 3.8 is EOL since
2024-10 and Selenium already caps it at 4.27.1, so the floor stays
at 3.9. 3.7 and older were not tested at all (uv offers nothing
below 3.8, and the `to_thread` blocker already excludes them).

## Static audit (syntax / API newer than 3.9)

- `ast.parse(..., feature_version=(3, 9))` passes for every file in
  `python/rapidon/`, `python/tests/`, `python/examples/` and
  `tools/build_wheel.py` (it also passes at `(3, 8)` — syntax is
  not the floor, `asyncio.to_thread` is).
- No `match`/`case`, no `type X =` aliases, no `datetime.UTC`, no
  `tomllib`, no `StrEnum`/`Self`/`override`/`ExceptionGroup`/
  `TaskGroup`/`asyncio.timeout`/`itertools.batched`/`Path.walk`/
  `zip(strict=)`/`int.bit_count`/`contextlib.aclosing`/
  `hashlib.file_digest`; no `removeprefix`/`removesuffix` either
  (those would be 3.9-legal anyway).
- `X | Y` and `list[...]`/`dict[...]` annotations are used freely
  but every SDK module that uses them carries
  `from __future__ import annotations`, so nothing evaluates them
  at import on 3.9; no `typing.get_type_hints` call exists that
  would evaluate them later. The three modules without the future
  import (`__init__.py`, `norender.py`, `render.py`) use no such
  annotations.
- Nothing removed in 3.10–3.15 is used: no `collections.*` ABC
  aliases, no `loop=` parameters, no `asyncio.get_event_loop`, no
  `utcnow`, no `ssl.wrap_socket`, no `distutils`. Zero import
  warnings on every tested version confirms this at runtime.
- One real bug found and fixed: `python/tests/driver_helper.py`
  lacked `from __future__ import annotations` while annotating
  `-> str | None`, which raised `TypeError` at import on 3.9 and
  took down 10 of 13 test modules there (the shipped SDK was
  unaffected; tests are not in the wheel). Fixed 2026-12-28;
  all 13 test modules now import on 3.9.25.

## Metadata changes made with this round

- `python/pyproject.toml`: added the
  `Programming Language :: Python :: 3.15` classifier (3.9–3.14
  were already listed). `requires-python` unchanged.
- `README.md`, `python/README.md`, `python/USAGE.md`: compatibility
  line now states the tested range precisely.
- Note: wheels already built in `release-2026-12-28/wheels/` carry
  the previous classifier list in their METADATA (no 3.15
  classifier). `Requires-Python: >=3.9` is already correct there,
  so installation on 3.15 is unaffected; the classifier appears
  from the next wheel build. No staging binary was touched and no
  platform was rebuilt in this round.

## Not tested / not claimed

- Python 3.7 and older: not tested, unsupported (see 3.8 blocker).
- Python 3.16.0a2 (alpha): available in uv, not tested.
- PyPy, GraalPy, free-threaded CPython builds: not tested.
- Host platform: tests ran on linux-x86_64 only. Other platforms'
  Python (Windows/macOS/Android-Termux interpreters) was not run
  here; platform detection for them was exercised only as
  synthetic `detect_platform` cases. Termux on-device Python
  remains covered by the owner's device runs, not this round.
- Live session: norender variant only, per version. The render
  variant was import-tested per version, not session-tested.
- Full SDK test suite per version: not run; per-version evidence
  is the probe above, plus `ImportSurfaceTest`/`test_bootstrap`
  on the two ends (3.9.25, 3.15.2).
- The optional PyO3 native extension (`rapidon._native`) is not in
  the universal wheel and was not part of this matrix; the stdlib
  HTTP backend served every version (`backend=stdlib`).
