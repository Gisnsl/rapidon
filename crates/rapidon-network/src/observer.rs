//! Capture hook: the network layer reports every completed (or failed)
//! exchange to an optional [`ExchangeObserver`]. `rapidon-capture`
//! implements this trait to build its store and HAR export; the network
//! crate itself has no dependency on the capture crate.
//!
//! Honest limits of what is recorded:
//! - Request headers are the headers set through this API (plus the
//!   `Content-Type` we set for JSON bodies). Headers added automatically
//!   by the transport (`Host`, `Accept-Encoding`, `Cookie`, ...) are not
//!   visible at this layer and are therefore not recorded.
//! - Redirects are followed inside the transport; only the final
//!   exchange is reported, with the final URL.
//! - When an observer is attached, `send()` buffers the response body in
//!   memory so it can be recorded (the record copy is truncated to the
//!   configured capture limit; the caller still receives the full body).
//!   `send_streaming()` never buffers and reports metadata only
//!   (`response.body == None`).

use std::time::Duration;

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub body_truncated: bool,
}

#[derive(Debug, Clone)]
pub struct RecordedResponse {
    pub status: u16,
    /// e.g. "HTTP/1.1" or "HTTP/2.0"
    pub http_version: String,
    /// Final URL after redirects.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub body_truncated: bool,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExchangeRecord {
    /// Unix epoch milliseconds when the request started.
    pub started_at_unix_ms: u64,
    pub duration: Duration,
    pub request: RecordedRequest,
    /// `None` when the request failed before a response was received.
    pub response: Option<RecordedResponse>,
    /// Error description when the exchange failed.
    pub error: Option<String>,
}

/// Receives one record per exchange. Implementations must be cheap and
/// non-blocking; they are called on the request task.
pub trait ExchangeObserver: Send + Sync {
    fn on_exchange(&self, record: ExchangeRecord);
}

/// Blanket implementation so a plain closure can be used as an observer.
impl<F> ExchangeObserver for F
where
    F: Fn(ExchangeRecord) + Send + Sync,
{
    fn on_exchange(&self, record: ExchangeRecord) {
        self(record)
    }
}

pub(crate) fn truncate_body(body: &[u8], limit: Option<usize>) -> (Vec<u8>, bool) {
    match limit {
        Some(max) if body.len() > max => (body[..max].to_vec(), true),
        _ => (body.to_vec(), false),
    }
}
