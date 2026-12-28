# RAPIDON Round 6 — Agent C: J20 cargo publishing preparation (dry-run only)

Date: 2026-12-26. Scope honoured: `Cargo.toml` files (root workspace,
6 RAPIDON crates, vendored Obscura workspace + crates), per-crate
`README.md`/`LICENSE-*`, new `docs/PUBLISHING.md`, this report.
No functional `.rs` changed, `docs/COMPLETION.md` untouched,
`crates/rapidon-webdriver/src` untouched. **Nothing was published** —
`cargo publish --dry-run` / `cargo package` only.

## Headline findings

1. **All `rapidon-*` names are free on crates.io, and `rapidon` is
   free on PyPI** (live API check, verbatim below).
2. **`obscura-dom`, `obscura-net`, `obscura-ssrf` are TAKEN on
   crates.io by a third party** (`aphrody-dev`, repo
   `aphrody-labs/obscura`, published 2026-10-09) — not by upstream
   Obscura and not by us. `obscura` and `obscura-cli` are also taken
   by unrelated owners. So the vendored engine **cannot** be
   published under its current names, and `rapidon-engine` /
   `rapidon-webdriver` cannot reach crates.io until the owner picks
   Option B (rename the fork, a code round) or Option C (keep them
   git/binary-only). Options with trade-offs: `docs/PUBLISHING.md`.
3. `obscura-render`'s package is **17.6 MiB (12.4 MiB compressed)** —
   over crates.io's default 10 MiB limit (bundled fonts).
4. The test-only TLS private key no longer ships in
   `rapidon-network`'s package (see below).

## 1. Metadata added

Every RAPIDON crate (`rapidon-network`, `-capture`, `-engine`,
`-webdriver`, `-ffi`, `rapidon-native`) now has: `description`
(already present), `license`, `readme = "README.md"`, `keywords`
(≤5), `categories` (valid crates.io slugs), and license files in the
package (`LICENSE-MIT` + `LICENSE-APACHE` for the five
`MIT OR Apache-2.0` crates; `LICENSE-APACHE` for Apache-only
`rapidon-native`). New READMEs written for `rapidon-engine`,
`rapidon-webdriver`, `rapidon-ffi` (the other three already had one).

`repository`/`homepage`: **no RAPIDON repo URL is documented anywhere
in the project, so none was invented.** Each manifest carries an
explicit commented placeholder
(`# repository = "https://github.com/<owner>/<repo>"`) and
`docs/PUBLISHING.md` step 0 tells the owner to fill it after creating
the repo. Consequence, verbatim on every package command until then:

```
warning: manifest has no documentation, homepage or repository
```

License inconsistency flagged for the owner (not silently "fixed"):
five crates say `MIT OR Apache-2.0`, workspace + `rapidon-native` +
Python say `Apache-2.0`. `LICENSE-MIT` was created with
`Copyright (c) 2026 AHMED ALHRRANI` to match the existing dual-license
declaration; confirming/reversing that is step 0.2 in PUBLISHING.md.

Vendored Obscura (metadata only): added `version = "0.1.0"` to all
workspace path dependencies (previously version-less, which makes
publishing impossible), `description`/`keywords`/`categories`/
`readme = false` to the 10 crates missing them, `version` on the
`obscura-js → obscura-webgl` and facade `obscura → obscura-browser/
obscura-net` path deps, and copied upstream's Apache `LICENSE` into
each vendored crate directory (it was only at the vendor root, so no
published package would have contained it). Their `repository`
already pointed at the documented upstream
`https://github.com/h4ckf0r0day/obscura`.

### Private-key exclusion

`rapidon-network/Cargo.toml`:

```toml
exclude = ["tests/round5.rs", "tests/fixtures/"]
```

Excluding only `tests/fixtures/localhost-key.pem` would have shipped
a `tests/round5.rs` that cannot compile (`include_bytes!` of a missing
file). Excluding the test **and** its fixtures keeps the remaining
packaged tests (`tests/integration.rs`, `tests/common/mod.rs`)
compilable, ships no key/cert material, and does not affect local
runs (`exclude` only applies to packaging; local `cargo test` still
runs round5). Cargo acknowledges it verbatim:

```
warning: ignoring test `round5` as `tests/round5.rs` is not included in the published package
```

## 2. Package lists (clean)

`cargo package --list --allow-dirty` — RAPIDON crates (file counts):
`rapidon-network` 20 (no `.pem`, no fixtures), `rapidon-capture` 13,
`rapidon-engine` 8, `rapidon-webdriver` 9, `rapidon-ffi` 10
(includes `include/rapidon.h`), `rapidon-native` 10 (includes
`pyproject.toml`, `tests/test_native.py`). Each contains
`Cargo.toml`, `Cargo.toml.orig`, `Cargo.lock`, `README.md`, license
file(s), `src/**`, and its tests where present. No secrets, no
`target/`, no stray files. (Full verbatim lists were captured during
the run; the network list is reproduced in the appendix.)

Vendored crates also list cleanly: `obscura-ssrf` 6, `obscura-dom`
11, `obscura-net` 24, `obscura-render` 40 (fonts), `obscura-js` 54,
`obscura-webgl` 15, `obscura-browser` 22, `obscura-cdp` 85,
`obscura-mcp` 11, `obscura-cli` 29, `obscura` 30 — counts include the
newly added `LICENSE`.

## 3. Dry-runs — exactly where each crate stops

Dependency order: `rapidon-network → rapidon-capture →
rapidon-ffi / rapidon-native`, and separately
`obscura-* → rapidon-engine → rapidon-webdriver`.

`cargo publish --dry-run --allow-dirty -p rapidon-network` — **exit 0**:

```
   Packaging rapidon-network v0.1.0 (/home/hatch/workspace/RAPIDON/crates/rapidon-network)
warning: ignoring test `round5` as `tests/round5.rs` is not included in the published package
warning: package `pin-project-lite v0.2.17` in Cargo.lock is yanked in registry `crates-io`
    Packaged 20 files, 238.0KiB (60.9KiB compressed)
   Verifying rapidon-network v0.1.0 (/home/hatch/workspace/RAPIDON/crates/rapidon-network)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 8.59s
   Uploading rapidon-network v0.1.0 (/home/hatch/workspace/RAPIDON/crates/rapidon-network)
warning: aborting upload due to dry run
```

Every other RAPIDON crate stops at exactly one unpublished sibling
(exit 101), verbatim `Caused by:` lines:

| Crate | Verbatim blocker |
|---|---|
| `rapidon-capture` | `no matching package named 'rapidon-network' found / location searched: crates.io index` |
| `rapidon-ffi` | `no matching package named 'rapidon-capture' found` |
| `rapidon-native` | `no matching package named 'rapidon-capture' found` |
| `rapidon-engine` | `no matching package named 'obscura-browser' found` |
| `rapidon-webdriver` | `no matching package named 'rapidon-engine' found` |

Vendored (`cargo publish --dry-run` for the four small ones,
`cargo package --no-verify` for the rest to avoid a fresh V8-stack
verify compile; resolution failure happens before compilation):

| Crate | Result |
|---|---|
| `obscura-ssrf` | packages+verifies, exit 0 — but verbatim: `warning: crate obscura-ssrf@0.1.0 already exists on crates.io index`. Dry-run does not check ownership; a real upload would be rejected. |
| `obscura-dom` | packages+verifies, exit 0 (2 unused-dependency warnings: `thiserror`, `tracing`). Name taken (0.1.1, third party) — real upload rejected. |
| `obscura-webgl` | packages+verifies, exit 0. Name free. |
| `obscura-net` | packages+verifies, exit 0 — note its verify compile linked **crates.io's** `obscura-ssrf v0.1.0` (the third party's), proving the API still matches but also proving the silent-substitution risk in PUBLISHING Option B. Name taken (0.1.1). |
| `obscura-render` | packages, exit 0: `Packaged 40 files, 17.6MiB (12.4MiB compressed)` + `warning: package 'owned_ttf_parser v0.25.1' in Cargo.lock is yanked`. Over the 10 MiB crates.io default limit. |
| `obscura-js` | `no matching package named 'obscura-render' found` |
| `obscura-browser` | `no matching package named 'obscura-js' found` |
| `obscura-cdp` / `obscura-mcp` / `obscura-cli` / `obscura` | `no matching package named 'obscura-browser' found` |

## 4. Name availability (live API check, 2026-12-26)

`GET https://crates.io/api/v1/crates/<name>`:

```
rapidon-network 404   rapidon-capture 404   rapidon-engine 404
rapidon-webdriver 404 rapidon-ffi 404       rapidon-native 404
rapidon 404
obscura-browser 404   obscura-js 404        obscura-render 404
obscura-webgl 404     obscura-cdp 404       obscura-mcp 404
obscura 200 (0.0.2, "A simple raytracing library", owner chpi7, 2019)
obscura-net 200 (0.1.1, repo aphrody-labs/obscura, owner aphrody-dev, 2026-10-09)
obscura-dom 200 (0.1.1, repo aphrody-labs/obscura, owner aphrody-dev, 2026-10-09)
obscura-ssrf 200 (0.1.0, repo aphrody-labs/obscura, owner aphrody-dev, 2026-10-09)
obscura-cli 200 (0.1.0, javascript-obfuscator port, owner Crash0v3rrid3)
```

`GET https://pypi.org/pypi/rapidon/json` → `404 {"message": "Not Found"}`.

## 5. Docs build

`cargo doc --workspace --no-deps` — **exit 0** on the final run
(`Generated .../target/doc/rapidon_capture/index.html and 5 other files`),
with rustdoc warnings only (3 in `rapidon-capture`, 1 unclosed-HTML-tag
in `rapidon-webdriver`, 1 unused-mut in `rapidon-engine`; no errors).
Leaf subset (`-p rapidon-network -p rapidon-capture -p rapidon-ffi
-p rapidon-native`) also exit 0. Note: the first workspace attempt
failed with 5 compile errors inside vendored `obscura-browser`
(`sha2` unresolved, tuple-variant arity) while another agent was
actively editing `vendor/obscura/crates/obscura-browser/src/page.rs`
and `obscura-js/src/ops.rs` (mtimes during the run); the identical
command passed once that work landed. No `.rs` was touched by agent C.

## 6. `docs/PUBLISHING.md`

New file: owner-only, copy-paste publish sequence in dependency
order with index-wait steps; step-0 decisions (repo URL placeholder,
license confirmation, Obscura Option A/B/C with trade-offs,
`rapidon-native` skip recommendation, version alignment); warnings
(yanked `pin-project-lite v0.2.17` in the root lock — run
`cargo update -p pin-project-lite` + retest before publishing;
yanked `owned_ttf_parser` in the vendor lock; token handling;
`--allow-dirty` until the tree is a committed git repo); separate
PyPI section (`twine check` / TestPyPI rehearsal / upload, wheels
already in `python/dist/`, Windows/macOS wheels still missing) and
GitHub Release section (release-dist driver build, xz + sha256,
`gh release create`, NOTICE/THIRD-PARTY attribution).

## Files added/changed by agent C

- `Cargo.toml` (root) — placeholder note only.
- `crates/rapidon-{network,capture,engine,webdriver,ffi}/Cargo.toml`,
  `python-native/Cargo.toml` — readme/keywords/categories,
  repository placeholder, network `exclude`.
- `crates/rapidon-{engine,webdriver,ffi}/README.md` — new.
- `crates/rapidon-*/LICENSE-MIT`, `LICENSE-APACHE`;
  `python-native/LICENSE-APACHE` — new.
- `vendor/obscura/Cargo.toml` — `version =` on workspace path deps.
- `vendor/obscura/crates/*/Cargo.toml` — descriptions/keywords/
  categories/readme, two path-dep versions; `LICENSE` copied into
  each crate.
- `docs/PUBLISHING.md`, `docs/round6-c.md` — new.

Suggested COMPLETION.md note for the coordinator: J20 remains
"prepared to the publish limit, publishing by owner's hand" — now
with the added hard fact that engine/webdriver additionally need the
owner's Option B/C decision because `obscura-dom/net/ssrf` belong to
a third party on crates.io.

## Appendix — `cargo package --list -p rapidon-network` verbatim

```
Cargo.lock
Cargo.toml
Cargo.toml.orig
LICENSE-APACHE
LICENSE-MIT
README.md
examples/bench.rs
examples/http_probe.rs
src/cancel.rs
src/client.rs
src/dns.rs
src/error.rs
src/lib.rs
src/multipart.rs
src/observer.rs
src/proxy.rs
src/tls.rs
src/websocket.rs
tests/common/mod.rs
tests/integration.rs
```
