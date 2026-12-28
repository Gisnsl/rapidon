//! RAPIDON network capture.
//!
//! Records HTTP exchanges (method, URL, headers, bodies with
//! configurable limits, timing, status, MIME type, resource type)
//! fed by `rapidon-network` through its `ExchangeObserver` hook — or
//! by any other producer through [`CaptureStore::record_with_meta`] —
//! applies domain/method/URL/status/resource-type filters, and
//! exports/imports HAR 1.2 plus a lossless JSON format.
//!
//! Wiring (HTTP mode):
//! ```no_run
//! use std::sync::Arc;
//! use rapidon_capture::{client_with_capture, CaptureConfig, CaptureStore};
//! use rapidon_network::ClientConfig;
//!
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
//! let client = client_with_capture(ClientConfig::default(), store.clone())?;
//! let resp = client.get("https://example.com/").send().await?;
//! let _ = resp.bytes().await?;
//! assert_eq!(store.len(), 1);
//! let har = store.export_har();
//! # Ok(())
//! # }
//! ```
//!
//! What each producer can actually supply (measured against the
//! vendored Obscura engine, 2026-12-26):
//! - `rapidon-network` (HTTP mode): full request/response incl.
//!   request body and HTTP version; no resource type, no timing
//!   split (total duration only).
//! - Obscura passive callbacks (`on_request`/`on_response`, round 5):
//!   `RequestInfo { url, method, headers, resource_type, body }`
//!   with the exact request body (`None` only where the producer
//!   genuinely does not know it) and
//!   `Response { url, status, headers, body, redirected_from }`.
//!   Interception (`InterceptedRequest`) likewise carries the exact
//!   body. Still no HTTP version or timing split. Request headers
//!   are the effective page/extra headers, not the full wire header
//!   set (User-Agent/Accept/Sec-Fetch-* are added later by the
//!   transport). Live WebSocket events arrive via `on_websocket`.
//!
//! Other honest limits: redirects collapse to the final exchange in
//! the network layer, and streaming sends record metadata without
//! the response body.

pub mod filter;
pub mod har;
pub mod queue;
pub mod websocket;

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rapidon_network::{
    ClientConfig, ExchangeObserver, ExchangeRecord, NetworkClient, Result as NetworkResult,
};
use serde::{Deserialize, Serialize};

pub use filter::CaptureFilter;
pub use queue::{
    BoundedQueue, ExchangeSummary, LazyBody, OverflowPolicy, PushError, QueueStats,
    QueuedCaptureSink, SinkMode, SinkStats,
};
pub use websocket::{
    summarize_connections, WebSocketConnection, WebSocketEvent, WebSocketEventKind,
    WebSocketMessageType,
};

/// Resource type of an exchange, mirroring the engine's
/// `ResourceType` (and CDP's `Network.ResourceType` names).
/// `None` on an exchange means the producer did not supply one —
/// it is never guessed from the URL or MIME type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResourceType {
    Document,
    Script,
    Stylesheet,
    Image,
    Font,
    Xhr,
    Fetch,
    WebSocket,
    Download,
    Other,
}

impl ResourceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceType::Document => "Document",
            ResourceType::Script => "Script",
            ResourceType::Stylesheet => "Stylesheet",
            ResourceType::Image => "Image",
            ResourceType::Font => "Font",
            ResourceType::Xhr => "Xhr",
            ResourceType::Fetch => "Fetch",
            ResourceType::WebSocket => "WebSocket",
            ResourceType::Download => "Download",
            ResourceType::Other => "Other",
        }
    }

    /// Parse case-insensitively; accepts the engine's Debug names
    /// (`"Document"`), CDP names (`"XHR"`) and HAR `_resourceType`
    /// names (`"xhr"`, `"document"`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "document" => Some(ResourceType::Document),
            "script" => Some(ResourceType::Script),
            "stylesheet" => Some(ResourceType::Stylesheet),
            "image" => Some(ResourceType::Image),
            "font" => Some(ResourceType::Font),
            "xhr" => Some(ResourceType::Xhr),
            "fetch" => Some(ResourceType::Fetch),
            "websocket" => Some(ResourceType::WebSocket),
            "download" => Some(ResourceType::Download),
            "other" => Some(ResourceType::Other),
            _ => None,
        }
    }
}

/// HAR timing split in milliseconds. Every field is optional:
/// `None` means "not measured" and exports as `-1` in HAR. Only
/// fill in splits that were actually measured.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receive: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
}

impl Timings {
    pub fn any_known(&self) -> bool {
        [
            self.blocked,
            self.dns,
            self.connect,
            self.ssl,
            self.send,
            self.wait,
            self.receive,
            self.total,
        ]
        .iter()
        .any(|v| v.is_some())
    }

    /// Drop negative/non-finite values (they would corrupt HAR).
    fn sanitized(mut self) -> Self {
        for v in [
            &mut self.blocked,
            &mut self.dns,
            &mut self.connect,
            &mut self.ssl,
            &mut self.send,
            &mut self.wait,
            &mut self.receive,
        ] {
            if let Some(x) = *v {
                if !x.is_finite() || x < 0.0 {
                    *v = None;
                }
            }
        }
        self
    }
}

/// One stack frame of an [`Initiator`], as supplied by the producer.
/// Every field is optional: only fill in what was really observed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StackFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

/// What initiated an exchange or WebSocket connection, when the
/// producer actually knows (CDP `Network.Initiator` shape: `type` is
/// e.g. `"parser"`, `"script"`, `"preload"`, `"other"`).
///
/// This is optional everywhere and is never inferred from the URL,
/// headers or resource type: the current engine callbacks do not
/// expose an initiator, so live RAPIDON capture leaves it `None` and
/// HAR simply has no `_initiator` field. Producers that do know pass
/// it via [`CaptureStore::record_with_initiator`] (HTTP) or
/// `WebSocketEvent::with_initiator`; it then exports as the
/// Chrome-style HAR `_initiator` extension and imports back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Initiator {
    /// Producer-supplied kind, e.g. `"script"` / `"parser"`.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<StackFrame>,
}

impl Initiator {
    pub fn script(url: impl Into<String>, line: Option<u32>) -> Self {
        Self {
            kind: Some("script".to_string()),
            url: Some(url.into()),
            line,
            ..Self::default()
        }
    }

    /// True when nothing at all was supplied; such an initiator is
    /// dropped at record time instead of exporting an empty object.
    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.url.is_none()
            && self.line.is_none()
            && self.column.is_none()
            && self.stack.is_empty()
    }
}

/// How much of a body to keep, per direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BodyPolicy {
    /// Use `CaptureConfig::max_body_bytes`.
    #[default]
    Inherit,
    /// Keep at most this many bytes (truncation is flagged and
    /// documented in HAR).
    Limit(usize),
    /// Keep the whole body regardless of `max_body_bytes`.
    Unlimited,
    /// Store no body bytes at all (metadata only). The exchange
    /// still records that a body existed and its size when known.
    Drop,
}

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    /// Max stored exchanges; oldest are dropped beyond this.
    /// Default: 10_000. `0` stores nothing.
    pub max_entries: usize,
    /// Truncate stored request/response bodies to this many bytes.
    /// Default: 1 MiB. `None` = store in full.
    pub max_body_bytes: Option<usize>,
    /// Request-body policy override. Default: inherit
    /// `max_body_bytes`.
    pub request_body_policy: BodyPolicy,
    /// Response-body policy override. Default: inherit
    /// `max_body_bytes`.
    pub response_body_policy: BodyPolicy,
    /// Budget for total stored body bytes across all exchanges.
    /// When exceeded, oldest exchanges are evicted (the newest
    /// exchange is always kept, even if it alone exceeds the
    /// budget). `None` = no budget. Default: `None`.
    pub max_total_stored_bytes: Option<usize>,
    /// Max stored WebSocket events; oldest are dropped beyond this.
    /// Default: 10_000. `0` stores no WebSocket events.
    pub max_websocket_events: usize,
    /// WebSocket message payload policy. Default: inherit
    /// `max_body_bytes`.
    pub websocket_payload_policy: BodyPolicy,
    /// Budget for total stored WebSocket payload bytes; oldest
    /// events are evicted beyond it (the newest event is always
    /// kept). `None` = no budget. Default: `None`.
    pub max_websocket_stored_bytes: Option<usize>,
    pub filter: CaptureFilter,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_body_bytes: Some(1024 * 1024),
            request_body_policy: BodyPolicy::Inherit,
            response_body_policy: BodyPolicy::Inherit,
            max_total_stored_bytes: None,
            max_websocket_events: 10_000,
            websocket_payload_policy: BodyPolicy::Inherit,
            max_websocket_stored_bytes: None,
            filter: CaptureFilter::default(),
        }
    }
}

impl CaptureConfig {
    fn resolve(&self, policy: BodyPolicy) -> ResolvedPolicy {
        match policy {
            BodyPolicy::Inherit => ResolvedPolicy::Limit(self.max_body_bytes),
            BodyPolicy::Limit(n) => ResolvedPolicy::Limit(Some(n)),
            BodyPolicy::Unlimited => ResolvedPolicy::Limit(None),
            BodyPolicy::Drop => ResolvedPolicy::Drop,
        }
    }
    fn request_policy(&self) -> ResolvedPolicy {
        self.resolve(self.request_body_policy)
    }
    fn response_policy(&self) -> ResolvedPolicy {
        self.resolve(self.response_body_policy)
    }
    fn websocket_policy(&self) -> ResolvedPolicy {
        self.resolve(self.websocket_payload_policy)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ResolvedPolicy {
    Limit(Option<usize>),
    Drop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NameValue {
    pub name: String,
    pub value: String,
}

mod base64_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&crate::har::base64_encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        crate::har::base64_decode(&text)
            .ok_or_else(|| serde::de::Error::custom("invalid base64 body bytes"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedBody {
    /// Stored bytes (possibly truncated to the configured limit).
    /// Serialized as base64 so JSON export/import is lossless.
    #[serde(default, with = "base64_bytes")]
    pub bytes: Vec<u8>,
    /// Size of the stored bytes.
    pub stored_size: usize,
    /// True when the stored bytes are not the whole body.
    #[serde(default)]
    pub truncated: bool,
    /// True when the body policy was `Drop`: no bytes stored.
    #[serde(default)]
    pub dropped: bool,
    /// Original body size when known. `None` when the body arrived
    /// already truncated from the producer.
    #[serde(default)]
    pub original_size: Option<usize>,
    pub mime_type: Option<String>,
}

impl CapturedBody {
    fn from_bytes(
        bytes: Vec<u8>,
        already_truncated: bool,
        mime_type: Option<String>,
        policy: ResolvedPolicy,
    ) -> Self {
        let original_size = if already_truncated {
            None
        } else {
            Some(bytes.len())
        };
        match policy {
            ResolvedPolicy::Drop => Self {
                bytes: Vec::new(),
                stored_size: 0,
                truncated: true,
                dropped: true,
                original_size,
                mime_type,
            },
            ResolvedPolicy::Limit(Some(max)) if bytes.len() > max => Self {
                stored_size: max,
                bytes: bytes[..max].to_vec(),
                truncated: true,
                dropped: false,
                original_size,
                mime_type,
            },
            ResolvedPolicy::Limit(_) => Self {
                stored_size: bytes.len(),
                bytes,
                truncated: already_truncated,
                dropped: false,
                original_size,
                mime_type,
            },
        }
    }

    /// Re-apply a policy to an already-captured body (HAR/JSON
    /// import into a store with its own limits).
    pub(crate) fn apply_policy(&mut self, policy: ResolvedPolicy) {
        match policy {
            ResolvedPolicy::Drop => {
                if self.original_size.is_none() && !self.truncated {
                    self.original_size = Some(self.bytes.len());
                }
                self.bytes = Vec::new();
                self.stored_size = 0;
                self.truncated = true;
                self.dropped = true;
            }
            ResolvedPolicy::Limit(Some(max)) if self.bytes.len() > max => {
                if self.original_size.is_none() && !self.truncated {
                    self.original_size = Some(self.bytes.len());
                }
                self.bytes.truncate(max);
                self.stored_size = max;
                self.truncated = true;
            }
            ResolvedPolicy::Limit(_) => {
                self.stored_size = self.bytes.len();
            }
        }
    }

    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<NameValue>,
    pub body: Option<CapturedBody>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedResponse {
    pub status: u16,
    /// e.g. `"HTTP/1.1"`; empty string means the producer did not
    /// expose a version (never invented).
    pub http_version: String,
    /// Final URL after redirects.
    pub url: String,
    pub headers: Vec<NameValue>,
    pub body: Option<CapturedBody>,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedExchange {
    pub id: u64,
    pub started_at_unix_ms: u64,
    pub duration_ms: f64,
    pub request: CapturedRequest,
    pub response: Option<CapturedResponse>,
    pub error: Option<String>,
    /// Producer-supplied resource type; `None` = unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<ResourceType>,
    /// Producer-measured timing split; `None` = not measured
    /// (HAR timings export as `-1`, total stays in `time`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<Timings>,
    /// Free-form producer note; exported as part of the HAR entry
    /// `comment`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Producer-supplied initiator; `None` = not supplied (never
    /// inferred). Exports as HAR `_initiator` when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator: Option<Initiator>,
}

/// Extra facts a producer may know beyond the network layer's
/// `ExchangeRecord`. Everything here is optional and must be real:
/// leave unknown fields at their defaults instead of guessing.
#[derive(Debug, Clone)]
pub struct ExchangeMeta {
    pub resource_type: Option<ResourceType>,
    pub timings: Option<Timings>,
    /// `false` when the producer cannot see request bodies at all
    /// (e.g. the engine's passive callbacks), so HAR documents the
    /// absence instead of implying an empty body. Default `true`.
    pub request_body_known: bool,
    pub comment: Option<String>,
}

impl Default for ExchangeMeta {
    fn default() -> Self {
        Self {
            resource_type: None,
            timings: None,
            request_body_known: true,
            comment: None,
        }
    }
}

impl ExchangeMeta {
    pub fn with_resource_type(mut self, rt: ResourceType) -> Self {
        self.resource_type = Some(rt);
        self
    }
    pub fn with_timings(mut self, timings: Timings) -> Self {
        self.timings = Some(timings);
        self
    }
}

/// Aggregate store statistics (cheap; computed under the lock).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureStats {
    pub total: usize,
    pub errors: usize,
    pub stored_body_bytes: usize,
    pub truncated_bodies: usize,
    pub dropped_bodies: usize,
    /// Key: `"2xx"`/`"3xx"`/... plus `"error"` for failed exchanges.
    pub by_status_class: BTreeMap<String, usize>,
    /// Key: resource-type name, `"unknown"` when not supplied.
    pub by_resource_type: BTreeMap<String, usize>,
    pub by_method: BTreeMap<String, usize>,
    /// Stored WebSocket events / distinct connections / message
    /// counts / stored payload bytes (see `websocket` module).
    #[serde(default)]
    pub websocket_events: usize,
    #[serde(default)]
    pub websocket_connections: usize,
    #[serde(default)]
    pub websocket_messages_sent: usize,
    #[serde(default)]
    pub websocket_messages_received: usize,
    #[serde(default)]
    pub websocket_stored_payload_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    InvalidHar(String),
    InvalidJson(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::InvalidHar(m) => write!(f, "invalid HAR document: {m}"),
            CaptureError::InvalidJson(m) => write!(f, "invalid capture JSON: {m}"),
        }
    }
}

impl std::error::Error for CaptureError {}

struct StoreInner {
    entries: Vec<CapturedExchange>,
    stored_body_bytes: usize,
    websocket_events: Vec<WebSocketEvent>,
    websocket_stored_bytes: usize,
}

fn exchange_body_bytes(e: &CapturedExchange) -> usize {
    let req = e.request.body.as_ref().map(|b| b.stored_size).unwrap_or(0);
    let resp = e
        .response
        .as_ref()
        .and_then(|r| r.body.as_ref())
        .map(|b| b.stored_size)
        .unwrap_or(0);
    req + resp
}

/// Thread-safe store of captured exchanges. Implements the network
/// layer's observer trait, so it can be attached directly as
/// `ClientConfig.observer`, or via [`client_with_capture`].
pub struct CaptureStore {
    config: CaptureConfig,
    inner: Mutex<StoreInner>,
    next_id: AtomicU64,
}

impl CaptureStore {
    pub fn new(config: CaptureConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(StoreInner {
                entries: Vec::new(),
                stored_body_bytes: 0,
                websocket_events: Vec::new(),
                websocket_stored_bytes: 0,
            }),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn config(&self) -> &CaptureConfig {
        &self.config
    }

    /// Record one exchange (used by the observer impl; also callable
    /// directly by other producers, e.g. an engine adapter).
    /// Returns the stored exchange id, or `None` if filtered out.
    pub fn record(&self, record: ExchangeRecord) -> Option<u64> {
        self.record_with_meta(record, ExchangeMeta::default())
    }

    /// Record one exchange with producer-supplied metadata
    /// (resource type, measured timing split, ...).
    pub fn record_with_meta(
        &self,
        record: ExchangeRecord,
        meta: ExchangeMeta,
    ) -> Option<u64> {
        self.record_with_initiator(record, meta, None)
    }

    /// Record one exchange with metadata and an initiator the
    /// producer actually observed. Separate from [`ExchangeMeta`] so
    /// existing producers keep compiling unchanged; pass `None` (or
    /// use [`Self::record_with_meta`]) when no initiator is known —
    /// it is never inferred.
    pub fn record_with_initiator(
        &self,
        record: ExchangeRecord,
        meta: ExchangeMeta,
        initiator: Option<Initiator>,
    ) -> Option<u64> {
        let status = record.response.as_ref().map(|r| r.status);
        let failed = record.response.is_none() || record.error.is_some();
        if !self.config.filter.matches_full(
            &record.request.method,
            &record.request.url,
            status,
            meta.resource_type,
            failed,
        ) {
            return None;
        }
        let req_mime = header_value(&record.request.headers, "content-type")
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());
        let mut comment = meta.comment.clone();
        if !meta.request_body_known && record.request.body.is_none() {
            let note = "RAPIDON: request body not exposed by the producer; absence does not mean the request had no body";
            comment = Some(match comment {
                Some(c) if !c.is_empty() => format!("{c}; {note}"),
                _ => note.to_string(),
            });
        }
        let exchange = CapturedExchange {
            id: self.next_id.fetch_add(1, Ordering::SeqCst),
            started_at_unix_ms: record.started_at_unix_ms,
            duration_ms: record.duration.as_secs_f64() * 1000.0,
            request: CapturedRequest {
                method: record.request.method,
                url: record.request.url,
                headers: to_name_values(record.request.headers),
                body: record.request.body.map(|b| {
                    CapturedBody::from_bytes(
                        b,
                        record.request.body_truncated,
                        req_mime,
                        self.config.request_policy(),
                    )
                }),
            },
            response: record.response.map(|r| CapturedResponse {
                status: r.status,
                http_version: r.http_version,
                url: r.url,
                headers: to_name_values(r.headers),
                body: r.body.map(|b| {
                    CapturedBody::from_bytes(
                        b,
                        r.body_truncated,
                        r.mime_type.clone(),
                        self.config.response_policy(),
                    )
                }),
                mime_type: r.mime_type,
            }),
            error: record.error,
            resource_type: meta.resource_type,
            timings: meta.timings.map(|t| t.sanitized()).filter(|t| t.any_known()),
            comment,
            initiator: initiator.filter(|i| !i.is_empty()),
        };
        Some(self.push(exchange))
    }

    /// Insert an exchange, evicting oldest entries beyond
    /// `max_entries` / `max_total_stored_bytes`. Returns its id.
    fn push(&self, exchange: CapturedExchange) -> u64 {
        let id = exchange.id;
        let mut inner = self.inner.lock().unwrap();
        inner.stored_body_bytes += exchange_body_bytes(&exchange);
        inner.entries.push(exchange);
        while inner.entries.len() > self.config.max_entries {
            let old = inner.entries.remove(0);
            inner.stored_body_bytes -= exchange_body_bytes(&old);
        }
        if let Some(budget) = self.config.max_total_stored_bytes {
            // Keep at least the newest entry even if it alone
            // exceeds the budget (documented soft bound).
            while inner.entries.len() > 1 && inner.stored_body_bytes > budget {
                let old = inner.entries.remove(0);
                inner.stored_body_bytes -= exchange_body_bytes(&old);
            }
        }
        id
    }

    pub fn entries(&self) -> Vec<CapturedExchange> {
        self.inner.lock().unwrap().entries.clone()
    }

    /// Entries with `id > after_id`, oldest first. For incremental
    /// consumers polling a live capture.
    pub fn entries_since(&self, after_id: u64) -> Vec<CapturedExchange> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|e| e.id > after_id)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().entries.len()
    }

    /// Metadata summaries of all stored exchanges, oldest first,
    /// without cloning any body bytes (lazy body loading: list
    /// first, fetch bodies on demand with [`Self::request_body_of`]
    /// / [`Self::response_body_of`]).
    pub fn summaries(&self) -> Vec<ExchangeSummary> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .map(summarize)
            .collect()
    }

    /// Summary of one exchange by id, without cloning its bodies.
    pub fn summary(&self, id: u64) -> Option<ExchangeSummary> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.id == id)
            .map(summarize)
    }

    /// Clone only the request body of one exchange (lazy load).
    pub fn request_body_of(&self, id: u64) -> Option<CapturedBody> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.id == id)
            .and_then(|e| e.request.body.clone())
    }

    /// Clone only the response body of one exchange (lazy load).
    pub fn response_body_of(&self, id: u64) -> Option<CapturedBody> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.id == id)
            .and_then(|e| e.response.as_ref().and_then(|r| r.body.clone()))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remove all stored exchanges and WebSocket events.
    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.entries.clear();
        inner.stored_body_bytes = 0;
        inner.websocket_events.clear();
        inner.websocket_stored_bytes = 0;
    }

    /// Remove and return all stored exchanges (streaming consumers
    /// that drain periodically instead of holding the whole log).
    pub fn drain_entries(&self) -> Vec<CapturedExchange> {
        let mut inner = self.inner.lock().unwrap();
        inner.stored_body_bytes = 0;
        std::mem::take(&mut inner.entries)
    }

    /// Entries matching an ad-hoc filter (in addition to the store's
    /// recording filter). Full criteria: domain/method/URL/status/
    /// resource-type/errors.
    pub fn query(&self, filter: &CaptureFilter) -> Vec<CapturedExchange> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|e| filter.matches_exchange(e))
            .cloned()
            .collect()
    }

    /// Visit matching entries in place without cloning them.
    /// The callback runs under the store lock: keep it cheap and do
    /// not call back into the store.
    pub fn visit_entries(
        &self,
        filter: Option<&CaptureFilter>,
        mut f: impl FnMut(&CapturedExchange),
    ) {
        let inner = self.inner.lock().unwrap();
        for e in &inner.entries {
            if filter.map(|fl| fl.matches_exchange(e)).unwrap_or(true) {
                f(e);
            }
        }
    }

    // -----------------------------------------------------------------
    // WebSocket events (model in `websocket` module; fed live by
    // the engine's real socket client since round 5)
    // -----------------------------------------------------------------

    /// Record one producer-observed WebSocket event. Assigns the
    /// store-local id and applies the payload policy / capacity /
    /// byte budget (oldest events evicted first; the newest is
    /// always kept). Returns the event id, or `None` when WebSocket
    /// storage is disabled (`max_websocket_events == 0`) or the
    /// connection id is empty.
    pub fn record_websocket_event(&self, mut event: WebSocketEvent) -> Option<u64> {
        if self.config.max_websocket_events == 0 || event.connection_id.trim().is_empty() {
            return None;
        }
        if let Some(payload) = &mut event.payload {
            payload.apply_policy(self.config.websocket_policy());
        }
        if let Some(i) = &event.initiator {
            if i.is_empty() {
                event.initiator = None;
            }
        }
        event.id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let id = event.id;
        let mut inner = self.inner.lock().unwrap();
        inner.websocket_stored_bytes += event
            .payload
            .as_ref()
            .map(|p| p.stored_size)
            .unwrap_or(0);
        inner.websocket_events.push(event);
        while inner.websocket_events.len() > self.config.max_websocket_events {
            let old = inner.websocket_events.remove(0);
            inner.websocket_stored_bytes -=
                old.payload.as_ref().map(|p| p.stored_size).unwrap_or(0);
        }
        if let Some(budget) = self.config.max_websocket_stored_bytes {
            while inner.websocket_events.len() > 1
                && inner.websocket_stored_bytes > budget
            {
                let old = inner.websocket_events.remove(0);
                inner.websocket_stored_bytes -=
                    old.payload.as_ref().map(|p| p.stored_size).unwrap_or(0);
            }
        }
        Some(id)
    }

    pub fn websocket_events(&self) -> Vec<WebSocketEvent> {
        self.inner.lock().unwrap().websocket_events.clone()
    }

    /// WebSocket events with `id > after_id`, oldest first.
    pub fn websocket_events_since(&self, after_id: u64) -> Vec<WebSocketEvent> {
        self.inner
            .lock()
            .unwrap()
            .websocket_events
            .iter()
            .filter(|e| e.id > after_id)
            .cloned()
            .collect()
    }

    pub fn websocket_len(&self) -> usize {
        self.inner.lock().unwrap().websocket_events.len()
    }

    /// Per-connection summaries derived from the stored events.
    pub fn websocket_connections(&self) -> Vec<WebSocketConnection> {
        let inner = self.inner.lock().unwrap();
        summarize_connections(&inner.websocket_events)
    }

    pub fn clear_websocket_events(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.websocket_events.clear();
        inner.websocket_stored_bytes = 0;
    }

    /// Remove and return all stored WebSocket events.
    pub fn drain_websocket_events(&self) -> Vec<WebSocketEvent> {
        let mut inner = self.inner.lock().unwrap();
        inner.websocket_stored_bytes = 0;
        std::mem::take(&mut inner.websocket_events)
    }

    /// Lossless JSON export of WebSocket events alone
    /// (`rapidon-websocket/1` wrapper; payloads base64).
    pub fn export_websocket_json(&self) -> String {
        let inner = self.inner.lock().unwrap();
        let doc = serde_json::json!({
            "format": "rapidon-websocket/1",
            "events": inner.websocket_events,
        });
        serde_json::to_string(&doc).unwrap_or_else(|_| "{}".to_string())
    }

    /// Streaming variant: writes the wrapper entry by entry without
    /// building a JSON tree for the whole event log. Returns events
    /// written.
    pub fn export_websocket_json_to_writer<W: Write>(
        &self,
        w: &mut W,
    ) -> std::io::Result<usize> {
        let inner = self.inner.lock().unwrap();
        w.write_all(b"{\"format\":\"rapidon-websocket/1\",\"events\":[")?;
        let mut count = 0usize;
        for e in &inner.websocket_events {
            if count > 0 {
                w.write_all(b",")?;
            }
            serde_json::to_writer(&mut *w, e).map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, e)
            })?;
            count += 1;
        }
        w.write_all(b"]}")?;
        w.flush()?;
        Ok(count)
    }

    /// Import events from [`Self::export_websocket_json`] output (the
    /// wrapper object or a bare events array). Store-local ids are
    /// reassigned and the store's payload policy/capacity/budget
    /// apply. Returns the number of events imported (before
    /// eviction).
    pub fn import_websocket_json(&self, text: &str) -> Result<usize, CaptureError> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| CaptureError::InvalidJson(e.to_string()))?;
        let events_value = if let Some(arr) = value.as_array() {
            serde_json::Value::Array(arr.clone())
        } else if value.get("format").and_then(|f| f.as_str()) == Some("rapidon-websocket/1") {
            value
                .get("events")
                .cloned()
                .ok_or_else(|| CaptureError::InvalidJson("missing events".into()))?
        } else {
            return Err(CaptureError::InvalidJson(
                "expected rapidon-websocket/1 wrapper or events array".into(),
            ));
        };
        let events: Vec<WebSocketEvent> = serde_json::from_value(events_value)
            .map_err(|e| CaptureError::InvalidJson(e.to_string()))?;
        Ok(self.import_websocket_events(events))
    }

    fn import_websocket_events(&self, events: Vec<WebSocketEvent>) -> usize {
        let count = events.len();
        for e in events {
            // record_websocket_event reassigns ids and re-applies
            // policy/capacity; an event it rejects (disabled store,
            // empty connection id) is skipped, not faked.
            let _ = self.record_websocket_event(e);
        }
        count
    }

    pub fn stats(&self) -> CaptureStats {
        let inner = self.inner.lock().unwrap();
        let mut stats = CaptureStats {
            total: inner.entries.len(),
            stored_body_bytes: inner.stored_body_bytes,
            ..CaptureStats::default()
        };
        for e in &inner.entries {
            *stats.by_method.entry(e.request.method.clone()).or_default() += 1;
            let rt = e
                .resource_type
                .map(|r| r.as_str().to_ascii_lowercase())
                .unwrap_or_else(|| "unknown".to_string());
            *stats.by_resource_type.entry(rt).or_default() += 1;
            match &e.response {
                Some(r) => {
                    *stats
                        .by_status_class
                        .entry(format!("{}xx", r.status / 100))
                        .or_default() += 1;
                }
                None => {
                    stats.errors += 1;
                    *stats.by_status_class.entry("error".to_string()).or_default() += 1;
                }
            }
            if e.error.is_some() && e.response.is_some() {
                stats.errors += 1;
            }
            for body in [
                e.request.body.as_ref(),
                e.response.as_ref().and_then(|r| r.body.as_ref()),
            ]
            .into_iter()
            .flatten()
            {
                if body.dropped {
                    stats.dropped_bodies += 1;
                } else if body.truncated {
                    stats.truncated_bodies += 1;
                }
            }
        }
        stats.websocket_events = inner.websocket_events.len();
        stats.websocket_stored_payload_bytes = inner.websocket_stored_bytes;
        let mut connections = std::collections::HashSet::new();
        for e in &inner.websocket_events {
            connections.insert(e.connection_id.as_str());
            match e.kind {
                websocket::WebSocketEventKind::MessageSent => {
                    stats.websocket_messages_sent += 1
                }
                websocket::WebSocketEventKind::MessageReceived => {
                    stats.websocket_messages_received += 1
                }
                _ => {}
            }
        }
        stats.websocket_connections = connections.len();
        stats
    }

    /// Export all stored exchanges as a HAR 1.2 JSON document.
    /// WebSocket connections (when any events are stored) appear as
    /// additional entries with the documented `_webSocketMessages`
    /// extension, merged in chronological order; with no WebSocket
    /// events the output is exactly the HTTP-only HAR.
    pub fn export_har(&self) -> String {
        let inner = self.inner.lock().unwrap();
        har::to_har_json_with_websockets(&inner.entries, &inner.websocket_events)
    }

    pub fn export_har_filtered(&self, filter: &CaptureFilter) -> String {
        har::to_har_json(&self.query(filter))
    }

    /// Streaming HAR export to any writer: no whole-log JSON tree,
    /// no entry clones. Returns entries written.
    pub fn export_har_to_writer<W: Write>(
        &self,
        filter: Option<&CaptureFilter>,
        w: &mut W,
    ) -> std::io::Result<usize> {
        let inner = self.inner.lock().unwrap();
        // WebSocket entries are included only in the unfiltered
        // export: the HTTP filter criteria do not describe them, and
        // silently dropping or keeping them under a filter would
        // misrepresent the result.
        if filter.is_none() && !inner.websocket_events.is_empty() {
            return har::write_har_json_with_websockets(
                &inner.entries,
                &inner.websocket_events,
                w,
            );
        }
        har::write_har_json(
            inner
                .entries
                .iter()
                .filter(|e| filter.map(|f| f.matches_exchange(e)).unwrap_or(true)),
            w,
        )
    }

    /// Streaming HAR export straight to a file (buffered writer,
    /// entry by entry): the whole log is never materialized as one
    /// JSON string/tree, so multi-megabyte captures export in
    /// bounded memory. Returns entries written (HTTP exchanges plus
    /// WebSocket connection entries in the unfiltered export).
    pub fn export_har_to_file(
        &self,
        path: impl AsRef<std::path::Path>,
        filter: Option<&CaptureFilter>,
    ) -> std::io::Result<usize> {
        let file = std::fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);
        let written = self.export_har_to_writer(filter, &mut writer)?;
        writer.flush()?;
        Ok(written)
    }

    /// Lossless JSON export (`rapidon-capture/1` wrapper; bodies
    /// base64). Round-trips through [`Self::import_json`].
    pub fn export_json(&self) -> String {
        let inner = self.inner.lock().unwrap();
        let doc = serde_json::json!({
            "format": "rapidon-capture/1",
            "entries": inner.entries,
            "websocket_events": inner.websocket_events,
        });
        serde_json::to_string(&doc).unwrap_or_else(|_| "{}".to_string())
    }

    /// Import exchanges from [`Self::export_json`] output (the
    /// wrapper object or a bare entries array). Store-local ids are
    /// reassigned; the store's body policies and capacity/budget
    /// apply; the recording filter does not (explicit import).
    /// Returns the number of entries imported (before eviction).
    pub fn import_json(&self, text: &str) -> Result<usize, CaptureError> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| CaptureError::InvalidJson(e.to_string()))?;
        let entries_value = if let Some(arr) = value.as_array() {
            serde_json::Value::Array(arr.clone())
        } else if value.get("format").and_then(|f| f.as_str()) == Some("rapidon-capture/1") {
            value
                .get("entries")
                .cloned()
                .ok_or_else(|| CaptureError::InvalidJson("missing entries".into()))?
        } else {
            return Err(CaptureError::InvalidJson(
                "expected rapidon-capture/1 wrapper or entries array".into(),
            ));
        };
        let entries: Vec<CapturedExchange> = serde_json::from_value(entries_value)
            .map_err(|e| CaptureError::InvalidJson(e.to_string()))?;
        let mut imported = self.import_entries(entries);
        // Optional since round 4; older documents simply have none.
        if let Some(ws) = value.get("websocket_events") {
            let events: Vec<WebSocketEvent> = serde_json::from_value(ws.clone())
                .map_err(|e| CaptureError::InvalidJson(e.to_string()))?;
            imported += self.import_websocket_events(events);
        }
        Ok(imported)
    }

    /// Import a HAR 1.2 document (ours or another tool's). Same
    /// id/policy/capacity rules as [`Self::import_json`].
    /// Returns the number of records imported: HTTP exchanges plus
    /// WebSocket events reconstructed from `_webSocketMessages`
    /// entries (such entries are not also imported as fake HTTP
    /// exchanges).
    pub fn import_har(&self, text: &str) -> Result<usize, CaptureError> {
        let (entries, ws_events) = har::from_har_json_full(text)?;
        Ok(self.import_entries(entries) + self.import_websocket_events(ws_events))
    }

    fn import_entries(&self, entries: Vec<CapturedExchange>) -> usize {
        let count = entries.len();
        for mut e in entries {
            e.id = self.next_id.fetch_add(1, Ordering::SeqCst);
            if let Some(b) = &mut e.request.body {
                b.apply_policy(self.config.request_policy());
            }
            if let Some(r) = &mut e.response {
                if let Some(b) = &mut r.body {
                    b.apply_policy(self.config.response_policy());
                }
            }
            if let Some(t) = e.timings.take() {
                e.timings = Some(t.sanitized()).filter(|t| t.any_known());
            }
            self.push(e);
        }
        count
    }
}

impl ExchangeObserver for CaptureStore {
    fn on_exchange(&self, record: ExchangeRecord) {
        let _ = self.record(record);
    }
}

/// Build a network client whose HTTP-mode requests are captured into
/// `store`. The network-layer capture limit is aligned with the
/// store's body limit so oversized bodies are not copied twice.
pub fn client_with_capture(
    mut config: ClientConfig,
    store: Arc<CaptureStore>,
) -> NetworkResult<NetworkClient> {
    if config.capture_body_limit.is_none() {
        config.capture_body_limit = store.config().max_body_bytes;
    }
    config.observer = Some(store as Arc<dyn ExchangeObserver>);
    NetworkClient::new(config)
}

fn summarize(e: &CapturedExchange) -> ExchangeSummary {
    ExchangeSummary {
        id: e.id,
        started_at_unix_ms: e.started_at_unix_ms,
        duration_ms: e.duration_ms,
        method: e.request.method.clone(),
        url: e.request.url.clone(),
        status: e.response.as_ref().map(|r| r.status),
        error: e.error.clone(),
        resource_type: e.resource_type,
        request_body_size: e
            .request
            .body
            .as_ref()
            .map(|b| b.original_size.unwrap_or(b.stored_size)),
        request_body_truncated: e
            .request
            .body
            .as_ref()
            .map(|b| b.truncated)
            .unwrap_or(false),
        response_body_size: e
            .response
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .map(|b| b.original_size.unwrap_or(b.stored_size)),
        response_body_truncated: e
            .response
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .map(|b| b.truncated)
            .unwrap_or(false),
        mime_type: e.response.as_ref().and_then(|r| r.mime_type.clone()),
    }
}

fn to_name_values(pairs: Vec<(String, String)>) -> Vec<NameValue> {
    pairs
        .into_iter()
        .map(|(name, value)| NameValue { name, value })
        .collect()
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rapidon_network::{RecordedRequest, RecordedResponse};
    use std::time::Duration;

    fn record(status: u16, req_body: Option<Vec<u8>>, resp_body: Vec<u8>) -> ExchangeRecord {
        ExchangeRecord {
            started_at_unix_ms: 1_700_000_000_000,
            duration: Duration::from_millis(12),
            request: RecordedRequest {
                method: "POST".into(),
                url: "https://example.com/api/items?x=1".into(),
                headers: vec![("content-type".into(), "application/json".into())],
                body: req_body,
                body_truncated: false,
            },
            response: Some(RecordedResponse {
                status,
                http_version: "HTTP/1.1".into(),
                url: "https://example.com/api/items?x=1".into(),
                headers: vec![("content-type".into(), "application/json".into())],
                body: Some(resp_body),
                body_truncated: false,
                mime_type: Some("application/json".into()),
            }),
            error: None,
        }
    }

    #[test]
    fn resource_type_parse() {
        assert_eq!(ResourceType::parse("Document"), Some(ResourceType::Document));
        assert_eq!(ResourceType::parse("XHR"), Some(ResourceType::Xhr));
        assert_eq!(ResourceType::parse("xhr"), Some(ResourceType::Xhr));
        assert_eq!(ResourceType::parse("websocket"),
                   Some(ResourceType::WebSocket));
    }

    #[test]
    fn status_and_resource_filters_at_record_time() {
        let mut config = CaptureConfig::default();
        config.filter = CaptureFilter::new()
            .status_class(2)
            .resource_type(ResourceType::Fetch);
        let store = CaptureStore::new(config);
        // No resource type supplied -> include list cannot match.
        assert!(store.record(record(200, None, b"{}".to_vec())).is_none());
        let meta = ExchangeMeta::default().with_resource_type(ResourceType::Fetch);
        assert!(store
            .record_with_meta(record(201, None, b"{}".to_vec()), meta.clone())
            .is_some());
        // 5xx filtered out by status class.
        assert!(store
            .record_with_meta(record(500, None, b"err".to_vec()), meta)
            .is_none());
        assert_eq!(store.len(), 1);
        assert_eq!(store.entries()[0].resource_type, Some(ResourceType::Fetch));
    }

    #[test]
    fn separate_body_policies_and_original_size() {
        let config = CaptureConfig {
            max_body_bytes: Some(1000),
            request_body_policy: BodyPolicy::Drop,
            response_body_policy: BodyPolicy::Limit(4),
            ..CaptureConfig::default()
        };
        let store = CaptureStore::new(config);
        store
            .record(record(200, Some(b"{\"a\":1}".to_vec()), b"0123456789".to_vec()))
            .unwrap();
        let e = &store.entries()[0];
        let req = e.request.body.as_ref().unwrap();
        assert!(req.dropped && req.truncated);
        assert_eq!(req.stored_size, 0);
        assert_eq!(req.original_size, Some(7));
        let resp = e.response.as_ref().unwrap().body.as_ref().unwrap();
        assert_eq!(resp.stored_size, 4);
        assert!(resp.truncated && !resp.dropped);
        assert_eq!(resp.original_size, Some(10));

        // HAR documents both, with original sizes in bodySize.
        let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        let entry = &har["log"]["entries"][0];
        assert_eq!(entry["request"]["bodySize"], 7);
        assert_eq!(entry["response"]["bodySize"], 10);
        assert_eq!(entry["response"]["content"]["size"], 10);
        let comment = entry["comment"].as_str().unwrap();
        assert!(comment.contains("request body not stored"), "{comment}");
        assert!(comment.contains("response body truncated to 4 of 10"), "{comment}");
        assert!(entry["request"]["postData"]["comment"]
            .as_str()
            .unwrap()
            .contains("not stored"));
    }

    #[test]
    fn har_honest_unknowns() {
        // Engine-style record: no request body known, no HTTP
        // version, no timing split, resource type known.
        let mut rec = record(200, None, b"<html></html>".to_vec());
        rec.request.method = "GET".into();
        rec.response.as_mut().unwrap().http_version = String::new();
        let store = CaptureStore::new(CaptureConfig::default());
        let meta = ExchangeMeta {
            resource_type: Some(ResourceType::Document),
            request_body_known: false,
            ..ExchangeMeta::default()
        };
        store.record_with_meta(rec, meta).unwrap();
        let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        let e = &har["log"]["entries"][0];
        assert_eq!(e["request"]["httpVersion"], "");
        assert_eq!(e["response"]["httpVersion"], "");
        assert_eq!(e["_resourceType"], "document");
        for k in ["blocked", "dns", "connect", "ssl", "send", "wait", "receive"] {
            assert_eq!(e["timings"][k], -1.0, "timings.{k}");
        }
        assert_eq!(e["time"], 12.0);
        let comment = e["comment"].as_str().unwrap();
        assert!(comment.contains("request body not exposed"), "{comment}");
        assert!(comment.contains("HTTP version not exposed"), "{comment}");
        assert!(comment.contains("timing split not measured"), "{comment}");
        assert!(e["request"].get("postData").is_none());
    }

    #[test]
    fn har_real_timings_when_measured() {
        let store = CaptureStore::new(CaptureConfig::default());
        let meta = ExchangeMeta::default().with_timings(Timings {
            dns: Some(1.5),
            connect: Some(2.5),
            send: Some(0.5),
            wait: Some(6.0),
            receive: Some(1.5),
            ..Timings::default()
        });
        store
            .record_with_meta(record(200, None, b"{}".to_vec()), meta)
            .unwrap();
        let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        let t = &har["log"]["entries"][0]["timings"];
        assert_eq!(t["dns"], 1.5);
        assert_eq!(t["wait"], 6.0);
        assert_eq!(t["blocked"], -1.0);
        assert_eq!(t["ssl"], -1.0);
    }

    #[test]
    fn json_export_import_roundtrip_binary() {
        let store = CaptureStore::new(CaptureConfig::default());
        store
            .record(record(
                200,
                Some(vec![0u8, 159, 146, 150]),
                vec![255u8, 0, 1, 2, 3],
            ))
            .unwrap();
        let json = store.export_json();
        let store2 = CaptureStore::new(CaptureConfig::default());
        assert_eq!(store2.import_json(&json).unwrap(), 1);
        let e = &store2.entries()[0];
        assert_eq!(e.request.body.as_ref().unwrap().bytes, vec![0, 159, 146, 150]);
        assert_eq!(
            e.response.as_ref().unwrap().body.as_ref().unwrap().bytes,
            vec![255, 0, 1, 2, 3]
        );
        assert!(store2.import_json("{}").is_err());
        assert!(store2.import_json("not json").is_err());
    }

    #[test]
    fn har_import_chrome_style() {
        let har = r#"{"log":{"version":"1.2","creator":{"name":"WebInspector","version":"537.36"},
        "pages":[],"entries":[{
          "startedDateTime":"2023-11-14T22:13:20.123Z","time":42.5,
          "_resourceType":"xhr",
          "request":{"method":"POST","url":"https://example.com/api?x=1","httpVersion":"HTTP/2.0",
            "cookies":[],"headers":[{"name":"content-type","value":"application/json"}],
            "queryString":[{"name":"x","value":"1"}],"headersSize":100,"bodySize":7,
            "postData":{"mimeType":"application/json","text":"{\"a\":1}"}},
          "response":{"status":201,"statusText":"Created","httpVersion":"HTTP/2.0","cookies":[],
            "headers":[{"name":"content-type","value":"application/json"}],
            "content":{"size":2,"mimeType":"application/json","text":"e30=","encoding":"base64"},
            "redirectURL":"","headersSize":90,"bodySize":2},
          "cache":{},"timings":{"blocked":1,"dns":2,"connect":3,"ssl":4,"send":0.5,"wait":30,"receive":2}
        }]}}"#;
        let store = CaptureStore::new(CaptureConfig::default());
        assert_eq!(store.import_har(har).unwrap(), 1);
        let e = &store.entries()[0];
        assert_eq!(e.started_at_unix_ms, 1_700_000_000_123);
        assert_eq!(e.duration_ms, 42.5);
        assert_eq!(e.resource_type, Some(ResourceType::Xhr));
        assert_eq!(e.request.body.as_ref().unwrap().text_lossy(), "{\"a\":1}");
        let r = e.response.as_ref().unwrap();
        assert_eq!(r.status, 201);
        assert_eq!(r.http_version, "HTTP/2.0");
        assert_eq!(r.body.as_ref().unwrap().text_lossy(), "{}");
        let t = e.timings.as_ref().unwrap();
        assert_eq!(t.wait, Some(30.0));
        assert_eq!(t.ssl, Some(4.0));
        // Re-export keeps the facts.
        let out: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        assert_eq!(out["log"]["entries"][0]["timings"]["wait"], 30.0);
        assert_eq!(out["log"]["entries"][0]["_resourceType"], "xhr");
        assert!(store.import_har("{}").is_err());
    }

    #[test]
    fn streaming_writer_and_visit_and_stats() {
        let store = CaptureStore::new(CaptureConfig::default());
        for status in [200u16, 404, 500] {
            store.record(record(status, None, b"body".to_vec())).unwrap();
        }
        let mut buf: Vec<u8> = Vec::new();
        let n = store.export_har_to_writer(None, &mut buf).unwrap();
        assert_eq!(n, 3);
        let har: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 3);

        let f = CaptureFilter::new().status_class(5);
        let mut seen = Vec::new();
        store.visit_entries(Some(&f), |e| {
            seen.push(e.response.as_ref().unwrap().status)
        });
        assert_eq!(seen, vec![500]);

        let stats = store.stats();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.errors, 0);
        assert_eq!(stats.stored_body_bytes, 12);
        assert_eq!(stats.by_status_class["2xx"], 1);
        assert_eq!(stats.by_status_class["5xx"], 1);
        assert_eq!(stats.by_resource_type["unknown"], 3);
        assert_eq!(stats.by_method["POST"], 3);
    }

    #[test]
    fn total_bytes_budget_evicts_oldest() {
        let config = CaptureConfig {
            max_total_stored_bytes: Some(10),
            ..CaptureConfig::default()
        };
        let store = CaptureStore::new(config);
        for _ in 0..3 {
            store.record(record(200, None, b"123456".to_vec())).unwrap();
        }
        // 6+6 > 10, so only the newest survives each insert.
        assert_eq!(store.len(), 1);
        assert_eq!(store.stats().stored_body_bytes, 6);
        // A single entry bigger than the budget is kept (soft bound).
        store.record(record(200, None, vec![b'x'; 50])).unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(store.stats().stored_body_bytes, 50);
    }

    #[test]
    fn entries_since_and_drain() {
        let store = CaptureStore::new(CaptureConfig::default());
        let id1 = store.record(record(200, None, b"a".to_vec())).unwrap();
        store.record(record(200, None, b"b".to_vec())).unwrap();
        assert_eq!(store.entries_since(id1).len(), 1);
        assert_eq!(store.drain_entries().len(), 2);
        assert!(store.is_empty());
        assert_eq!(store.stats().stored_body_bytes, 0);
    }

    #[test]
    fn websocket_record_policy_capacity_and_budget() {
        use crate::websocket::{WebSocketEvent, WebSocketMessageType};
        let config = CaptureConfig {
            max_websocket_events: 3,
            websocket_payload_policy: BodyPolicy::Limit(4),
            ..CaptureConfig::default()
        };
        let store = CaptureStore::new(config);
        store
            .record_websocket_event(WebSocketEvent::open(
                "c1",
                1_000,
                "wss://example.com/socket",
            ))
            .unwrap();
        store
            .record_websocket_event(WebSocketEvent::message_sent(
                "c1",
                1_100,
                WebSocketMessageType::Text,
                b"0123456789".to_vec(),
            ))
            .unwrap();
        let ev = &store.websocket_events()[1];
        let payload = ev.payload.as_ref().unwrap();
        assert_eq!(payload.stored_size, 4);
        assert!(payload.truncated);
        assert_eq!(payload.original_size, Some(10));
        assert_eq!(ev.payload_size(), Some(10));

        // Capacity evicts oldest; empty connection id is rejected.
        for i in 0..3 {
            store
                .record_websocket_event(WebSocketEvent::message_received(
                    "c1",
                    1_200 + i,
                    WebSocketMessageType::Text,
                    b"hi".to_vec(),
                ))
                .unwrap();
        }
        assert_eq!(store.websocket_len(), 3);
        assert!(store
            .record_websocket_event(WebSocketEvent::open(" ", 0, "wss://x.test/"))
            .is_none());
        let stats = store.stats();
        assert_eq!(stats.websocket_events, 3);
        assert_eq!(stats.websocket_connections, 1);
        assert_eq!(stats.websocket_messages_received, 3);

        // Byte budget evicts oldest, newest always kept.
        let config = CaptureConfig {
            max_websocket_stored_bytes: Some(10),
            websocket_payload_policy: BodyPolicy::Unlimited,
            ..CaptureConfig::default()
        };
        let store = CaptureStore::new(config);
        for _ in 0..3 {
            store
                .record_websocket_event(WebSocketEvent::message_received(
                    "c1",
                    1_000,
                    WebSocketMessageType::Binary,
                    vec![7u8; 6],
                ))
                .unwrap();
        }
        assert_eq!(store.websocket_len(), 1);
        assert_eq!(store.stats().websocket_stored_payload_bytes, 6);

        // Disabled storage stores nothing.
        let config = CaptureConfig {
            max_websocket_events: 0,
            ..CaptureConfig::default()
        };
        let store = CaptureStore::new(config);
        assert!(store
            .record_websocket_event(WebSocketEvent::open("c1", 0, "wss://x.test/"))
            .is_none());
        assert_eq!(store.websocket_len(), 0);
    }

    #[test]
    fn websocket_har_export_import_roundtrip() {
        use crate::websocket::{WebSocketEvent, WebSocketMessageType};
        let store = CaptureStore::new(CaptureConfig::default());
        // HTTP entry after the socket opens: merged chronologically.
        let mut rec = record(200, None, b"{}".to_vec());
        rec.started_at_unix_ms = 1_700_000_001_500;
        store.record(rec).unwrap();
        store
            .record_websocket_event(
                WebSocketEvent::open("ws-1", 1_700_000_001_000, "wss://example.com/socket")
                    .with_protocol("chat")
                    .with_initiator(Initiator::script("https://example.com/app.js", Some(42))),
            )
            .unwrap();
        store
            .record_websocket_event(WebSocketEvent::message_sent(
                "ws-1",
                1_700_000_001_100,
                WebSocketMessageType::Text,
                b"hello".to_vec(),
            ))
            .unwrap();
        store
            .record_websocket_event(WebSocketEvent::message_received(
                "ws-1",
                1_700_000_001_200,
                WebSocketMessageType::Binary,
                vec![0u8, 159, 146, 150],
            ))
            .unwrap();
        store
            .record_websocket_event(WebSocketEvent::close(
                "ws-1",
                1_700_000_002_000,
                Some(1000),
                Some("done".into()),
            ))
            .unwrap();

        let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        let entries = har["log"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        let ws = &entries[0]; // opened before the HTTP entry started
        assert_eq!(ws["_resourceType"], "websocket");
        assert_eq!(ws["request"]["url"], "wss://example.com/socket");
        // Handshake not supplied: status 0, documented, never faked 101.
        assert_eq!(ws["response"]["status"], 0);
        assert!(ws["comment"].as_str().unwrap().contains("not supplied"));
        assert_eq!(ws["_initiator"]["type"], "script");
        assert_eq!(ws["_initiator"]["lineNumber"], 42);
        let msgs = ws["_webSocketMessages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["type"], "send");
        assert_eq!(msgs[0]["opcode"], 1);
        assert_eq!(msgs[0]["data"], "hello");
        assert_eq!(msgs[1]["type"], "receive");
        assert_eq!(msgs[1]["opcode"], 2);
        assert_eq!(msgs[1]["_encoding"], "base64");
        assert_eq!(ws["_webSocketConnection"]["closeCode"], 1000);
        assert_eq!(ws["_webSocketConnection"]["protocol"], "chat");
        assert_eq!(entries[1]["response"]["status"], 200);

        // Import reconstructs events; the ws entry is not also an
        // HTTP exchange.
        let store2 = CaptureStore::new(CaptureConfig::default());
        assert_eq!(store2.import_har(&store.export_har()).unwrap(), 1 + 4);
        assert_eq!(store2.len(), 1);
        assert_eq!(store2.websocket_len(), 4);
        let conns = store2.websocket_connections();
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0].state, "closed");
        assert_eq!(conns[0].bytes_sent, 5);
        assert_eq!(conns[0].bytes_received, 4);
        assert_eq!(conns[0].close_reason.as_deref(), Some("done"));
        let binary = store2
            .websocket_events()
            .into_iter()
            .find(|e| e.kind == crate::websocket::WebSocketEventKind::MessageReceived)
            .unwrap();
        assert_eq!(binary.payload.unwrap().bytes, vec![0, 159, 146, 150]);
    }

    #[test]
    fn websocket_chrome_style_har_import_and_json_roundtrip() {
        use crate::websocket::{WebSocketEvent, WebSocketMessageType};
        // Chrome-style entry: no _webSocketConnection object.
        let har = r#"{"log":{"version":"1.2","creator":{"name":"WebInspector","version":"1"},
        "pages":[],"entries":[{
          "startedDateTime":"2023-11-14T22:13:20.000Z","time":1000,
          "_resourceType":"websocket",
          "request":{"method":"GET","url":"wss://example.com/s","httpVersion":"HTTP/1.1",
            "cookies":[],"headers":[],"queryString":[],"headersSize":-1,"bodySize":0},
          "response":{"status":101,"statusText":"Switching Protocols","httpVersion":"HTTP/1.1",
            "cookies":[],"headers":[],"content":{"size":0,"mimeType":"x","text":""},
            "redirectURL":"","headersSize":-1,"bodySize":0},
          "cache":{},"timings":{"blocked":-1,"dns":-1,"connect":-1,"ssl":-1,"send":-1,"wait":-1,"receive":-1},
          "_webSocketMessages":[
            {"type":"send","time":1700000000.5,"opcode":1,"data":"ping"},
            {"type":"receive","time":1700000000.75,"opcode":1,"data":"pong"}]
        }]}}"#;
        let store = CaptureStore::new(CaptureConfig::default());
        assert_eq!(store.import_har(har).unwrap(), 2);
        assert_eq!(store.len(), 0);
        let conns = store.websocket_connections();
        assert_eq!(conns[0].connection_id, "har-ws-1");
        // Open/close were not in the document: not invented.
        assert_eq!(conns[0].state, "unknown");
        assert_eq!(conns[0].messages_sent, 1);
        assert_eq!(conns[0].bytes_received, 4);

        // Lossless JSON round-trip (standalone + inside export_json).
        let store = CaptureStore::new(CaptureConfig::default());
        store
            .record_websocket_event(WebSocketEvent::message_received(
                "c9",
                5_000,
                WebSocketMessageType::Binary,
                vec![255u8, 0, 1],
            ))
            .unwrap();
        let store2 = CaptureStore::new(CaptureConfig::default());
        assert_eq!(store2.import_websocket_json(&store.export_websocket_json()).unwrap(), 1);
        assert_eq!(
            store2.websocket_events()[0].payload.as_ref().unwrap().bytes,
            vec![255, 0, 1]
        );
        let store3 = CaptureStore::new(CaptureConfig::default());
        store3.import_json(&store.export_json()).unwrap();
        assert_eq!(store3.websocket_len(), 1);
        // Streaming JSON writer produces the same document shape.
        let mut buf: Vec<u8> = Vec::new();
        assert_eq!(store.export_websocket_json_to_writer(&mut buf).unwrap(), 1);
        let doc: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(doc["format"], "rapidon-websocket/1");
    }

    #[test]
    fn initiator_har_roundtrip_and_absence() {
        let store = CaptureStore::new(CaptureConfig::default());
        // No initiator supplied: no _initiator field at all.
        store.record(record(200, None, b"{}".to_vec())).unwrap();
        // Empty initiator is dropped, not exported as {}.
        store
            .record_with_initiator(
                record(200, None, b"{}".to_vec()),
                ExchangeMeta::default(),
                Some(Initiator::default()),
            )
            .unwrap();
        let initiator = Initiator {
            kind: Some("script".into()),
            url: Some("https://example.com/app.js".into()),
            line: Some(10),
            column: Some(3),
            stack: vec![StackFrame {
                function_name: Some("loadItems".into()),
                url: Some("https://example.com/app.js".into()),
                line: Some(10),
                column: Some(3),
            }],
        };
        store
            .record_with_initiator(
                record(200, None, b"{}".to_vec()),
                ExchangeMeta::default(),
                Some(initiator),
            )
            .unwrap();
        let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        let entries = har["log"]["entries"].as_array().unwrap();
        assert!(entries[0].get("_initiator").is_none());
        assert!(entries[1].get("_initiator").is_none());
        assert_eq!(entries[2]["_initiator"]["type"], "script");
        assert_eq!(
            entries[2]["_initiator"]["stack"]["callFrames"][0]["functionName"],
            "loadItems"
        );
        let store2 = CaptureStore::new(CaptureConfig::default());
        store2.import_har(&store.export_har()).unwrap();
        let imported = store2.entries()[2].initiator.clone().unwrap();
        assert_eq!(imported.kind.as_deref(), Some("script"));
        assert_eq!(imported.stack[0].function_name.as_deref(), Some("loadItems"));
        assert!(store2.entries()[0].initiator.is_none());
    }

    #[test]
    fn large_capture_budget_and_streaming_file_export() {
        // 400 exchanges x 16 KiB response bodies = 6.4 MiB offered;
        // a 1 MiB total budget must bound what is stored.
        let config = CaptureConfig {
            max_body_bytes: Some(64 * 1024),
            max_total_stored_bytes: Some(1024 * 1024),
            ..CaptureConfig::default()
        };
        let store = CaptureStore::new(config);
        for _ in 0..400 {
            store
                .record(record(200, None, vec![b'x'; 16 * 1024]))
                .unwrap();
        }
        let stats = store.stats();
        assert!(stats.stored_body_bytes <= 1024 * 1024, "{stats:?}");
        assert_eq!(stats.total, 64); // 64 x 16 KiB = exactly 1 MiB

        // Streaming export to a discarding sink: many small writes,
        // never one whole-document buffer.
        struct CountingSink {
            bytes: usize,
            writes: usize,
            max_write: usize,
        }
        impl std::io::Write for CountingSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.bytes += buf.len();
                self.writes += 1;
                self.max_write = self.max_write.max(buf.len());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut sink = CountingSink { bytes: 0, writes: 0, max_write: 0 };
        let written = store.export_har_to_writer(None, &mut sink).unwrap();
        assert_eq!(written, 64);
        assert!(sink.bytes > 1024 * 1024, "har bytes {}", sink.bytes);
        assert!(sink.writes > 64, "writes {}", sink.writes);
        assert!(
            sink.max_write < sink.bytes / 4,
            "largest single write {} of {} total",
            sink.max_write,
            sink.bytes
        );

        // Streaming export to a real file parses back with all entries.
        let path = std::env::temp_dir().join(format!(
            "rapidon-capture-large-{}.har",
            std::process::id()
        ));
        let written = store.export_har_to_file(&path, None).unwrap();
        assert_eq!(written, 64);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let har: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 64);
        let store2 = CaptureStore::new(CaptureConfig::default());
        assert_eq!(store2.import_har(&text).unwrap(), 64);
    }

    #[test]
    fn form_post_data_params() {
        let mut rec = record(200, Some(b"name=ahmed+al&x=%D8%B3".to_vec()), b"ok".to_vec());
        rec.request.headers = vec![(
            "content-type".into(),
            "application/x-www-form-urlencoded".into(),
        )];
        let store = CaptureStore::new(CaptureConfig::default());
        store.record(rec).unwrap();
        let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
        let params = &har["log"]["entries"][0]["request"]["postData"]["params"];
        assert_eq!(params[0]["name"], "name");
        assert_eq!(params[0]["value"], "ahmed al");
        assert_eq!(params[1]["name"], "x");
    }
}
