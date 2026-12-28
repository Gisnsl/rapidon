# RAPIDON Round 5 — Agent D report (network + capture queue)

Scope honoured: `crates/rapidon-network/**`,
`crates/rapidon-capture/**` (new `queue.rs` + tests, plus a small
additive block in capture `lib.rs`: `pub mod queue`, re-exports,
`summaries`/`summary`/`request_body_of`/`response_body_of` — agent A
also worked in capture; no overlapping files were rewritten, and the
full capture suite passes with both sets of changes), and this file.
No Android, no publishing, no mocks. Proxy rule preserved everywhere:
a configured proxy that fails is an error, never a direct fallback —
including two new places where a silent bypass was possible and is
now refused explicitly (HTTP/3 + proxy, ambient `HTTP_PROXY` env).

## Closed, with evidence

All integration tests run against local servers (raw TCP HTTP origin,
rustls HTTPS origin with a test CA + localhost leaf in
`crates/rapidon-network/tests/fixtures/`, CONNECT proxy, SOCKS5
proxy, WebSocket echo server plain + TLS):
`crates/rapidon-network/tests/round5.rs` (20 tests) and
`crates/rapidon-capture/tests/queue.rs` (6 tests), plus unit tests in
the new modules.

### B10 Multipart — `src/multipart.rs`
Hand-rolled `multipart/form-data` encoder (no new dependency; body
materialized so the capture observer records the exact bytes):
text/binary/file-bytes/file-from-disk parts, generated or pinned
boundary (pinned boundary occurring in a part body is an error),
disposition escaping (CR/LF stripped, quotes escaped).
`RequestBuilder::multipart(form)`. Test
`multipart_upload_reaches_server_intact`: 4 parts incl. a disk file,
server-side echo verified (boundary, dispositions, payloads, closing
delimiter, part count).

### B15 Cancellation — `src/cancel.rs`
`CancellationToken` (cloneable, cancel from any task) +
`RequestBuilder::cancel_token`. Cancels connect/send/redirects/
buffered body; the returned `Response`'s `bytes()`/`bytes_stream()`
honour the same token. Pre-cancelled = no network traffic, observer
still gets a `cancelled` record. Tests:
`cancellation_pre_cancelled_touches_no_network` (origin hits = 0),
`cancellation_mid_flight_aborts_slow_request` (1.5 s endpoint aborted
< 1 s), `cancellation_stops_streaming_body`.

### B5 DNS caching — `src/dns.rs`
`CachingDnsResolver`: TTL cache (default on, 60 s) in front of the OS
resolver or a custom `DnsResolver` upstream (`StaticDnsResolver`
included), bounded entries with earliest-expiry eviction, optional
negative TTL (off by default), hit/miss/eviction statistics via
`NetworkClient::dns_cache_stats()`. Wired as reqwest's resolver, so
direct and locally-resolved proxy targets use it; `socks5h` remote
DNS bypasses it by design. Tests: unit TTL/eviction/negative-cache;
integration `dns_cache_serves_repeat_lookups` (counting upstream:
3 connects with pooling off → 1 upstream call, ≥2 hits),
`dns_cache_default_localhost_and_static_resolver`.
Side fix found by these tests: with no proxy configured the client
now calls reqwest `no_proxy()` explicitly, so an ambient
`HTTP_PROXY` environment (or a system-proxy feature unified in by
another workspace crate) can no longer silently reroute "direct"
traffic — observed live in this VM, where `rapidon.test` was being
sent to the sandbox egress proxy.

### B6 TLS session reuse — proven, plus explicit roots
`ClientConfig::root_certificates_pem` /
`add_root_certificate_pem` (verification always on; no
accept-invalid path added). Tests against the local rustls origin
with pooling disabled (every request = fresh TCP+TLS, server records
`handshake_kind` per connection):
`tls_session_reuse_resumes_handshakes` (TLS 1.2: Full, then Resumed,
Resumed), `tls13_session_ticket_reuse` (TLS 1.3: Full, then ticket
resumption), `https_direct_with_explicit_root_and_verification_on`
(no root → handshake rejected, origin HTTP hits stay 0).

### B18 HTTPS CONNECT proxy — proven
`https_connect_proxy_with_auth_actually_tunnels`: proxy records
exactly `CONNECT localhost:<port> HTTP/1.1` with
`Proxy-Authorization: Basic …`, TLS runs inside the tunnel, origin
answers. `https_connect_refusal_and_bad_auth_never_fall_back`:
403 refusal and 407 bad-auth both error with origin connections = 0.

### B22 Proxy health checks — `src/proxy.rs`
`ProxyConfig::health_check(target, timeout)` /
`NetworkClient::proxy_health(...)` / `check_proxy_health(...)`:
real wire checks — TCP connect, protocol greeting/auth, and with a
target a full CONNECT/SOCKS5 tunnel; without a target a protocol
probe (SOCKS5 greeting+auth, HTTP absolute-form probe). Returns
`ProxyHealth { healthy, latency, stage, detail, status_code }`;
healthy only when every asked stage actually succeeded.
`proxy_health_checks_http_and_socks` covers healthy HTTP+auth
(tunnel + probe), wrong auth (407 recorded), dead proxy
(stage = TcpConnect), healthy SOCKS5+auth (tunnel + probe), wrong
SOCKS5 credentials, and the client-level helper.
`ProxyConfig::redacted_url()` masks the password for logs/caps.

### B24 Proxy for WebSockets — `src/websocket.rs` (+ `src/proxy.rs`, `src/tls.rs`)
Real RFC 6455 client on the byte stream: handshake validation
(`Sec-WebSocket-Accept` checked, subprotocol must be offered),
client masking, fragmentation reassembly, ping→auto-pong, close
handshake with code/reason, message-size bound, read/connect
timeouts, cancellation token. Transport is direct TCP, TLS
(`wss://`, webpki roots + explicit extra roots), HTTP CONNECT
proxy, HTTPS proxy, or SOCKS5/SOCKS5H (auth, remote DNS for `h`) —
the same tunnel code as the health checks, no silent fallback.
Tests: `websocket_direct_echo_frames_and_close` (text, binary at
10/200/70 000 bytes = all length encodings, ping/pong, fragmented
reply, server ping auto-pong verified server-side, server close
1001), `websocket_subprotocol_negotiated`,
`websocket_via_http_connect_proxy` (CONNECT line recorded),
`websocket_via_socks5_and_socks5h` (auth user + domain target
recorded), `websocket_dead_or_refusing_proxy_never_falls_back`
(origin handshakes = 0), `wss_via_connect_proxy_and_direct`
(incl. verification failure without the root).

### D17 Lazy / backpressure / queue — `crates/rapidon-capture/src/queue.rs`
- `BoundedQueue<T>`: bounded FIFO, overflow policies
  Reject/DropOldest/DropNewest, `push_blocking` (backpressure),
  pop/pop_timeout/drain_batch/close, counted drops/rejections/
  high-water — nothing vanishes silently.
- `QueuedCaptureSink`: `ExchangeObserver` → bounded queue → worker
  thread → `CaptureStore`; TryPush or Blocking producer mode,
  `flush`/`shutdown`, pending/recorded stats, paused-start for
  staged startup. A DropOldest eviction accounting bug (pending
  counter leak) was caught by its test and fixed via
  `try_push_counted`.
- Lazy bodies: `CaptureStore::summaries()`/`summary(id)` (metadata
  + sizes, no body clones), `request_body_of`/`response_body_of`
  (clone one body on demand), `LazyBody` (loader runs once,
  metadata without loading).
Tests: capture unit queue/lazy (5), `tests/queue.rs` (6):
real-HTTP sink recording, paused overflow bounded+counted
(10 in, cap 3 → 3 kept, 7 counted drops), DropOldest keeps newest,
blocking producer measurably backpressured (≥80 ms wait, nothing
dropped), lazy summaries + body-on-demand over real HTTP.

### B3 HTTP/3 — implemented opt-in; measured decision to keep it off by default
Implemented behind cargo feature `http3` (`reqwest/http3`:
quinn + h3): `ClientConfig::http3_prior_knowledge(true)` marks
requests `Version::HTTP_3` (reqwest only takes the QUIC path for
such requests — found by test, a client-level flag alone silently
stayed on TCP). Measured facts behind the decision:

- **Size** (`examples/http_probe`, release-dist, same code):
  without HTTP/3: 2,998,272 B (xz -9: 1,258,312 B);
  with `--features http3`: 3,693,664 B (xz -9: 1,504,164 B) —
  **+695,392 B (+23.2%)**, xz +245,852 B (+19.5%), for the QUIC
  stack (quinn/h3) alone, on a 3 MB network-layer binary. On the
  58 MB driver that is ~+1.2% if ever enabled there.
- **Build constraint**: reqwest's http3 is unstable and requires
  `RUSTFLAGS='--cfg reqwest_unstable'` for the *whole* build;
  making it default would impose that on the driver/FFI/Python
  builds and accept patch-release API churn in the shipped binary.
- **Proxy incompatibility**: reqwest's QUIC path cannot tunnel;
  HTTP/3 + proxy is therefore refused explicitly at client
  construction instead of silently bypassing the proxy.
- **Runtime verification blocked in this VM, proven**: UDP `sendto`
  returns EPERM in this sandbox even on loopback (Python and Rust
  probes: bind succeeds, send fails `Operation not permitted` for
  127.0.0.1, ::1 and external). The local QUIC origin binds and
  listens; the client can never emit a packet, so the end-to-end
  test (`http3_prior_knowledge_against_local_quic_origin`, local
  quinn+h3 origin, asserts `Version::HTTP_3`) is `#[ignore]`d with
  the exact run command for a UDP-capable machine. It compiles
  under `--features http3`.
- Requesting HTTP/3 in a default build is an explicit
  `ErrorKind::Unsupported` error (tested), never a silent HTTP/2
  downgrade.

Decision: HTTP/3 available as an explicit opt-in feature; default
build unchanged in size and behaviour. This closes B3 as
"implemented when feasible" with the feasibility evidence above;
the one unverified piece is a live QUIC exchange, blocked by the
sandbox, not by the code path.

## Dependencies / size / speed

- New direct deps: `rustls`, `tokio-rustls`, `webpki-roots` (all
  already in the tree via reqwest — no new transitive crates),
  `base64`, `sha1` (already in the workspace lock). Dev-only:
  `h3`, `h3-quinn`, `quinn`, `http` for the HTTP/3 origin test.
- Default build: no QUIC stack linked (feature off). DNS cache and
  cancellation are allocation-light; multipart/WS/health code is
  only reachable when called.
- Throughput spot-check after the changes (`examples/bench`,
  5000 requests, concurrency 50, loopback, while other round-5
  agents were compiling on the same VM): 17,001 req/s. Round 4
  measured 28k-39k req/s on an idle VM, so this is a
  same-order-of-magnitude sanity check under load, not a
  regression measurement.

## Remaining / notes for the coordinator

- B3 live QUIC exchange: run the ignored test where UDP works
  (command in the test). Until then B3 evidence is
  compile + size + explicit-error tests, stated as such.
- Python SDK / FFI do not yet expose multipart/cancel/DNS/WS/health
  (outside this scope; the Rust API is ready for them).
- Capture `lib.rs` additive block (queue module + summaries) is the
  only overlap surface with agent A; merge is textual, suite green.
- Test fixture CA/leaf are test-only (10-year, localhost SAN);
  never ship them as trust roots.
