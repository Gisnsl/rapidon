//! WebSocket capture model (round 4).
//!
//! A producer that can actually observe WebSocket traffic feeds
//! [`WebSocketEvent`]s into [`crate::CaptureStore::record_websocket_event`]:
//! connection open, message sent, message received, close — each with a
//! producer-supplied timestamp and, for messages, the real payload
//! (stored under the store's WebSocket payload policy; truncation and
//! the original size are recorded, never hidden).
//!
//! **Live feed (round 5, 2026-12-26):** the engine's real
//! WebSocket client reports open/message/close through the page's
//! `on_websocket` callback and `rapidon-engine` records them here,
//! so live sessions populate this model with observed events. The
//! storage limits, JSON export/import and HAR extension export
//! (`_webSocketMessages` / `_webSocketConnection`, see [`crate::har`])
//! apply as documented. A producer must never synthesize events
//! (e.g. from JS injection presented as network capture).

use serde::{Deserialize, Serialize};

use crate::{CapturedBody, Initiator};

/// Kind of a WebSocket event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketEventKind {
    Open,
    MessageSent,
    MessageReceived,
    Close,
}

impl WebSocketEventKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            WebSocketEventKind::Open => "open",
            WebSocketEventKind::MessageSent => "message_sent",
            WebSocketEventKind::MessageReceived => "message_received",
            WebSocketEventKind::Close => "close",
        }
    }
}

/// Payload kind of a WebSocket message (RFC 6455 data frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSocketMessageType {
    Text,
    Binary,
}

impl WebSocketMessageType {
    /// RFC 6455 opcode: 1 = text, 2 = binary.
    pub fn opcode(&self) -> u8 {
        match self {
            WebSocketMessageType::Text => 1,
            WebSocketMessageType::Binary => 2,
        }
    }

    pub fn from_opcode(opcode: u64) -> Option<Self> {
        match opcode {
            1 => Some(WebSocketMessageType::Text),
            2 => Some(WebSocketMessageType::Binary),
            _ => None,
        }
    }
}

/// One observed WebSocket event.
///
/// Construct with [`WebSocketEvent::open`],
/// [`WebSocketEvent::message_sent`], [`WebSocketEvent::message_received`]
/// or [`WebSocketEvent::close`], then hand it to the store, which
/// assigns `id` and applies the payload policy. Optional fields stay
/// `None` when the producer does not know them — they are never
/// guessed (no invented subprotocol, close code or initiator).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSocketEvent {
    /// Store-local sequence id; `0` until recorded.
    #[serde(default)]
    pub id: u64,
    /// Producer-supplied connection identity (e.g. an engine request
    /// id). Events of one connection share it. Must be non-empty.
    pub connection_id: String,
    pub kind: WebSocketEventKind,
    /// When the producer observed the event (unix epoch ms).
    pub timestamp_unix_ms: u64,
    /// Connection URL (`ws://`/`wss://`), when known. Normally set on
    /// the open event; message events may repeat it or leave `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Negotiated subprotocol, only when the producer really knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Message payload kind; set on message events only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_type: Option<WebSocketMessageType>,
    /// Stored payload (possibly truncated/dropped per policy, with the
    /// original size preserved). `None` on open/close events, and on
    /// message events whose payload the producer could not supply —
    /// use `comment` to document that absence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<CapturedBody>,
    /// RFC 6455 close code, only when actually observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_code: Option<u16>,
    /// Close reason, only when actually observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
    /// What initiated the connection, when the producer knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator: Option<Initiator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

impl WebSocketEvent {
    fn base(
        connection_id: impl Into<String>,
        kind: WebSocketEventKind,
        timestamp_unix_ms: u64,
    ) -> Self {
        Self {
            id: 0,
            connection_id: connection_id.into(),
            kind,
            timestamp_unix_ms,
            url: None,
            protocol: None,
            message_type: None,
            payload: None,
            close_code: None,
            close_reason: None,
            initiator: None,
            comment: None,
        }
    }

    pub fn open(
        connection_id: impl Into<String>,
        timestamp_unix_ms: u64,
        url: impl Into<String>,
    ) -> Self {
        let mut e = Self::base(connection_id, WebSocketEventKind::Open, timestamp_unix_ms);
        e.url = Some(url.into());
        e
    }

    pub fn message_sent(
        connection_id: impl Into<String>,
        timestamp_unix_ms: u64,
        message_type: WebSocketMessageType,
        payload: Vec<u8>,
    ) -> Self {
        Self::message(
            connection_id,
            WebSocketEventKind::MessageSent,
            timestamp_unix_ms,
            message_type,
            payload,
        )
    }

    pub fn message_received(
        connection_id: impl Into<String>,
        timestamp_unix_ms: u64,
        message_type: WebSocketMessageType,
        payload: Vec<u8>,
    ) -> Self {
        Self::message(
            connection_id,
            WebSocketEventKind::MessageReceived,
            timestamp_unix_ms,
            message_type,
            payload,
        )
    }

    fn message(
        connection_id: impl Into<String>,
        kind: WebSocketEventKind,
        timestamp_unix_ms: u64,
        message_type: WebSocketMessageType,
        payload: Vec<u8>,
    ) -> Self {
        let mut e = Self::base(connection_id, kind, timestamp_unix_ms);
        e.message_type = Some(message_type);
        // Policy is applied by the store at record time; until then
        // the full payload is held with its real size.
        e.payload = Some(CapturedBody {
            stored_size: payload.len(),
            bytes: payload,
            truncated: false,
            dropped: false,
            original_size: None,
            mime_type: None,
        });
        if let Some(p) = &mut e.payload {
            p.original_size = Some(p.stored_size);
        }
        e
    }

    pub fn close(
        connection_id: impl Into<String>,
        timestamp_unix_ms: u64,
        close_code: Option<u16>,
        close_reason: Option<String>,
    ) -> Self {
        let mut e = Self::base(connection_id, WebSocketEventKind::Close, timestamp_unix_ms);
        e.close_code = close_code;
        e.close_reason = close_reason;
        e
    }

    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    pub fn with_protocol(mut self, protocol: impl Into<String>) -> Self {
        self.protocol = Some(protocol.into());
        self
    }

    pub fn with_initiator(mut self, initiator: Initiator) -> Self {
        self.initiator = Some(initiator);
        self
    }

    pub fn with_comment(mut self, comment: impl Into<String>) -> Self {
        self.comment = Some(comment.into());
        self
    }

    /// Original payload size in bytes (before truncation), when known.
    pub fn payload_size(&self) -> Option<usize> {
        self.payload
            .as_ref()
            .and_then(|p| p.original_size.or(Some(p.stored_size)))
    }

    pub fn is_message(&self) -> bool {
        matches!(
            self.kind,
            WebSocketEventKind::MessageSent | WebSocketEventKind::MessageReceived
        )
    }
}

/// Per-connection summary derived from the stored events. Fields are
/// `None`/zero when no event supplied them: a connection whose open
/// event was never observed reports `opened_at_unix_ms: None` and
/// `state: "unknown"` instead of pretending it opened at the first
/// message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebSocketConnection {
    pub connection_id: String,
    pub url: Option<String>,
    pub protocol: Option<String>,
    pub opened_at_unix_ms: Option<u64>,
    pub closed_at_unix_ms: Option<u64>,
    pub close_code: Option<u16>,
    pub close_reason: Option<String>,
    pub initiator: Option<Initiator>,
    pub messages_sent: usize,
    pub messages_received: usize,
    /// Sum of original payload sizes (before truncation); messages
    /// whose payload size is unknown contribute 0 and are counted in
    /// `messages_with_unknown_size`.
    pub bytes_sent: usize,
    pub bytes_received: usize,
    pub messages_with_unknown_size: usize,
    pub first_event_at_unix_ms: u64,
    pub last_event_at_unix_ms: u64,
    /// `"open"` (open seen, no close), `"closed"` (close seen) or
    /// `"unknown"` (neither seen).
    pub state: String,
}

/// Group events by connection, in first-seen connection order.
pub fn summarize_connections(events: &[WebSocketEvent]) -> Vec<WebSocketConnection> {
    let mut out: Vec<WebSocketConnection> = Vec::new();
    for e in events {
        let pos = out
            .iter()
            .position(|c: &WebSocketConnection| c.connection_id == e.connection_id);
        let conn = match pos {
            Some(i) => &mut out[i],
            None => {
                out.push(WebSocketConnection {
                    connection_id: e.connection_id.clone(),
                    url: None,
                    protocol: None,
                    opened_at_unix_ms: None,
                    closed_at_unix_ms: None,
                    close_code: None,
                    close_reason: None,
                    initiator: None,
                    messages_sent: 0,
                    messages_received: 0,
                    bytes_sent: 0,
                    bytes_received: 0,
                    messages_with_unknown_size: 0,
                    first_event_at_unix_ms: e.timestamp_unix_ms,
                    last_event_at_unix_ms: e.timestamp_unix_ms,
                    state: "unknown".to_string(),
                });
                out.last_mut().unwrap()
            }
        };
        conn.first_event_at_unix_ms = conn.first_event_at_unix_ms.min(e.timestamp_unix_ms);
        conn.last_event_at_unix_ms = conn.last_event_at_unix_ms.max(e.timestamp_unix_ms);
        if conn.url.is_none() {
            conn.url = e.url.clone();
        }
        if conn.protocol.is_none() {
            conn.protocol = e.protocol.clone();
        }
        if conn.initiator.is_none() {
            conn.initiator = e.initiator.clone();
        }
        match e.kind {
            WebSocketEventKind::Open => {
                if conn.opened_at_unix_ms.is_none() {
                    conn.opened_at_unix_ms = Some(e.timestamp_unix_ms);
                }
            }
            WebSocketEventKind::Close => {
                conn.closed_at_unix_ms = Some(e.timestamp_unix_ms);
                if e.close_code.is_some() {
                    conn.close_code = e.close_code;
                }
                if e.close_reason.is_some() {
                    conn.close_reason = e.close_reason.clone();
                }
            }
            WebSocketEventKind::MessageSent | WebSocketEventKind::MessageReceived => {
                let sent = e.kind == WebSocketEventKind::MessageSent;
                if sent {
                    conn.messages_sent += 1;
                } else {
                    conn.messages_received += 1;
                }
                match e.payload_size() {
                    Some(n) => {
                        if sent {
                            conn.bytes_sent += n;
                        } else {
                            conn.bytes_received += n;
                        }
                    }
                    None => conn.messages_with_unknown_size += 1,
                }
            }
        }
    }
    for conn in &mut out {
        conn.state = if conn.closed_at_unix_ms.is_some() {
            "closed".to_string()
        } else if conn.opened_at_unix_ms.is_some() {
            "open".to_string()
        } else {
            "unknown".to_string()
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_sizes_and_state() {
        let events = vec![
            WebSocketEvent::open("c1", 1_000, "wss://example.com/socket")
                .with_protocol("chat"),
            WebSocketEvent::message_sent(
                "c1",
                1_100,
                WebSocketMessageType::Text,
                b"hello".to_vec(),
            ),
            WebSocketEvent::message_received(
                "c1",
                1_200,
                WebSocketMessageType::Binary,
                vec![0u8; 10],
            ),
            WebSocketEvent::close("c1", 2_000, Some(1000), Some("bye".into())),
            // Second connection: messages only, open never observed.
            WebSocketEvent::message_received(
                "c2",
                1_500,
                WebSocketMessageType::Text,
                b"orphan".to_vec(),
            ),
        ];
        let conns = summarize_connections(&events);
        assert_eq!(conns.len(), 2);
        let c1 = &conns[0];
        assert_eq!(c1.state, "closed");
        assert_eq!(c1.opened_at_unix_ms, Some(1_000));
        assert_eq!(c1.closed_at_unix_ms, Some(2_000));
        assert_eq!(c1.close_code, Some(1000));
        assert_eq!(c1.protocol.as_deref(), Some("chat"));
        assert_eq!(c1.messages_sent, 1);
        assert_eq!(c1.messages_received, 1);
        assert_eq!(c1.bytes_sent, 5);
        assert_eq!(c1.bytes_received, 10);
        let c2 = &conns[1];
        assert_eq!(c2.state, "unknown");
        assert_eq!(c2.opened_at_unix_ms, None);
        assert_eq!(c2.url, None);
    }

    #[test]
    fn opcode_roundtrip() {
        assert_eq!(WebSocketMessageType::Text.opcode(), 1);
        assert_eq!(WebSocketMessageType::Binary.opcode(), 2);
        assert_eq!(
            WebSocketMessageType::from_opcode(1),
            Some(WebSocketMessageType::Text)
        );
        assert_eq!(WebSocketMessageType::from_opcode(9), None);
    }
}
