# rapidon-network

RAPIDON's HTTP network layer: an async (tokio) HTTP client with
structured errors and a capture-observer hook consumed by
`rapidon-capture`.

## hyper vs reqwest — decision

| Aspect | hyper (1.x) | reqwest (0.12, on hyper) |
|---|---|---|
| Level | Low-level HTTP/1+2 implementation; client is bring-your-own | High-level client built on hyper |
| Cookies | Build your own jar | Built-in jar (`cookies` feature) |
| Redirects | Implement policy yourself | Built-in, configurable limit |
| gzip/brotli/deflate | Implement decoding + `Accept-Encoding` yourself | Built-in |
| Connection pooling | `hyper-util` legacy client pool, manual wiring | Built-in pool, configurable |
| HTTP proxy / SOCKS5 + auth | Implement CONNECT / SOCKS handshake yourself (or extra crates) | Built-in (`socks` feature), incl. auth |
| TLS | Wire rustls connector yourself | `rustls-tls` feature, ALPN HTTP/2 |
| Timeouts | Manual per-phase | Built-in total + connect |
| Control | Full control over framing, trailers, upgrades | Less low-level control; no raw trailer access |

**Choice: reqwest + rustls.** RAPIDON's HTTP mode needs exactly the
batteries reqwest ships (cookies, redirects, compression, pooling,
HTTP/SOCKS5 proxies with auth, HTTP/2) and building those correctly on
raw hyper would take much longer for no measured benefit at this
stage. reqwest is itself hyper underneath, so HTTP/1.1 and HTTP/2
framing quality is hyper's. If a later phase needs raw control
(trailers, custom CONNECT, HTTP/3), the public API of this crate
(`NetworkClient` / `RequestBuilder` / `Response`) hides reqwest types
except for re-exported `Method`/`StatusCode`/`Version`/`Url`/`Jar`,
so the transport can be swapped behind it.

Note: `default-features = false` — no native-tls/OpenSSL, no system
proxy from environment variables. A proxy is used only when
explicitly configured, and a failing configured proxy errors out;
there is **no silent direct-connection fallback**.

## Features (each covered by `tests/integration.rs` vs local servers)

- GET/POST/PUT/DELETE/HEAD, custom headers, query params, JSON bodies
- Cookie jar (stored + resent, manual insertion, shareable jar)
- Redirects: default (≤10), `Some(0)` off, `Some(n)` limited
- gzip / brotli / deflate auto-decompression
- Total + connect + per-request timeouts, structured `NetworkError`
  with `ErrorKind`
- Connection pooling / keep-alive (`pool_max_idle_per_host`,
  idle timeout, TCP keep-alive) — test proves 5 sequential requests
  reuse 1 connection
- HTTP proxy with Basic auth (test server verifies absolute-URI form
  and `Proxy-Authorization`), SOCKS5 with username/password auth
  (test server verifies RFC 1929 auth + CONNECT target), dead-proxy
  test proves no direct fallback
- Streaming response body (`send_streaming` + `bytes_stream`)
- HTTP/2: ALPN over TLS via rustls; prior-knowledge h2c option,
  tested against a local hyper HTTP/2 server
- Capture hook: `ExchangeObserver` receives method/URL/headers/body,
  status/version/MIME/timing per exchange (see `src/observer.rs` for
  exact semantics and limits)

## Not yet verified / limits

- HTTPS proxy CONNECT and TLS-to-origin are provided by reqwest/rustls
  but not integration-tested here (no local TLS origin in the test
  suite yet).
- Request headers recorded for capture are those set through this API;
  transport-added headers (`Host`, `Cookie`, `Accept-Encoding`) are
  not visible at this layer.
- Redirects collapse into the final exchange in capture records.

## Benchmark

`cargo run --release --example bench [requests] [concurrency]` —
local keep-alive server spawned by the example, concurrent GETs.
Local numbers only; no external comparison claimed.
