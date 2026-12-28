# RAPIDON — Zero Process Crash audit (2026-12-27)

> Scope: every way a RAPIDON process can die unexpectedly — Python
> SDK, C ABI / C++, Rust driver + engine (V8 in-process), PyO3 native
> module. No JNI surface exists in this tree (the Java example talks
> W3C HTTP via RemoteWebDriver; there is no `.so` loaded into a JVM).
>
> **Honest claim, stated once:** this document does **not** claim
> "zero crashes, ever". It claims **zero unexpected process deaths
> in the documented tests below, at their stated repetition counts**,
> plus a named list of residual fatal paths that no in-process code
> can contain (kernel OOM-kill, V8 fatal abort under memory pressure
> beyond the guards, hardware faults) and what contains each of them
> at the process boundary. Anything not measured is labelled as such.

## 1. Architecture: where the crash boundary actually is

```
Python process ──HTTP──► rapidon-driver process ──► V8 isolate(s)
  (SDK / Selenium)        (one per webdriver.Rapidon() /
                           rapidon.launch() / selenium_driver())
C/C++ process ──FFI──► librapidon (HTTP+capture only, NO V8 linked)
Python process ──PyO3─► rapidon._native (HTTP+capture only, NO V8)
```

- **Python entry points already isolate the engine per driver
  object.** `from rapidon.norender import webdriver, By` then
  `driver = webdriver.Rapidon()` (and `rapidon.render`,
  `rapidon.launch()`, `rapidon.selenium_driver()`) spawns a dedicated
  `rapidon-driver` subprocess. A fatal V8 abort kills that
  subprocess, never Python. This round made that death surface as a
  clear, typed exception instead of a raw socket error (§4).
- **Inside one driver process, sessions share fate on a fatal
  abort.** Each session has its own thread + V8 isolate, and Rust
  panics are now contained per session (§3), but a V8 fatal
  (SIGTRAP/OOM abort) cannot be caught by `catch_unwind` — verified
  experimentally in round 7 (`address_space.rs`: panic → caught,
  `raise(SIGTRAP)` → exit 133, `abort` → exit 134). Users who
  connect several sessions to one shared driver via
  `webdriver.Remote(command_executor=...)` therefore share one
  crash domain; users who create one `webdriver.Rapidon()` per
  session do not. §7 measures worker-process-per-session inside the
  driver and states why it was not built in this round.
- **librapidon / `_native` link no V8 at all**, so their crash
  surface is FFI memory safety only (§2, §5).

## 2. Crash audit findings and fixes

### 2.1 C ABI (`crates/rapidon-ffi`, `include/rapidon.h`) — FIXED

Already present before this round: every entry point wrapped in
`catch_unwind` (`guard`), NULL checks, struct-size versioning,
deep-copied async requests, in-flight tracking with graceful
destroy, thread-local last-error.

Found and fixed this round:

| # | Defect | Consequence before | Fix |
|---|---|---|---|
| F1 | Handles dereferenced blindly | Use-after-destroy / double-destroy / fabricated pointer = UAF / double-free / segfault | Live-handle registries (clients, responses, HAR strings). Stale/fabricated handle → `RAPIDON_ERR_INVALID_ARGUMENT`; double destroy / double `rapidon_string_free` / foreign pointer → no-op. Validate+clone+begin-in-flight is atomic vs. a concurrent destroy |
| F2 | `header_count` / `body_len` trusted | Bogus sizes → out-of-bounds read in `slice::from_raw_parts` + copy, or giant-allocation abort | Caps: 8192 headers, 1 GiB body → `RAPIDON_ERR_INVALID_ARGUMENT` |
| F3 | `Mutex::lock().unwrap()` everywhere | One panic while holding a lock poisons it; the next `unwrap()` panics again — inside `InflightGuard::drop` that is panic-during-unwind = process abort | Poison-tolerant locking throughout the FFI crate; saturating in-flight counter |

Contract updated in `rapidon.h` (ownership section + per-function
notes). ABI version unchanged (1.1): no signature changed, only
previously-UB inputs now return errors.

### 2.2 C++ wrapper (`cpp/include/rapidon/rapidon.hpp`) — FIXED

RAII/move-only `Client`/`Response` were already sound (moved-from =
NULL handle = clean error). Fixed:

- The async completion lambda could throw (e.g. `promise::set_value`
  allocation failure) and unwind **across the C ABI into Rust** —
  foreign unwind through Rust frames is UB/abort, not catchable.
  Now `noexcept` + catch-all that still releases the response.
- `export_har()` leaked the HAR string if the `std::string` copy
  threw; now guarded by `unique_ptr` with `rapidon_string_free`.

### 2.3 PyO3 native module (`python-native/src/lib.rs`) — FIXED

Runs **in the Python process**, so a crash here is a Python crash.
No `unwrap`/`expect` on user-controlled paths; errors map to typed
Python exceptions; GIL released during requests. Fixed:

- `py_to_json` recursed unbounded: a cyclic/deeply-nested `json=`
  argument would overflow the Rust stack and segfault Python. Now
  depth-capped at 128 → `ValueError`.
- `Duration::from_secs_f64(t)` panics on huge finite `t`
  (e.g. `timeout=1e300`); timeouts are now capped (~10 years) and
  rejected with `ValueError` beyond that.

### 2.4 Driver HTTP layer (`crates/rapidon-webdriver/src/main.rs`) — FIXED
*(small isolated edits in this file, declared per round rules)*

Already present: 10 MiB body cap, bounded session command queue
(64), session cap (64), window cap (16), BiDi message cap (10 MiB),
address-space guard (round 7), thread-per-connection,
thread-per-session.

Found and fixed this round:

| # | Defect | Consequence before | Fix |
|---|---|---|---|
| D1 | `read_line` for request/header lines unbounded; header count unbounded | A client streaming an endless header grows driver memory until OOM abort (measured: 2 MiB header accepted into memory) | Request line ≤ 64 KiB (414), header line ≤ 64 KiB and ≤ 256 headers (431) |
| D2 | No socket read/write timeouts | Slow-loris connections pin threads forever | 600 s read/write timeouts on HTTP connections; cleared on WebSocket upgrade (BiDi/CDP are legitimately long-lived) |
| D3 | `thread::spawn` in accept loop | OS thread exhaustion under a connection flood panics the accept loop = driver death | `Builder::spawn`; failure drops that connection, driver keeps serving |
| D4 | Panic in `route()` | Connection thread dies, client gets a reset with no W3C error | `catch_unwind` → 500 `unknown error` with the panic message |
| D5 | Panic in a session command / session init | Session thread dies; cleanup (storage persist, session-map removal) skipped; init panic = full 30 s ready-timeout before `session not created` | `catch_unwind` around init (immediate `session not created`) and around each command (500 `unknown error`, **only that session closes**, cleanup runs, driver + other sessions unaffected). Runtime-build `expect` also converted to an error |

### 2.5 Engine / V8 (`crates/rapidon-engine`) — FIXED (the big one)

**Runaway user JavaScript wedged the session forever.** The W3C
script timeout was stored and enforced for `execute/async`, but
`execute/sync` had no timeout parameter at all: measured on the
pre-fix norender binary, `while(true){}` and a catastrophic regex
`/(a+)+$/` against 41 chars both ran past a 30 s client timeout
with the session thread stuck (the orphaned probe driver was still
burning a CPU core minutes later and had to be SIGKILLed). Every
queued command behind it — including `DELETE /session` — waited
forever. That is a process-liveness failure even though the process
technically stayed alive.

Fix: user script (`execute_sync_with_timeout`, and the initial
evaluation of `execute_async`) now runs under the engine's V8
watchdog (`obscura_js::cdp_watchdog`, already linked transitively;
now a direct dependency of `rapidon-engine` for the watchdog API —
no size change, same code). On expiry V8 execution is terminated,
the termination flag is cleared so the isolate/session stays
usable, and the client gets W3C `script timeout`. The classic
`execute/sync` and BiDi `script.evaluate` (non-await) paths pass
the session's configured script timeout (null = capped at 600 s,
same declared cap as `execute/async`). Internal DOM evaluations
are deliberately **not** watchdog-armed, so a modal dialog waiting
on the user is not terminated from under them.

Already contained before this round (verified by test, §6): JS
stack-overflow recursion → `javascript error` (RangeError), JS
exceptions → `javascript error`, cyclic return values, deep
(20k) / huge (200k-node) DOM, 50 MiB strings, 256 MiB allocation,
navigation settle watchdogs inside the engine, heap-limit recovery
in the JS runtime, and the RLIMIT_AS pre-check that refuses JS
init / extra sessions with `session not created` instead of
letting the Oilpan cage abort the process (round 7, task 10).

### 2.6 Python SDK (`python/rapidon/`) — FIXED

| # | Defect | Fix |
|---|---|---|
| P1 | Driver death surfaced as raw `URLError`/urllib3 retry error; API-after-quit as connection-refused | `Browser._check_usable()`: after quit → `InvalidSessionIdException`; spawned driver exited → new `DriverProcessExitedError` (with `returncode`, exported from `rapidon`) saying the session is gone and Python is unaffected. Selenium path: `execute()` override raises Selenium `InvalidSessionIdException` after quit and a clear `WebDriverException` naming the driver exit |
| P2 | `Browser._terminate_process` killed without `wait()` → zombie; `launch()` failure paths `terminate()` without reap → zombie/orphan | Always terminate → wait → kill → wait (reap) |
| P3 | No `atexit` cleanup in `rapidon.launch()` (only `selenium_driver` had it) → orphan driver on interpreter exit | `atexit` hook registered for spawned drivers, unregistered on close |
| P4 | `close()`/`quit()` not thread-safe; a throwing BiDi/CDP close could skip process cleanup; Selenium `quit()` raised when the driver was already dead | Lock-guarded idempotent close; cleanup steps individually contained; Selenium `quit()` never raises |
| P5 | `_DriverClient.command` let connection-reset / incomplete-read during body read escape as raw socket exceptions | Mapped to `RapidonConnectionError` (typed SDK error) |
| P6 | `Page.close()` could raise on a dead driver | Contained: marks browser closed, reaps process, returns `[]` |

Interface unchanged: `from rapidon.norender import webdriver, By`
→ `driver = webdriver.Rapidon()` works exactly as before, render
and norender, all four architectures by design (pure-Python +
subprocess changes; the Rust changes are portable std-only code).

## 3. Memory / exception / thread safety summary

- **Ownership:** WebDriver session = one thread + isolate in the
  driver; element ids are strings validated against the session
  (stale/foreign element → `stale element reference`, measured).
  C ABI handles are registry-validated (§2.1). Python objects hold
  no native pointers except through the driver subprocess.
- **Exceptions never cross FFI:** Rust panics → status codes (C
  ABI), Python exceptions (PyO3, via PyO3's own panic handling plus
  the fixes in §2.3), W3C error JSON (driver). C++ exceptions are
  contained in the wrapper (§2.2). A recoverable error never ends
  the driver; a session-command panic ends only that session.
- **Threads:** session commands are serialized per session
  (bounded queue, explicit error when full); sessions run
  concurrently on separate threads; HTTP is thread-per-connection
  with bounded lines/headers/timeouts; FFI client is safe for
  concurrent sends (measured 8×50) and destroy-with-async-pending;
  Python `quit()` is lock-guarded against concurrent quit/command
  races (measured).
- **Deadlock:** dialog/intercept handling off the session thread
  was already designed for this; the new watchdog also bounds the
  execute/sync-opened-dialog freeze by the script timeout.

## 4. Browser lifecycle & crash recovery

Measured by actually killing the driver (`tests/crash_recovery_test.py`):
SIGKILL and SIGABRT mid-session, via both `rapidon.launch()` and
`webdriver.Rapidon()`:

- Python stays alive; next command raises the clear typed error
  with the driver's returncode (−9 / −6).
- `quit()`/`close()` after the crash: idempotent, never raises,
  repeated and concurrent calls safe.
- No zombie: the child is reaped (`/proc/<pid>` gone).
- Recovery is a fresh launch, which works immediately. There is no
  session resume — element references from the dead session are
  invalid, and the error says so.
- API after quit (title/element/goto) raises
  `InvalidSessionIdException`, not a socket error.
- Deleting a session while a command is pending on it resolves
  with responses on both sides (hostile suite), never a hang.

## 5. Sanitizers

- **Rust ASan/UBSan/TSan: not available in this environment.**
  Only the stable toolchain is installed
  (`stable-x86_64-unknown-linux-gnu`); `-Zsanitizer` requires
  nightly. Installing a nightly toolchain was out of scope for
  this round; stated plainly instead of claimed.
- **C side: ASan+UBSan run** over `tests/crash_ffi_test.c` linked
  against the debug `librapidon` (the C test code and boundary are
  instrumented; the Rust library internals are not — that is the
  honest limit of this run). Result: §6.
- Debug symbols: the FFI test and `cargo test` run against debug
  builds; the shipped driver profile (`release-dist`) strips
  symbols for size (user priority). Panic messages are still
  reported in W3C errors / `rapidon_last_error`.
- No valgrind in this environment either (checked).

## 6. Tests and measured counts

All runs 2026-12-27, Linux x86_64, this tree. Driver binaries:
release-dist render snapshot (stress/lifecycle/hostile-HTTP) and
release norender (hostile-JS, after the watchdog fix). The machine
was shared with the parallel 100% round, so wall-times are
inflated; counts are exact.

| Suite | What ran | Result |
|---|---|---|
| `tests/crash_stress_test.py` | **10,000 mixed ops** in one session (1,250 each: execute_script, missing element, invalid XPath, invalid CSS, JS throw, title, find-elements, bad argument) + **1,000 session create/delete** (JS isolate churn every 50th) + 8 threads × 250 concurrent commands + hostile HTTP (malformed JSON 400, oversized body 413, endless header 431, 400 headers 431, 50 abrupt disconnects) + lifecycle (double-delete, command-after-delete, stale element from dead session) | **ALL PASS, 0 unexpected errors, driver alive after every phase.** RSS: 9 MiB start → 717 MiB peak after ops phase (V8 heap retained) → 63 MiB after session churn (released; not a monotonic leak) → 342 MiB at end after concurrent phase |
| `tests/crash_js_hostile_test.py` | Infinite loop + catastrophic regex under 2 s script timeout; recursion; JS exception; 20k-deep DOM; 200k-node DOM; 50 MiB string; 256 MiB allocation; cyclic return; dead proxy; delete-while-pending. Driver under 48 GiB RLIMIT_AS | **ALL PASS.** Runaway scripts return `script timeout` at 2.0 s and the same session then answers `return 42` → 42. Pre-fix, both runaway cases ran past a 30 s client timeout and wedged the session (measured) |
| `tests/crash_recovery_test.py` | SIGKILL + SIGABRT of the driver mid-session via `aa.launch()` and via `webdriver.Rapidon()` (Selenium 4.55); quit-after-crash ×2; zombie check; relaunch; API-after-quit; 8-thread concurrent quit racing 4 command threads | **ALL PASS (16 checks).** Clear typed exceptions with returncodes −9/−6, no zombies, relaunch works |
| `tests/crash_ffi_test.c` | NULLs, bogus `header_count`/`body_len`/NULL-body/method/URL, 8 threads × 50 concurrent GETs on one client, 20 async + destroy-with-pending, use-after-destroy, double-destroy, fabricated handle, foreign `string_free`, 1,000 client create/destroy | **ALL PASS (17 checks), ASan+UBSan clean including leak detection** (C side instrumented; see §5) |
| `cargo test -p rapidon-ffi` | Existing 8 + new stale-handle/double-destroy and bogus-size tests | **10/10** |
| `cpp/tests/rapidon_cpp_test.cpp` | Existing C++ suite recompiled with ASan+UBSan against the new library | **38/38, sanitizer-clean** |
| Python SDK suite | `python -m unittest discover -s python/tests` against norender binary | 120 ran: 116 pass, 3 skipped (render-leg + loud-failure), 1 error = screenshot test on the norender binary (`unsupported operation`, expected for that variant; the same test passes against the render binary). No SDK regression from §2.6 |
| `tests/round4_driver_test.py` | Existing driver regression suite against a binary containing this round's driver changes | **80/80** |

Zero unexpected process deaths occurred in any suite above. The
only process deaths were the deliberate SIGKILL/SIGABRT cases,
which behaved as designed.

## 7. Worker-process-per-session: evaluation and measured cost

The only architecture that contains a *fatal* V8 abort to one
session inside a shared driver is a worker process per session:
the driver would re-exec itself per session and proxy classic +
BiDi + CDP traffic to the child. Measured on this machine
(norender binary, 60,370,000 bytes) what that costs:

| | Shared driver (today, Remote) | Own driver per session (today's Python entry) |
|---|---|---|
| Spawn → `/status` | — | 17–178 ms (warm ≈ 20 ms) |
| Session create | 4–70 ms | same |
| Navigate + first JS | 205–311 ms | same |
| RSS, 1 session | 30 MiB | 30 MiB |
| RSS, 4 sessions | 45 MiB (+5 MiB/session) | 120 MiB (+30 MiB/session) |
| Binary size | 60.4 MB | unchanged (same binary re-exec'd) |

So worker-per-session costs **≈ +25 MiB RSS per session and
≈ 20 ms extra startup**, zero binary-size growth. Against the
user's priorities (small, headless, very fast open) the RAM cost
is the real one on a phone/Termux; the startup cost is noise next
to first-JS (~250 ms).

**Decision this round: not built inside the driver.** Reasons,
plainly: (1) the documented Python entry points already give
exactly this isolation per driver object, at exactly this measured
cost, today; (2) proxying BiDi/CDP WebSockets, downloads, capture,
auth and profile persistence through a supervisor is a large
change to `main.rs`/`bidi.rs` while the 100% round is editing
those files — the regression risk to WPT numbers is real and the
benefit only materializes for shared-Remote multi-session users;
(3) the fatal paths that remain in a shared driver are already
narrowed by the address-space guard, the script watchdog and
panic containment. If the user wants shared-driver isolation, the
measured cost above is the price and the design is: supervisor
re-execs `rapidon-driver --port 0` per session, forwards HTTP
verbatim, tunnels the two WebSocket endpoints, reaps children on
session delete / supervisor exit, and maps child death to
`invalid session id` for that session only.

## 8. Residual risks (named, with reproduction)

1. **Fatal V8 abort in a shared driver kills all its sessions**
   (not Python, not other drivers). Reproduce: connect two
   sessions via `webdriver.Remote` to one driver, then exhaust
   memory/address space beyond the guards (e.g. many sessions
   allocating hundreds of MiB each under a tight `ulimit -v` that
   still passes the 36 GiB JS-init check but starves later
   allocations). Mitigations in place: RLIMIT_AS guard, heap-limit
   recovery, script watchdog. Full containment = §7.
2. **Kernel OOM-kill** under host memory pressure: no userspace
   code can contain SIGKILL. The Python side now reports it
   clearly (`DriverProcessExitedError`, returncode −9, measured).
3. **Internal DOM evaluation on a hostile page** (e.g. a getter
   that loops forever, triggered by an element command rather than
   `execute/sync`) is not watchdog-armed, to avoid terminating
   modal dialogs. The session thread can wedge; the driver and
   other sessions stay alive, and deleting that session from
   another connection still resolves at the HTTP layer, but the
   wedged thread itself is only reclaimed by killing the driver.
   Reproduce: page defines
   `Object.defineProperty(document,'title',{get(){while(true){}}})`
   then `GET /session/{id}/title`.
4. **Borrowed C pointers** (`rapidon_response_url` etc.) still die
   with their response; the registry cannot extend lifetimes.
   Using one after `rapidon_response_destroy` remains caller UB,
   as documented in `rapidon.h`.
5. **Recycled handle values:** if the allocator reuses a destroyed
   handle's address for a new live handle, a stale copy of the old
   pointer is indistinguishable from the new handle. Inherent to
   C ABIs; the common stale cases are contained (§2.1).
6. **Windows/macOS/Android:** the Rust/Python changes are portable
   by construction, but this round's measurements are Linux
   x86_64 only. Address-space guard is Linux `/proc`-based and
   already documented as inactive elsewhere.
7. **Debug-profile driver aborts on first navigation** (measured
   this round: `cargo build -p rapidon-webdriver
   --no-default-features`, then `POST /session/{id}/url` →
   V8 `Check failed: IsOnCentralStack()`, SIGTRAP). The release
   and release-dist profiles — the delivery profiles — do not
   reproduce it (all suites above ran on them). Root cause not
   isolated this round; do not ship or test against the debug
   driver binary until it is.
