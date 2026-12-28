# RAPIDON Round 5 — Agent E (C++/FFI/benchmarks/packaging)

Date: 2026-12-26. Scope touched only: `cpp/**`,
`crates/rapidon-ffi/**`, `benchmarks/**`, `docs/round5-e.md`,
`NOTICE` + `LICENSES/**`, and `README.md` layout lines. No
vendor/webdriver/python/engine/network/capture code was modified
(one mapping in ffi was extended for new `ErrorKind` variants the
network agent added mid-round). No Android, no publishing.

Raw benchmark JSON: `benchmarks/results-round5.json`.
Environment honesty: 4 vCPU visible, 1.5 CPU quota, four other
agents compiling in parallel during most runs. Absolute latencies
below are inflated by CPU-quota throttling (visible ~65–70 ms
quanta in p90/p95); the round-4 uncontended baseline remains cold
3.9 ms / session 1.2 ms / warm goto 13.8 ms / execute 0.8 ms
median. Relative comparisons inside one leg set ran back-to-back
under identical conditions.

## G5 — Async in the C ABI ✅ (ABI 1.1)

- `rapidon_client_send_async()` / `rapidon_client_get_async()`:
  request deep-copied before returning (caller buffers reusable at
  once), queued on the library tokio runtime, completion callback
  fires exactly once on a library worker thread. On `RAPIDON_OK`
  the callback owns the response; on failure response is NULL and
  `error_message` is borrowed for the callback duration.
  Validation errors return synchronously, callback not invoked.
- Completion travels through a **bounded** `tokio::sync::mpsc`
  channel (capacity 1) from executor task to dispatcher task.
- C++: `Client::send_async/get_async/post_async` →
  `std::future<Response>` (transport failure throws
  `rapidon::Error` from `future::get()`).
- New status codes 14–19 (CANCELLED/DNS/PROXY/TLS/UNSUPPORTED/
  WEBSOCKET) mapped from the network layer's `ErrorKind`.
- Exports: 30 `rapidon_*` symbols (was 25), verified with `nm -D`.
- Tests: ffi unit tests 5 → **8** (async live callback against a
  loopback server, synchronous validation error, shutdown
  timeout-then-drain, log callback); C++ test 32 → **38/38**;
  C smoke test **18 checks** incl. async+shutdown+inflight.

## G7 — Comprehensive Rust example ✅

`benchmarks/rust/` is a standalone crate (own `[workspace]`, so
librapidon never absorbs V8 through it) with two binaries.
`rapidon-rust-example` uses RAPIDON as a Rust consumer would:
`Browser::launch` (capture on, ar-SA/Asia-Riyadh) → `new_page` →
`goto` → find `#name` → `element_send_keys` → click → DOM text
assert → `execute_sync` → `execute_async` + page `fetch` → cookie
jar → capture count → HAR 1.2 export → source. Self-serves its
page on loopback; optional URL argument for a real page.
Measured run: **8/8 PASS, `RUST-EXAMPLE-OK`**, exit 0.

## G8 — Crate layout vs spec §8 (14 named crates) ✅ documented

Actual: 5 workspace crates + `python-native`. Mapping, with the
reason each spec crate is merged rather than split (splitting now
would be churn with no boundary gain; the one boundary that
matters — Obscura isolation — is already a crate):

| Spec crate | Where it lives | Why merged |
|---|---|---|
| rapidon-core | shared types inside each crate (`EngineError`, `NetworkError`, capture model) | no cross-crate type needed a home yet; structured errors are per-layer |
| rapidon-browser | `rapidon-engine` (`Browser`/`Page`) | browser API *is* the adapter surface |
| rapidon-engine | `crates/rapidon-engine` ✅ exact | sole Obscura consumer (A19) |
| rapidon-network | `crates/rapidon-network` ✅ exact | |
| rapidon-proxy | `rapidon-network` (`ProxyConfig`, proxy module) + engine proxy config | proxy is a transport concern in both layers |
| rapidon-dom | `rapidon-engine` (find/element/rect/css) + vendored obscura-dom | DOM lives behind the adapter |
| rapidon-javascript | `rapidon-engine` (execute sync/async, preload) + vendored obscura-js | same |
| rapidon-cdp | vendored obscura-cdp today; RAPIDON CDP endpoint is H1 (other agent) | not yet a RAPIDON crate |
| rapidon-webdriver | `crates/rapidon-webdriver` ✅ exact (`rapidon-driver`) | |
| rapidon-capture | `crates/rapidon-capture` ✅ exact | |
| rapidon-storage | `rapidon-engine` (cookies/storage/emulation state) | session state is engine-adjacent |
| rapidon-runtime | tokio runtimes owned per binary/crate (driver thread-per-session, ffi shared runtime) | no shared runtime abstraction exists |
| rapidon-ffi | `crates/rapidon-ffi` ✅ exact (+ `rapidon` CLI bin) | |
| rapidon-cli | `crates/rapidon-ffi/src/bin/rapidon.rs` (J19) | CLI is HTTP/capture-only, same layers as librapidon, no V8 |

## G9 — Tracing / bounded channels / graceful shutdown

Done in this scope (ffi): `tracing` events emitted (create/send/
async/shutdown/failure; library installs no subscriber and prints
nothing by default), C consumers get `rapidon_set_log_callback()`
(levels ERROR..DEBUG, any-thread, panic-guarded); async completion
channel bounded(1); in-flight tracking with
`rapidon_client_inflight_count()` + `rapidon_client_shutdown(ms)`
(condvar drain, `RAPIDON_ERR_TIMEOUT` on expiry); client destroy
waits gracefully for pending async work (guard released before
the callback, so destroy-from-callback cannot self-deadlock).

Still missing outside this scope (evidence, for the owning
agents/coordinator): `rapidon-webdriver` uses three **unbounded**
`std::sync::mpsc::channel()` (session command, ready, reply —
grep-verified in `crates/rapidon-webdriver/src/main.rs`), no
`tracing` dependency or events in webdriver/engine/network/
capture, and no SIGTERM/SIGINT graceful-shutdown handler anywhere
in `crates/*/src` (grep-verified). G9 therefore closes for the
FFI layer only; the row flips fully when the driver gets bounded
command queues (or a documented bound via MAX_SESSIONS + a
per-session queue cap), tracing, and signal handling.

## J19 — `rapidon` CLI ✅

`crates/rapidon-ffi/src/bin/rapidon.rs`, built as
`target/release/rapidon` (7,096,672 B release, no V8):
`rapidon get/post <url> [--proxy] [--timeout] [-H] [--data|
--data-file] [--content-type] [-o] [--har] [-i]`,
`rapidon driver [args...]` (execs sibling/`$RAPIDON_DRIVER`/PATH
`rapidon-driver`, exit 2 with instructions when absent),
`rapidon version/help`. Verified live against the test server:
GET -i 200, POST echo + HAR file written (1 exchange), dead
proxy → exit 1 with connect error (no silent fallback),
`rapidon driver --version` → `rapidon-driver 0.1.0`.

## J20 — Rust crate packaging ⚠️ blocked only by unpublished siblings

- `cargo package -p rapidon-ffi --list`: clean contents
  (Cargo.toml, include/rapidon.h, src/lib.rs, src/bin/rapidon.rs).
- `cargo doc --release -p rapidon-ffi --no-deps`: builds,
  `target/doc/rapidon/index.html` generated.
- ffi path deps now carry `version = "0.1.0"` (required shape).
- Real `cargo package -p rapidon-ffi` fails with exactly:
  `no matching package named rapidon-capture found … location
  searched: crates.io index` — because `rapidon-network` /
  `rapidon-capture` are not published (publishing is out of scope
  / by the owner's hand). A `[patch.crates-io]` simulation does
  not bypass packaging resolution (tried, same error).
- Leaf proof: `cargo package -p rapidon-network --no-verify`
  succeeds (22 files, 69.6 KiB compressed). Publish order that
  unblocks everything: network → capture → ffi/engine →
  webdriver (capture/engine/webdriver also need `version =` on
  their path deps, in their owners' scope).

## J21 — C++ development package ✅

CMake `install()` rules + `cpp/cmake/rapidonConfig.cmake.in`:
installs `librapidon.so` + `librapidon.a`, `rapidon.h`,
`rapidon/rapidon.hpp`, example, and `find_package(rapidon)`
config+version files. Verified end-to-end: configure/build with
`RAPIDON_BUILD_RUST=OFF`, C++ 38/38 + C smoke pass,
`cmake --install` to a prefix, then an independent consumer
project (`find_package(rapidon)`, `rapidon::cpp` +
`rapidon::rapidon`) built and ran **shared and static**
(`consumer-cpp 200`, `consumer-c 0 status=200`).
Package: `~/workspace/librapidon-dev-linux-x86_64-round5.tar.xz`
(10,888,396 B, sha256 `77cb6bfe…d2ff57`) incl. NOTICE +
third-party inventory + cpp README.

## J22 — Python wheels matrix ✅ built locally (Linux x86_64)

| Wheel | Tag | Size | sha256 (head) | State |
|---|---|---:|---|---|
| rapidon 0.4.0 (SDK, pure) | py3-none-any | 50,596 B | 4677b1f9 | built + clean-venv install + `rapidon.get` 200 live |
| rapidon_native 0.1.0 (PyO3 abi3) | cp39-abi3-manylinux_2_34_x86_64 | 2,510,211 B | 18d7cccb | built (maturin 1.17.1) + clean-venv install + import live |
| rapidon_native aarch64 / musl / Windows / macOS | — | — | — | not built: cross targets out of scope this round (Android/Windows ⛔ in COMPLETION.md), no claim |
| unified single `rapidon` wheel with native inside | — | — | — | still F9 (python agent): SDK and native remain separate distributions |

Bundle: `~/workspace/rapidon-wheels-round5.tar.xz`
(2,552,940 B, sha256 `bc529043…6861`). Note the native wheel tag
is manylinux_2_34 (glibc floor of this VM), not a portable
manylinux2014 build — a release build should use a manylinux
container or auditwheel policy decision.

## J24 — License / NOTICE audit ✅

- `NOTICE` (root): RAPIDON attribution, Obscura Apache-2.0
  vendoring (commit 508d54e), notable copyleft/choice entries,
  and the recorded own-license inconsistency (crates declare
  MIT OR Apache-2.0; workspace/Python declare Apache-2.0 — owner
  decision before release, not silently resolved).
- `LICENSES/THIRD-PARTY.md`: generated by
  `benchmarks/license_audit.py` from both lockfiles.
  Root workspace lock (what actually builds driver/librapidon):
  **460 unique name+version, 0 unresolved**. Vendored Obscura
  lock: 496, 30 unresolved (exact versions absent from local
  registry sources; those subtrees — obscura-cli/mcp deps — are
  not in any RAPIDON binary; root lock resolves fully).
- Shipped-set flags: MPL-2.0 ×5 (cssparser, cssparser-macros,
  selectors, dtoa-short, cooked-waker; unmodified use),
  CDLA-Permissive-2.0 webpki-roots, Unicode-3.0 ICU4X,
  BSD-3-Clause V8/deno stack, copyleft *options* not elected
  (r-efi LGPL, self_cell GPL). Rest permissive MIT/Apache/ISC/
  Zlib/0BSD/Unlicense/BSL-1.0.
- `LICENSES/Apache-2.0.txt` copied from the vendored tree.

## Benchmarks (J7–J11, J14, J15, J17) — measured, methodology in JSON

Driver leg (`benchmarks/bench_round5.py`, round-4 norender
binary 58,424,400 B, headless env, loadavg 0.32 at start but
parallel rustc load throughout):

| Metric | median | p90 | p95 | n |
|---|---:|---:|---:|---:|
| startup → /status | 18.98 ms | 77.85 | 80.87 | 10 |
| session create | 5.09 ms | 6.99 | 7.59 | 10 |
| goto warm | 118.13 ms | 197.02 | 210.62 | 30 |
| execute/sync | 5.26 ms | 70.30 | 74.60 | 50 |

(Contended; compare round-4 uncontended medians above. The
methodology + p95 reporting is the J15 deliverable; rerun on a
quiet VM for publishable absolutes.)

- **J10 ten sessions** ✅: create each median 4.72 ms; parallel
  5×(goto+execute) per session = 100 ops in 2.301 s wall
  (43.5 ops/s), 0 errors; RSS idle 7,592 KiB → 10 created
  10,488 KiB → loaded 74,396 KiB.
- **J11 fifty sessions** ⚠️ cap evidence: achieved **16/50**,
  17th refused with `session not created: maximum 16 concurrent
  sessions` (MAX_SESSIONS=16), RSS at cap 75,232 KiB, after
  delete-all 66,676 KiB. Closing J11 needs the driver owner to
  raise/verify the cap or the owner to amend the bench list —
  documented, not faked.
- **J14 CPU** ✅: driver 1.01 CPU-s over the 2.301 s 10-session
  load = **43.9% of one core** (11.0% of the 4-vCPU VM);
  http-bench process 59.3% of one core over its run.
- **J17 profiling** ✅/⚠️: `perf` is **not installed** on this VM
  (reported, not papered over). `strace -c -f` over a session
  workload: futex 59.1% of syscall time (141 calls), wait4
  18.9%, accept4 15.5%, mmap/munmap/madvise ~2.8% — thread
  synchronisation dominates syscall time, consistent with
  thread-per-session + V8 isolates. RSS staged above is the
  memory profile; a heap profiler (heaptrack/valgrind) is also
  absent.

HTTP leg (`benchmarks/rust` → `rapidon-http-bench`, embedded
TCP_NODELAY origin+proxy, warm-ups, per-request latencies;
two runs, contended):

- **J7 POST throughput** ✅: small JSON 35 B, 2000 req @ conc 50:
  **6,067 / 5,926 req/s** (median 2.22 ms, p95 13.01 ms run 1);
  10 KiB body 1000 @ 20: 10,485 req/s; single connection
  500 @ 1: 4,386 req/s (median 0.053 ms). GET reference same
  server: 7,173 / 3,408 req/s — variance is the shared CPU quota,
  and both sit far under the round-2 28–39k GET figure measured
  uncontended; do not quote these as ceilings.
- **J8 streaming MB/s** ✅: 32 MiB via `bytes_stream()`, 3 runs:
  **417.6 / 1,066.8 / 456.2 MB/s** (82–122 chunks); buffered
  `bytes()` contrast 140.2 MB/s. Loopback, so this is
  client+server copy speed, not network throughput.
- **J9 proxy latency** ✅: sequential keep-alive GET n=100,
  direct median 0.058 ms (p95 0.219) vs via embedded forward
  proxy 0.094 ms (p95 0.508): **+0.036 ms median** for one
  loopback proxy hop (run 2: 0.239 vs 0.103 — noise-dominated at
  sub-ms scale; the honest statement is "proxy hop ≪ 1 ms on
  loopback").
- **J15 reporting** ✅: every leg reports n/median/p90/p95/min/
  max, req/s and MB/s where applicable, in
  `benchmarks/results-round5.json`.

## J16 — Competitor comparison ✅ measured (all four legs ran)

Same embedded page, same operations, back-to-back
(`benchmarks/bench_competitors.mjs`, `bench_selenium.py`).
Chromium is the Playwright-bundled Chrome for Testing
159.0.8154.6 x86_64 already on this VM — the "no x86_64 Chrome"
blocker from rounds 2–4 no longer holds.

| Leg | cold launch med | goto med | execute med | find med | RSS |
|---|---:|---:|---:|---:|---:|
| RAPIDON driver (round-4 norender) | 91.6 ms (session +77.6) | 118.2 ms | 4.65 ms | 7.15 ms | 30,960 KiB |
| Playwright + Chromium 159 | 413.6 ms (new page +399.7) | 107.9 ms | 5.62 ms | 12.47 ms | 429,756 KiB (all chrome procs) |
| Obscura native CDP (connectOverCDP) | 208.2 ms | 101.3 ms | 3.54 ms | — | binary 128,602,744 B |
| Selenium 4.55 + Chrome 159 | 3,315.9 ms (incl. chromedriver+session) | 334.7 ms | 48.6 ms | 24.7 ms | — |
| raw reqwest GET (same server as rapidon-network) | — | 10,229 / 6,713 req/s vs rapidon-network 7,173 / 3,408 req/s | | | |

Reading, honestly: under identical contention RAPIDON launches
~4.5× faster than Playwright+Chromium and ~36× faster than
Selenium+Chrome, finds elements faster, executes comparably,
goto is comparable to Chromium/Obscura (all ~100–118 ms
contended; uncontended RAPIDON goto was 13.8 ms in round 4),
and RSS is ~14× smaller than Chromium's process tree.
rapidon-network shows measurable overhead vs raw reqwest on the
same server (header recording/observer plumbing even without a
capture observer is the likely cost; network owner's call).
No "faster than Selenium" marketing claim is made from one
contended VM run — the table is the evidence, rerun quiet for
publication.

## Files changed/added (this agent)

- `crates/rapidon-ffi/src/lib.rs` (async, shutdown, inflight, log
  callback, tracing, status codes 14–19, +3 tests),
  `include/rapidon.h` (ABI 1.1 contract), `Cargo.toml`
  (tracing, versioned path deps, CLI bin), `src/bin/rapidon.rs` (new)
- `cpp/include/rapidon/rapidon.hpp` (async futures, shutdown,
  inflight), `cpp/CMakeLists.txt` (install rules),
  `cpp/cmake/rapidonConfig.cmake.in` (new),
  `cpp/tests/rapidon_cpp_test.cpp` (+6 checks),
  `cpp/tests/c_smoke.c` (+4 checks), `cpp/README.md`
- `benchmarks/bench_round5.py`, `bench_competitors.mjs`,
  `bench_selenium.py`, `license_audit.py`, `results-round5.json`,
  `benchmarks/rust/` (Cargo.toml + rust_example.rs + http_bench.rs)
- `NOTICE`, `LICENSES/THIRD-PARTY.md`, `LICENSES/Apache-2.0.txt`
- `README.md` layout lines only
- Packages: `~/workspace/librapidon-dev-linux-x86_64-round5.tar.xz`,
  `~/workspace/rapidon-wheels-round5.tar.xz`

## Remaining in my rows

- J11: cap 16 vs 50 (driver owner / owner decision).
- J20: real `cargo package` for ffi/engine/webdriver/capture
  after sibling crates are published (owner's hand) + `version =`
  on their path deps.
- G9: driver-side bounded queues/tracing/signal shutdown.
- J22: non-Linux-x86_64 wheels + unified wheel (F9).
- Benchmark absolutes should be rerun on a quiet VM before any
  public claim; scripts + methodology are in place.
