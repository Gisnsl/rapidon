# RAPIDON — Publishing guide (owner-run only)

Prepared 2026-12-26 (round 6, agent C). **Nothing in this document has
been published.** Every command below is for the owner to run by hand;
publishing is irreversible in the sense that a published version can
only be yanked, never deleted or replaced.

Current versions: all `rapidon-*` workspace crates `0.1.0`,
`rapidon-native` (python-native) `0.5.0`, Python package `rapidon`
`0.5.0`, vendored `obscura-*` `0.1.0`.

Name availability checked live against the crates.io / PyPI APIs on
2026-12-26 (see `docs/round6-c.md` for the verbatim results):

| Name | Status |
|---|---|
| `rapidon-network`, `rapidon-capture`, `rapidon-engine`, `rapidon-webdriver`, `rapidon-ffi`, `rapidon-native`, `rapidon` (crates.io) | **free** (404) |
| `rapidon` (PyPI) | **free** (404) |
| `obscura-dom` 0.1.1, `obscura-net` 0.1.1, `obscura-ssrf` 0.1.0 (crates.io) | **taken** by `aphrody-dev` (repo `aphrody-labs/obscura`) — not us, not upstream |
| `obscura` 0.0.2, `obscura-cli` 0.1.0 (crates.io) | **taken** by unrelated owners |
| `obscura-browser`, `obscura-js`, `obscura-render`, `obscura-webgl`, `obscura-cdp`, `obscura-mcp` | free at check time |

Availability is not a reservation: re-check right before publishing.

---

## Step 0 — decisions only the owner can make (do these first)

1. **Repository URL.** No RAPIDON repo URL is documented in this
   project, so none was invented. Create the GitHub repo, push, then
   in each of the six RAPIDON `Cargo.toml` files uncomment and fill:
   ```toml
   repository = "https://github.com/<owner>/<repo>"
   homepage = "https://github.com/<owner>/<repo>"
   ```
   Until then `cargo package` prints
   `warning: manifest has no documentation, homepage or repository`.
   That warning is harmless but the crates.io page will have no repo
   link. Also add the repo URL to `python/pyproject.toml`
   (`[project.urls]`) before the PyPI upload.
2. **License.** The five `rapidon-*` crates declare
   `MIT OR Apache-2.0` and now ship `LICENSE-MIT` + `LICENSE-APACHE`;
   `rapidon-native` and the Python package declare `Apache-2.0` only
   (matching the workspace `license = "Apache-2.0"`). Confirm the dual
   MIT/Apache choice is intended; if Apache-only is wanted, change the
   five `license =` lines and delete their `LICENSE-MIT` files.
   `LICENSE-MIT` currently reads `Copyright (c) 2026 AHMED ALHRRANI`.
3. **The vendored Obscura question** — see "Option A / B / C" below.
   This decides whether `rapidon-engine` and `rapidon-webdriver` can
   be published at all.
4. **`rapidon-native` on crates.io?** It is a PyO3 `cdylib`-only crate;
   publishing it to crates.io gives Rust users nothing importable. It
   is fully prepared (metadata + dry-run path) but the recommendation
   is to skip it on crates.io and ship it only inside the PyPI wheel.
   If skipped, optionally set `publish = false` in
   `python-native/Cargo.toml` to prevent an accidental upload.
5. **Versions.** `0.1.0` for a first publish is fine. Note
   `rapidon-native` is `0.5.0` while its siblings are `0.1.0`; align
   them if that asymmetry is not intended. A version, once published,
   can never be re-uploaded with different contents.

## Warnings that apply to every publish below

- **Yanked lockfile pin:** `pin-project-lite v0.2.17` in the root
  `Cargo.lock` is yanked on crates.io (`cargo publish --dry-run`
  warns). It does not block publishing (the lockfile ships inside the
  `.crate` but downstream resolution ignores yanked versions unless
  already locked), but run `cargo update -p pin-project-lite` and
  re-test before publishing so the shipped lock is clean. The vendored
  tree has the same class of warning (`owned_ttf_parser v0.25.1`).
- **Wait for indexing between dependent publishes.** After each
  `cargo publish`, wait until the crate appears
  (`cargo search <name>` or the crates.io page) before publishing a
  crate that depends on it — typically under a minute, occasionally
  longer. Publishing the dependent too early fails with
  `no matching package named '<sibling>' found`.
- **Token:** `cargo login` once with a crates.io API token created at
  crates.io → Account Settings → API Tokens (scope: publish-new +
  publish-update). Never paste the token into chat or commit it.
- Run each `cargo publish --dry-run -p <crate>` immediately before the
  real publish of that crate and read the file list it prints.
- `--allow-dirty` was used in preparation because this tree is not a
  git repo yet. Once it is committed, drop `--allow-dirty`.

---

## Option A — publish the RAPIDON leaf stack only (ready today)

`rapidon-network` → `rapidon-capture` → `rapidon-ffi`
(+ optionally `rapidon-native`). No Obscura involvement; the driver
ships as GitHub Release binaries (section below). `rapidon-engine`
and `rapidon-webdriver` stay path/git-only.

```bash
cd ~/workspace/RAPIDON   # or wherever the repo is checked out

# 1. leaf — already proven: package + verify + dry-run succeed
cargo publish --dry-run -p rapidon-network
cargo publish -p rapidon-network
# wait for indexing:  cargo search rapidon-network

# 2. depends on rapidon-network
cargo publish --dry-run -p rapidon-capture
cargo publish -p rapidon-capture
# wait for indexing:  cargo search rapidon-capture

# 3. depends on both (C ABI librapidon + `rapidon` CLI)
cargo publish --dry-run -p rapidon-ffi
cargo publish -p rapidon-ffi

# 4. OPTIONAL, see step 0.4 — PyO3 extension, cdylib only
cargo publish --dry-run -p rapidon-native
cargo publish -p rapidon-native
```

## Option B — also publish the vendored Obscura fork, renamed

`rapidon-engine` depends on `obscura-browser` + `obscura-net`.
`obscura-net`/`obscura-dom`/`obscura-ssrf` are already taken on
crates.io by a third party, so the vendored crates **cannot** be
published under their current names (the upload would be rejected:
not the owner; `obscura-ssrf@0.1.0` also already exists verbatim).
Publishing only the still-free names (`obscura-render`,
`obscura-webgl`, then `obscura-js`, `obscura-browser`) would make the
published engine silently bind to the third party's
`obscura-dom`/`obscura-net`/`obscura-ssrf` builds — code RAPIDON has
not tested, without RAPIDON's in-tree patches, under someone else's
release cadence. That is not recommended.

The clean variant is renaming the vendored crates, e.g.
`rapidon-obscura-dom`, `rapidon-obscura-net`, … (Apache-2.0 permits
this; keep the upstream `LICENSE` + attribution, which are now inside
each vendored crate directory). Costs, stated plainly:

- A code round: package renames change crate import names
  (`obscura_browser` → `rapidon_obscura_browser`), touching
  `rapidon-engine` and the vendored tree's internal `use` paths.
  That was outside the packaging-only scope of this preparation.
- `obscura-render`'s package is **17.6 MiB (12.4 MiB compressed)** —
  over crates.io's default 10 MiB limit, mostly bundled fonts.
  Publishing it needs a size-limit increase request to crates.io or
  trimming/excluding font assets (which changes render behaviour).
- You become the maintainer of record for a fork of a fast-moving
  engine; every upstream sync is a re-publish of ~8 crates.
- Order if renamed (dependency order):
  `ssrf → dom → webgl → net → render → js → browser →`
  then `rapidon-engine` → `rapidon-webdriver`
  (`cdp`/`mcp`/`cli`/facade are not needed by RAPIDON).

## Option C — keep engine/driver unpublished (git + binaries)

Publish Option A's stack, distribute `rapidon-driver` as release
binaries, and let Rust users who want the engine use a git dependency
on the RAPIDON repo. Zero fork-maintenance, zero name risk; the cost
is `cargo install rapidon-webdriver` / `cargo add rapidon-engine`
not existing. This is the lowest-risk default until the rename round
in Option B is deliberately scheduled.

Whichever option is chosen, the remaining publish commands are:

```bash
# only after Option B's rename round (names shown pre-rename):
cargo publish -p rapidon-engine       # needs obscura-browser + obscura-net published
cargo publish -p rapidon-webdriver    # needs rapidon-engine published
```

---

## Python — PyPI (`rapidon` 0.5.0)

The name `rapidon` was free on PyPI at check time. Wheels for
manylinux2014/musllinux x86_64+aarch64 plus the sdist are already in
`python/dist/` (round 5). Before uploading: add `[project.urls]` with
the repo URL (step 0.1) and rebuild if `pyproject.toml` changes.

```bash
cd ~/workspace/RAPIDON/python
ls dist/                       # confirm exactly what will upload
python3 -m pip install --upgrade twine
twine check dist/*
# Optional rehearsal on TestPyPI first:
twine upload --repository testpypi dist/*
# Real upload (token from pypi.org → Account settings → API tokens;
# username is literally __token__):
twine upload dist/*
```

Windows/macOS wheels do not exist yet (need those OSes / CI); PyPI
will simply have no wheel for those platforms until they are built —
users there fall back to the sdist, which needs a Rust toolchain.

## GitHub Release — driver binaries

```bash
cd ~/workspace/RAPIDON
# build the small (no-render, default-off render) driver binary;
# the plain build includes render (screenshot/print) and is ~20 MB bigger
cargo build --profile release-dist -p rapidon-webdriver --no-default-features
# cargo build --profile release-dist -p rapidon-webdriver   # render build
# package + checksum (adjust paths to the build output)
xz -k target/release-dist/rapidon-driver
sha256sum target/release-dist/rapidon-driver target/release-dist/rapidon-driver.xz

# after the repo exists and `gh` is authenticated:
gh release create v0.1.0 \
  target/release-dist/rapidon-driver.xz \
  --title "RAPIDON v0.1.0" \
  --notes-file docs/ROUND5_REPORT.md
```

Attach the `NOTICE` + `LICENSES/THIRD-PARTY.md` attribution files to
any binary redistribution (the Obscura/V8 stack is Apache-2.0/BSD-3).

## What was verified in preparation (2026-12-26)

- `cargo package --list` clean for all 6 RAPIDON crates and all 11
  vendored crates; the test-only TLS private key
  `tests/fixtures/localhost-key.pem` no longer ships (the `round5`
  test + its fixtures are excluded from the `rapidon-network`
  package; local `cargo test` is unaffected).
- `cargo publish --dry-run -p rapidon-network`: **succeeds**
  (20 files, 238.0 KiB / 60.9 KiB compressed, verify-compile OK).
- Every other RAPIDON crate's dry-run stops at exactly one named
  unpublished sibling (verbatim errors in `docs/round6-c.md`).
- Vendored: `obscura-ssrf`/`obscura-dom`/`obscura-webgl`/`obscura-net`
  dry-runs package+verify (dry-run does **not** check ownership —
  three of those names belong to someone else, see table above);
  `obscura-render` packages at 17.6 MiB; the rest stop at the first
  unpublished sibling (`obscura-render` → `obscura-js` →
  `obscura-browser` chain).
- `cargo doc --workspace --no-deps`: exit 0 (rustdoc warnings only;
  detail in `docs/round6-c.md`).

---

## Client languages (Java / C# / JavaScript / Ruby) — decision

**Decision: the W3C WebDriver protocol is the client API; RAPIDON
ships no per-language wrapper packages for Java, C#, JavaScript or
Ruby.** `rapidon-driver` is a W3C WebDriver remote end, so each
language's stock Selenium `RemoteWebDriver` connects to it directly
— a RAPIDON wrapper would add a package to version, publish and
maintain per language while wrapping exactly one constructor call
(URL + stock Chrome options; the driver accepts `browserName:
"chrome"` as a routing alias and answers `browserName: "rapidon"`).
That maintenance cost buys nothing the protocol does not already
provide, and a stale wrapper would be worse than none.

What ships instead, in `examples/` (each prints the page title and
first heading, then quits; driver/target via `RAPIDON_DRIVER_URL` /
`RAPIDON_EXAMPLE_URL`):

| Language | Example | Client used |
|---|---|---|
| Java | `examples/java/RapidonRemoteExample.java` (+ `build.gradle`) | Selenium Java `RemoteWebDriver` |
| C# | `examples/csharp/RapidonRemoteExample.cs` (+ `.csproj`) | Selenium .NET `RemoteWebDriver` |
| JavaScript | `examples/javascript/rapidon-remote-example.js` (+ `package.json`) | `selenium-webdriver` Builder `usingServer` |
| Ruby | `examples/ruby/rapidon_remote_example.rb` (+ `Gemfile`) | `Selenium::WebDriver.for(:remote, …)` |

Verification status of each example (run / not run, with the exact
environment) is recorded in `examples/README.md` — an example that
was not executed is labelled as such there, never implied tested.

Revisit this decision only if a language needs something the
protocol cannot express (e.g. RAPIDON extension endpoints such as
`rapidon/network/*` with typed models) **and** there is a maintainer
for that package; the trigger is demand plus ownership, not parity
for its own sake. Python is the exception that already exists:
`rapidon.selenium_driver()` (task 13) because the Python SDK ships
anyway. If wrappers are ever added, the plan is the same shape in
each language: spawn `rapidon-driver` on a free port, wait for
`GET /status`, return the stock `RemoteWebDriver`, terminate the
driver on `quit()` — published under the owner's hand like
everything else in this document.
