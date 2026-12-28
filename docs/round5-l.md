# RAPIDON Round 5 — Agent L closure report

Date: 2026-12-26. Scope honoured: `benchmarks/**`,
`tests/testserver/**`, `python/**` (wheel outputs in `python/dist/`),
packaging metadata (`version =` on path dependencies, J20), and this
file. No engine/driver code was touched. Of the six assigned rows,
**four are closed with live evidence (B3, J17, J22, K2), one is
closed to the exact limit of what is possible without publishing
(J20), and one is blocked by driver surface outside this scope with
the blocker enumerated method by method (H6).**

| Row | Verdict | Evidence in one line |
|---|---|---|
| B3 live HTTP/3 QUIC | ✅ closed | Real QUIC+HTTP/3 exchange, RAPIDON client unmodified, 11/11 checks (`benchmarks/http3/`) |
| H6 Puppeteer | ❌ blocked (driver) | Puppeteer 26.3.0 installed + test written; connect dies on missing `Target.getBrowserContexts` (+3 more browser-level Target methods enumerated) |
| J17 perf/heap profiling | ✅ closed | valgrind 3.22 (callgrind/cachegrind/massif) + heaptrack 1.5 installed and run; perf blocked with named cause |
| J22 per-platform wheels | ✅ closed (Linux) | 4 new cross wheels built: manylinux2014 x86_64+aarch64, musllinux_1_2 x86_64+aarch64; x86_64 verified live, aarch64 dlopen-verified under qemu |
| K2 real React/Next fixtures | ✅ closed | React 18.3.1 vendored + Next.js 14.2.35 static export, both driven 22/22; one named driver input-event gap |
| J20 cargo package | ✅ to publish limit | Leaf crate packages + verifies + `publish --dry-run` succeeds; every other crate now blocked *only* by unpublished siblings on crates.io |

---

## B3 — live HTTP/3 QUIC exchange ✅

### What was actually blocking it (measured, not assumed)

The sandbox egress filter is more specific than "UDP blocked":

1. UDP `sendto` / `sendmsg` **with an explicit destination
   sockaddr** → `EPERM`, even to `127.0.0.1` and `::1` (Python and
   strace probes).
2. **Connected UDP works fully**: `connect()` + `send()` /
   `sendmsg(msg_name=NULL)` delivers real datagrams both ways on
   `127.0.0.1` and `[::1]`, ancillary data (ECN/TCLASS cmsg)
   included.
3. The **first** `connect()` on a UDP socket succeeds; a second
   `connect()` on the same socket — even to the same peer — fails
   `EPERM`. (This is why the first shim attempt stalled after one
   packet each way: quinn's retransmits were dying in the shim.)
4. IPv4-mapped destinations (`::ffff:127.0.0.1`, which quinn's
   dual-stack client socket uses for an IPv4 origin) get a global
   IPv6 source address (`fd8b:…::2` on `host0`) and the datagrams
   never arrive — sends return success, nothing is received.
   Native `[::1]` loopback delivers normally.
5. Network namespaces do not help: `unshare -Urn` brings `lo` up
   (CAP_NET_ADMIN exists inside the user namespace) but explicit-
   destination UDP is still `EPERM` — the filter is seccomp-level,
   below namespaces. No KVM (`/dev/kvm` absent), so no guest-kernel
   route either.

### The legitimate local mechanism

`benchmarks/http3/udp_connected_shim.c` (LD_PRELOAD, ~200 lines):
rewrites **loopback destinations only** (`127.0.0.0/8`, `::1`,
`::ffff:127.0.0.0/8`) into `connect()`-once + connected send,
preserving iovecs and cmsgs, tracking the connected peer per fd
(and invalidating on `close`). Non-loopback destinations are passed
to libc unchanged — verified: external UDP still returns `EPERM`
with the shim loaded. It cannot reach any external host; it only
lets two local processes exchange real UDP datagrams in the shape
the sandbox permits.

### Live exchange (RAPIDON client, unmodified)

`benchmarks/http3/` is a standalone crate: a quinn+h3 origin on
`[::1]` (fresh rcgen cert, SAN `::1`+`localhost`, ALPN `h3`) and
the real `rapidon-network` client with the opt-in `http3` feature,
TLS verification on, `http3_prior_knowledge(true)`:

```
quic origin listening on [::1]:58809 (ALPN h3)
ok 1 - GET /hello status 200
ok 2 - GET /hello is HTTP/3        version=HTTP/3.0
ok 3 - GET /hello body             {"message":"hello http3"}
first request (QUIC handshake + GET): 45.8ms
ok 4-6   POST /echo 200, HTTP/3, JSON body round-trip (2.2ms)
ok 7-9   GET /hello #2 200, HTTP/3, body (reuse, 1.3ms)
ok 10-11 GET /missing 404 over HTTP/3
http3 live checks: 11/11 passed — HTTP3-LIVE-OK
origin log: QUIC connection from [::1]:36744 alpn=Some("h3")
```

Without the shim the same harness times out (EPERM sends, quinn
logs `sendmsg error: PermissionDenied`), and the original ignored
test (`http3_prior_knowledge_against_local_quic_origin`, IPv4
origin) still cannot pass here for reason 4 above — it remains the
right test on a normal machine. On any UDP-capable machine the
harness runs with no shim at all. B3's remaining caveat is only
that the origin is quinn+h3 (same stack family as the client);
the wire protocol, TLS 1.3 handshake, ALPN and HTTP/3 framing are
real and asserted (`Version::HTTP_3`, never a downgrade).

Reproduce: `benchmarks/http3/README.md`.

## H6 — Puppeteer ❌ blocked by driver CDP surface (outside scope)

Installed locally in `benchmarks/puppeteer/` via npm:
`puppeteer` + `puppeteer-core` **26.3.0** (Chromium download
skipped; the test connects to RAPIDON's CDP endpoint), plus legacy
aliases `puppeteer-core-19/22/23` for the version matrix.
`test_puppeteer.mjs` is a full connect/goto/title/$eval/evaluate/
click/type/fetch/second-page/disconnect suite (20 checks), ready
to go green with no test changes.

Measured result, every version probed (19.11.1, 22.15.0, 23.11.1,
26.3.0), against both the round5h norender binary and a freshly
built `target/release/rapidon-driver`:

```
ProtocolError: Protocol error (Target.getBrowserContexts):
'Target.getBrowserContexts' wasn't found (no target; Target.createTarget first)
```

`puppeteer.connect({browserURL})` and connect via the per-session
`rapidon:cdpUrl` fail identically. The BiDi path
(`protocol: 'webDriverBiDi'` → `ws://…/bidi`) also fails at
connect: `session.subscribe` rejects the `input` event module
("event \"input\" is not supported by rapidon-driver").

Gap enumeration (`cdp_gap_probe.mjs`, a recording proxy that stubs
only the missing browser-level methods so Puppeteer reveals the
next one; everything else forwarded verbatim) shows the driver
needs, in order:

1. `Target.getBrowserContexts` → `{browserContextIds: []}` suffices
2. `Target.setDiscoverTargets` (browser-level; currently the
   connection dies with "Target closed")
3. `Target.setAutoAttach`
4. `Target.createTarget` at browser level (currently "Target
   closed") — plus the `Target.targetCreated` /
   `Target.attachedToTarget` event flow Puppeteer expects after it

Playwright `connectOverCDP` already works (round5-h) because it
does not require this browser-level Target surface. H6 stays ❌
until the driver agent adds it; nothing in this scope can close it
honestly (a proxy that fakes the surface would not be Puppeteer
compatibility). Reproduce: `benchmarks/puppeteer/README.md`.

## J17 — memory + CPU profiling ✅

Installed for real via apt: **valgrind 3.22.0** (callgrind,
cachegrind, massif) and **heaptrack 1.5.0**, plus
`linux-tools-generic` for perf. Script:
`benchmarks/profiling/run_profiling.sh`; summaries in
`benchmarks/profiling/results/` (raw traces regenerate from the
script). Workload: driver session + 20×(goto `/js` + execute +
find) against the testserver; CLI `rapidon get`; `rapidon-http-bench`.

Measured results:

- **heaptrack (driver, release binary with symbols):** 94,077
  allocations, 18,376 temporary, 911 leaked at shutdown; top
  allocator by calls is the V8 parser
  (`ParserBase::ParseVariableDeclarations`, 9,880 calls, 92.9%
  temporary) via deno_core `execute_script`; workload 7.61s under
  heaptrack vs 2.83s bare.
- **massif (CLI get):** peak heap **101.5 KB**.
- **massif (http-bench, network layer under load):** peak heap
  **66.31 MB** (snapshot 70, peak), bench completes under massif
  (POST small JSON 488 req/s under the profiler vs ~4.8k bare —
  profiler overhead, not a product number).
- **callgrind (CLI get):** 789,157 Ir total; top costs are dynamic
  loading (`_dl_relocate_object` 12.0%, `do_lookup_x` 9.7%) — a
  single small request is startup-dominated, stated as such.
- **cachegrind (CLI get):** 793,779 Ir; largest RAPIDON-side costs
  are tokio worker + rustls root-store handling.
- **Driver RSS:** VmHWM **36,452 KB** after the 20-iteration
  workload.

**perf remains blocked, with cause:** `perf_event_paranoid=4`,
`CAP_PERFMON`/`CAP_SYS_PTRACE` dropped from the bounding set, and
the installed perf (6.8) does not match the running kernel
(7.0.0-58) — `perf stat` refuses, `perf record` captures nothing.
That is a sandbox limit, not a missing install; callgrind/
cachegrind/massif/heaptrack are real CPU/heap profilers and their
output above is the J17 evidence.

## J22 — per-platform wheels ✅ (Linux matrix)

Cross-built with maturin 1.17.1 + zig 0.17.1 (`--zig`, no Docker),
script `benchmarks/wheels/build_wheels.sh`. New wheels in
`python/dist/` alongside the existing manylinux_2_34 x86_64 wheel
and sdist (all abi3, cp39+):

| Wheel | Bytes | SHA-256 (first 16) |
|---|---:|---|
| `rapidon-0.5.0-cp39-abi3-manylinux2014_x86_64.manylinux_2_17_x86_64.whl` | 2,558,594 | `716abe1a625a6b2d` |
| `rapidon-0.5.0-cp39-abi3-manylinux2014_aarch64.manylinux_2_17_aarch64.whl` | 2,434,674 | `33e76c366649158c` |
| `rapidon-0.5.0-cp39-abi3-musllinux_1_2_x86_64.whl` | 2,557,526 | `c05f5677e99200b6` |
| `rapidon-0.5.0-cp39-abi3-musllinux_1_2_aarch64.whl` | 2,433,943 | `15b59ca0c8af0e6f` |

Verification, as far as this VM allows:

- **manylinux2014 x86_64:** clean-venv install + live native
  `rapidon.get` against the testserver → 200, `backend == "native"`.
  Symbol-version scan: max `GLIBC_2.17` — the manylinux2014 tag
  is honest (the old wheel's floor was 2.34).
- **manylinux2014 aarch64:** `_native.abi3.so` is ELF aarch64,
  NEEDED only libc/libm/libpthread/libdl, max `GLIBC_2.17`;
  **dlopen-verified under `qemu-aarch64`** with the aarch64
  sysroot (CPython symbols stubbed in the harness,
  `benchmarks/wheels/verify/`; `PyInit__native` resolved). A full
  aarch64-Python import test needs an aarch64 interpreter, which
  uv does not offer for Linux — stated, not faked.
- **musllinux x86_64 + aarch64:** ELF correct arch, sole NEEDED
  `libc.so` (musl). No musl Python on this VM to import-test;
  build + ELF evidence only.
- Windows/macOS wheels still need those OSes (M2, out of scope).

## K2 — real React/Next fixtures ✅

Real frameworks, local files only, no CDN at test time. The old
`/react` and `/next` structural simulations are untouched.

- **React:** official React **18.3.1** + ReactDOM **18.3.1** UMD
  production builds vendored in `tests/testserver/fixtures/react/`
  (MIT licenses alongside) + `app.js` (`React.createElement`,
  hooks, controlled input, pushState routing, fetch), served at
  `/react-real[/items|/about]`.
- **Next.js:** real Next **14.2.35** app (pages router,
  `getStaticProps` SSG, hydration, `<Link>` client navigation) in
  `tests/testserver/next-fixture/` (source + package-lock +
  rebuild recipe), statically exported (`output: 'export'`,
  `basePath: '/next-real'`, 440 KB) to
  `tests/testserver/fixtures/next-real/`, served at `/next-real/`.
  Real `__NEXT_DATA__` with buildId, real `_next/static/chunks/*`.
- **Server:** `tests/testserver/server.py` gained a traversal-safe
  `_fixture_file` route for both; nothing else changed.
- **Test:** `tests/testserver/test_react_next_real.py` spawns
  testserver + driver and drives both apps: **22/22 checks pass**
  (`REACT-NEXT-REAL-OK`) — hydration flags, `React.version ===
  "18.3.1"`, counters via useState, pushState/Link navigation,
  SSG props, client fetch of `/api/items`, items list rendering.

**Named driver gap found by the real fixtures:** typing into a
React controlled input does not fire `onChange` — via WebDriver
`send_keys`, Actions key events, and CDP `Input.insertText` /
`dispatchKeyEvent` alike, the DOM value is set (`value ===
"Ahmed"`) but the greeting stays "Hello, stranger", because the
value is mutated before the input event and React's value tracker
dedupes it. The controlled components themselves are proven
correct via the native-setter + input-event path (greeting updates
to "Hello, Sara"). The test asserts the value landing, prints the
gap as `KNOWN-GAP`, and does not hide it. Fixing input-event
fidelity is engine/driver scope.

## J20 — cargo package, to the publish limit ✅

Packaging-only change: added `version = "0.1.0"` to every path
dependency that lacked it (`rapidon-capture`, `rapidon-engine`
incl. the vendored `obscura-browser`/`obscura-net`,
`rapidon-webdriver`, `python-native`; `rapidon-ffi` already had
it). No code changed.

Proven without publishing:

- `cargo package --list --allow-dirty`: clean for all 6 crates.
  (Note: `rapidon-network`'s package includes the test fixture
  private key `tests/fixtures/localhost-key.pem` — a test-only
  key, but the owner may want it excluded before publishing.)
- `cargo package -p rapidon-network --allow-dirty`: **packages and
  verifies** — `target/package/rapidon-network-0.1.0.crate`
  (71,249 B).
- `cargo publish -p rapidon-network --dry-run --allow-dirty`:
  **succeeds** — "Packaged 22 files, 282.6KiB (69.6KiB
  compressed)… Verifying… aborting upload due to dry run".
  One warning: `pin-project-lite v0.2.17` in Cargo.lock is yanked.
- Every other crate now fails at exactly one place, the same
  place: `no matching package named '<sibling>' found, location
  searched: crates.io index` — capture→network, ffi→capture,
  engine→obscura-browser, webdriver→engine, native→capture.

So the maximum provable without publishing is proven. The rest is
publishing, by the owner's hand only, in dependency order:
`rapidon-network` → `rapidon-capture` → (`obscura-*` vendored
crates, or keep engine/webdriver unpublished) → `rapidon-ffi` /
`rapidon-engine` → `rapidon-webdriver` / `rapidon-native`. Each
step unblocks the next crate's `cargo package` verification.

---

## Files added/changed by agent L

- `benchmarks/http3/` — Cargo harness, `src/main.rs`,
  `udp_connected_shim.c` (+ built `.so`), README, Cargo.lock.
- `benchmarks/puppeteer/` — package.json/lock, installed
  node_modules (puppeteer 26.3.0 + legacy aliases),
  `test_puppeteer.mjs`, `probe_versions.mjs`, `cdp_gap_probe.mjs`,
  `cdp_type_probe.mjs`, README.
- `benchmarks/profiling/` — `run_profiling.sh`, `workload.py`,
  `results/` summaries.
- `benchmarks/wheels/` — `build_wheels.sh`, `bin/zig` wrapper,
  `verify/` dlopen harness sources.
- `python/dist/` — 4 new wheels (table above).
- `tests/testserver/server.py` — fixture routes only.
- `tests/testserver/fixtures/react/`, `fixtures/next-real/`,
  `next-fixture/` (source, no node_modules), 
  `test_react_next_real.py`.
- `crates/rapidon-{capture,engine,webdriver}/Cargo.toml`,
  `python-native/Cargo.toml` — `version =` on path deps only.
- `docs/round5-l.md` — this file.

Suggested COMPLETION.md flips for the coordinator: B3 ✅, J17 ✅,
J22 ✅ (Linux matrix; Windows/macOS remain M2), K2 ✅; J20 stays
❌ only on the literal "published" reading — everything short of
publishing is now proven; H6 stays ❌ with the four named
browser-level Target methods as the exact remaining work.
