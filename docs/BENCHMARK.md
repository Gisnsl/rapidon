# Benchmark — local, measured (2026-12-26, Round 5 update)

Loopback only, on this VM (AMD EPYC 9D25 host, 4 vCPU visible,
1.5 CPU quota). **Read the contention note before quoting any
absolute number**: rounds 5e/5f ran while parallel agents were
compiling, which inflates latencies (visible ~65–70 ms quanta in
p90/p95). The round-4 uncontended baseline remains the quiet-VM
reference. Raw round-5 data: `benchmarks/results-round5.json`
(every leg reports n/median/p90/p95/min/max, req/s and MB/s where
applicable). Rerun on a quiet VM before any public claim.

## Headline numbers

| Metric | Round 4 uncontended median | Round 5f contended median (7 runs) |
|---|---:|---:|
| Cold spawn → `GET /status` | 3.9 ms | 9.1 ms |
| Session create | 1.2 ms | 5.5 ms |
| First goto | 20.1 ms | 25.3 ms |
| Warm goto | 13.8 ms | 19.7 ms |
| execute/sync | 0.8 ms | — (5.26 ms median in round-5e leg, p95 74.6 contended) |

Norender release-dist, local origin, DISPLAY unset. The round-4
goto floor (~54 ms in round 3) was Nagle in our own test server,
fixed with TCP_NODELAY; ~13 ms engine bootstrap remains
structural. Size (round 5f): norender **59,427,920 B**
(xz 15,155,728), render **79,187,032 B** (xz 27,884,888).

## Round 5e legs (contended; methodology in results-round5.json)

Driver leg (`benchmarks/bench_round5.py`, round-4 norender binary
58,424,400 B, headless env, parallel rustc load throughout):

| Metric | median | p90 | p95 | n |
|---|---:|---:|---:|---:|
| startup → /status | 18.98 ms | 77.85 | 80.87 | 10 |
| session create | 5.09 ms | 6.99 | 7.59 | 10 |
| goto warm | 118.13 ms | 197.02 | 210.62 | 30 |
| execute/sync | 5.26 ms | 70.30 | 74.60 | 50 |

- **10 sessions**: create each median 4.72 ms; parallel
  5×(goto+execute) per session = 100 ops in 2.301 s wall
  (43.5 ops/s), 0 errors; RSS idle 7,592 KiB → 10 created
  10,488 KiB → loaded 74,396 KiB.
- **50 sessions**: at round-5e time the cap was 16 (17th refused,
  RSS at cap 75,232 KiB). Round 5f raised the cap to **64** and
  measured 50 concurrent sessions created/used/deleted cleanly
  (`tests/round5_f_driver_test.py`).
- **CPU**: driver 1.01 CPU-s over the 2.301 s 10-session load =
  **43.9% of one core** (11.0% of the 4-vCPU VM).
- **Profiling**: `perf` is not installed on this VM (reported,
  not papered over). `strace -c -f`: futex 59.1% of syscall time,
  wait4 18.9%, accept4 15.5% — thread synchronisation dominates,
  consistent with thread-per-session + V8 isolates.

HTTP leg (`rapidon-http-bench`, embedded TCP_NODELAY origin+proxy,
two contended runs — do not quote as ceilings; round-2 uncontended
GET was 28–39k req/s):

- **POST throughput**: small JSON 35 B, 2000 req @ conc 50:
  **6,067 / 5,926 req/s** (median 2.22 ms, p95 13.01 ms run 1);
  10 KiB body 1000 @ 20: 10,485 req/s; single connection
  500 @ 1: 4,386 req/s. GET reference same server:
  7,173 / 3,408 req/s.
- **Streaming**: 32 MiB via `bytes_stream()`, 3 runs:
  **417.6 / 1,066.8 / 456.2 MB/s**; buffered `bytes()` contrast
  140.2 MB/s. Loopback copy speed, not network throughput.
- **Proxy latency**: sequential keep-alive GET n=100, direct
  median 0.058 ms vs via embedded forward proxy 0.094 ms
  (**+0.036 ms median**; noise-dominated at sub-ms scale — the
  honest statement is "proxy hop ≪ 1 ms on loopback").

## Competitor comparison (round 5e, all four legs ran)

Same embedded page, same operations, back-to-back
(`benchmarks/bench_competitors.mjs`, `bench_selenium.py`).
Chromium is the Playwright-bundled Chrome for Testing
159.0.8154.6 x86_64 on this VM.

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
same server. **No "faster than Selenium" marketing claim is made
from one contended VM run** — the table is the evidence; rerun
quiet for publication.

## Round 3 table (historical baseline)

Round 2 release-dist variants, second (page-cache-warm) run;
goto/screenshot sat on a ~54 ms floor that round 4 traced to
test-server Nagle. Kept for history, superseded above.

| Operation | n | render median | render p90 | no-render median | no-render p90 |
|---|---:|---:|---:|---:|---:|
| Startup → `GET /status` ready | 5 | 6.2 ms | 6.8 ms | 6.3 ms | 6.7 ms |
| Session create (warm) | 4 | 11.5 ms | 12.8 ms | 10.8 ms | 15.4 ms |
| goto `/` | 10 | 53.9 ms | 54.5 ms | 54.1 ms | 55.3 ms |
| execute_script `return 1+2*3;` | 20 | 0.47 ms | 0.74 ms | 0.58 ms | 1.01 ms |
| find_element `#text-input` | 20 | 1.13 ms | 2.08 ms | 1.00 ms | 1.23 ms |
| screenshot (PNG) | 10 | 54.4 ms | 87.7 ms | unsupported | — |

Memory then (driver RSS): idle ~8 MiB, session + page ~32–35 MiB,
after bench ~34–43 MiB. Round-5 multi-session RSS is above.

## rapidon-network HTTP throughput (round 2, uncontended)

`crates/rapidon-network/examples/bench.rs`, release-dist,
in-process keep-alive loopback server, small JSON body:

| Requests | Concurrency | req/s | avg ms/req |
|---:|---:|---:|---:|
| 2,000 | 50 | 39,067 / 31,228 (two runs) | 0.03 |
| 5,000 | 50 | 28,032 | 0.04 |
| 2,000 | 10 | 38,221 | 0.03 |
| 2,000 | 1 | 17,499 | 0.06 |

Loopback, no TLS, no proxy, 35-byte body: a client-overhead
ceiling, not internet throughput.

## Not measured

- Quiet-VM rerun of the round-5 legs (publishable absolutes).
- Real websites, TLS to the internet, large DOMs, long sessions,
  leaks.
- Android device performance (no engine binary; see ANDROID.md).
- Python SDK overhead on top of the driver.
- Capture export/query cost at thousands of entries.
- Heap profiling (heaptrack/valgrind/perf absent on this VM).

## Reproduce

```bash
python3 benchmarks/bench_round5.py            # round-5 driver leg
node benchmarks/bench_competitors.mjs         # competitor legs
python3 benchmarks/bench_selenium.py          # Selenium leg
python3 benchmarks/bench_driver.py            # round-3 driver table + RSS
python3 benchmarks/cdp_probe.py               # CDP behavior probe (obscura)
cargo build --profile release-dist -p rapidon-network --example bench
./target/release-dist/examples/bench 2000 50  # HTTP throughput
```
