# rapidon-capture

RAPIDON network capture: records HTTP exchanges and exports/imports
HAR 1.2. This is in-layer capture (fed by `rapidon-network`'s
`ExchangeObserver` hook, or by an engine adapter through
`record_with_meta`), **not** a MITM proxy.

## What it records

Per exchange: id, start time (unix ms), duration, request
method/URL/headers/body, response status/HTTP version/final
URL/headers/body/MIME type, resource type and timing split when the
producer measured them, and the error when a request fails.

Body storage is policy-driven per direction (`BodyPolicy`):
`Inherit` (the shared `max_body_bytes`, default 1 MiB), `Limit(n)`,
`Unlimited`, or `Drop` (metadata only, no bytes). Truncation and
dropping are flagged on the body (`truncated`/`dropped`,
`original_size` when known) and spelled out in HAR `comment`
fields; the caller of the network client still receives the full
body. The store keeps at most `max_entries` exchanges (default
10 000, oldest dropped) and optionally a total stored-body budget
(`max_total_stored_bytes`, oldest evicted, newest always kept).

Filters (`CaptureFilter`), applied at record time and/or
query/export time: include/exclude domains (exact host or
subdomain), include/exclude URL substrings, HTTP methods, exact
status codes, status classes (2xx/5xx/...), exclude status codes,
include/exclude resource types, and `only_errors`. Unknown resource
types never match an include list; failed exchanges never match a
status filter.

## What producers can actually supply (measured 2026-12-26)

- `rapidon-network` HTTP mode: full request/response including
  request body and HTTP version. No resource type, no timing split.
- Obscura passive callbacks (`on_request`/`on_response`):
  `RequestInfo { url, method, headers, resource_type }`,
  `Response { url, status, headers, body, redirected_from }`.
  **No request body, no HTTP version, no timing split** — not in
  the passive callbacks and not in interception
  (`InterceptedRequest` has no body field either; CDP
  `Fetch.requestPaused` likewise carries no `postData`). Request
  headers are only the extra/custom headers, not the full wire set
  (User-Agent/Accept/Sec-Fetch-* are added by the transport after
  the callback). For JS fetch/XHR, `on_response`'s
  `RequestInfo.headers` actually contains the *response* headers
  (engine quirk). Engine producers should pass
  `ExchangeMeta { resource_type, request_body_known: false, .. }`
  so HAR documents the absence instead of implying an empty body.

## Wiring

```rust
use std::sync::Arc;
use rapidon_capture::{client_with_capture, CaptureConfig, CaptureStore};
use rapidon_network::ClientConfig;

let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
let client = client_with_capture(ClientConfig::default(), store.clone())?;
// every HTTP-mode request through `client` is now captured
let har = store.export_har();
```

Other producers feed the same store via
`CaptureStore::record(ExchangeRecord)` or
`record_with_meta(record, ExchangeMeta)` (resource type, measured
timings, producer comment). A producer that actually observed what
initiated a request passes it via `record_with_initiator(record,
meta, Some(Initiator))`; it exports as the Chrome-style HAR
`_initiator` extension and imports back. The current engine
callbacks expose no initiator, so live capture leaves it absent —
it is never inferred from URL/headers/resource type.

## WebSocket events (model ready, no live engine feed yet)

`websocket` module: `WebSocketEvent::open / message_sent /
message_received / close` (connection id, timestamp, URL, optional
subprotocol/close code/reason/initiator, real payload) fed via
`CaptureStore::record_websocket_event`. Storage is bounded by
`max_websocket_events` (default 10 000), `websocket_payload_policy`
(default: inherit `max_body_bytes`) and an optional
`max_websocket_stored_bytes` budget; truncation keeps the original
size. `websocket_connections()` summarizes per connection (state
open/closed/unknown — unknown when no open/close was observed,
message/byte counts). `export_websocket_json()` /
`import_websocket_json()` round-trip losslessly
(`rapidon-websocket/1`); `export_json()` also carries the events.

HAR: connections appear as entries with `_resourceType:
"websocket"`, Chrome-style `_webSocketMessages` (type send/receive,
epoch-seconds `time`, opcode 1/2, `data` text or base64 with
`_encoding`, `_truncated`/`_originalSize` when cut) and a RAPIDON
`_webSocketConnection` object (id, open/close timestamps, close
code/reason, subprotocol) so `import_har` reconstructs the events
(Chrome entries without that object import too, with a synthesized
`har-ws-<n>` connection id and no invented open/close). The
handshake status/headers are not invented: response status is 0
with an explanatory comment.

**Live feed (round 5):** the engine's real WebSocket client
reports open/message/close through `on_websocket`, and
`rapidon-engine` records them into this model during live
sessions (see `src/websocket.rs`).

## HAR 1.2 export/import

`export_har()` / `export_har_filtered()` produce a HAR 1.2 document:
`log.version`, `creator`, `pages`, and `entries` with
`startedDateTime` (RFC 3339 UTC), `time`, request (method, URL,
httpVersion, cookies, headers, queryString, bodySize, postData with
form `params` for urlencoded bodies), response (status, statusText,
cookies from `Set-Cookie`, headers, content with size/mimeType/text,
redirectURL), `cache`, `timings`, and `_resourceType` when known.
Binary bodies are base64 with `encoding: "base64"`.

Honesty rules: unknown sizes are `-1` per spec (`bodySize`/
`content.size` are the original size when known, `-1` when the
body was truncated upstream and the original is unknown); an
unmeasured timing split exports as `-1` for every field with the
total in `time` (never a fabricated send/wait/receive split); an
unknown HTTP version exports as `""`, never invented as
`"HTTP/1.1"`; truncated/dropped bodies and producer blind spots
are documented in entry/`postData`/`content` `comment` fields.
Failed requests export with `status: 0` and the error as
`statusText`.

`export_har_to_writer(filter, writer)` streams the same document
entry by entry (compact JSON, no whole-log tree, no entry clones);
`export_har_to_file(path, filter)` streams straight to a buffered
file, so multi-megabyte captures export in bounded memory
(WebSocket extension entries are included in the unfiltered
export; HTTP filter criteria do not describe them).
`import_har(text)` reads HAR 1.2 back (ours or another tool's,
e.g. Chrome's `_resourceType`, base64 content, real timings);
`export_json()`/`import_json()` round-trip losslessly in a
`rapidon-capture/1` wrapper (bodies base64). Imports reassign
store-local ids and apply the store's body policies/capacity; the
recording filter is not applied to explicit imports.

Lazy/streaming consumption: `visit_entries(filter, f)` (no clones),
`entries_since(id)` for incremental polling, `drain_entries()` for
periodic draining, and `stats()` (totals, stored bytes,
truncated/dropped counts, by status class / resource type /
method).

## Limits (inherited from the producers)

- Recorded request headers are those the producer exposes;
  transport-added headers (`Host`, `Cookie`, `Accept-Encoding`,
  and in the engine also User-Agent/Accept/Sec-Fetch-*) are not
  recorded.
- Redirects collapse into the final exchange (network layer).
- Streaming sends (`send_streaming`) record metadata without the
  response body; normal `send()` with capture attached buffers the
  body so it can be recorded.

## Tests

Unit tests (filters, HAR honesty/import, body policies, budget,
streaming, stats, JSON round-trip) plus `tests/integration.rs`
against a local HTTP origin: real GET/POST capture, HAR structure,
body-limit truncation, domain/URL/status filtering, separate
request/response body policies, failed-request capture.
`cargo test -p rapidon-capture`: 27 unit + 6 integration + 1 doc
(round 4; includes WebSocket model/HAR round-trips, initiator,
large-capture budget + streaming-file export).
