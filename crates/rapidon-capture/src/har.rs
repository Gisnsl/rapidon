//! HAR 1.2 export/import (http://www.softwareishard.com/blog/har-12-spec/).
//!
//! Honesty rules for export:
//! - Fields we cannot know are reported the way the spec prescribes:
//!   `headersSize: -1`, unknown timing splits are `-1` (the measured
//!   total is in the entry `time`), `bodySize`/`content.size` are the
//!   original body size when known and `-1` when the stored body was
//!   truncated upstream and the original size is unknown.
//! - An unknown HTTP version is exported as `""`, never invented as
//!   `"HTTP/1.1"`.
//! - Truncated/dropped bodies, unknown timings/version and a request
//!   body the producer could not capture are spelled out in HAR
//!   `comment` fields (entry level and on `postData`/`content`).
//! - The resource type, when the producer supplied one, is exported
//!   as the Chrome-style `_resourceType` extension field. The
//!   initiator, when supplied, is the Chrome-style `_initiator`
//!   extension; absent means the producer did not know it.
//! - WebSocket connections export as entries with
//!   `_resourceType: "websocket"`, a Chrome-style
//!   `_webSocketMessages` array (`type` send/receive, `time` epoch
//!   seconds, `opcode` 1/2, `data` text or base64 with
//!   `_encoding: "base64"`, plus `_truncated`/`_originalSize` when
//!   the stored payload was cut) and a RAPIDON `_webSocketConnection`
//!   object carrying connection id, open/close timestamps, close
//!   code/reason and subprotocol so import can reconstruct the
//!   events losslessly. The handshake status/headers are NOT
//!   invented: response status is 0 with an explanatory comment
//!   unless a producer one day supplies the real handshake. No live
//!   engine feed produces these events yet (see `websocket` module).
//! - Binary bodies are base64 with `encoding: "base64"`.
//!
//! Import accepts HAR 1.2 documents (ours or another tool's, e.g.
//! Chrome's): entries become exchanges, `postData`/`content` text or
//! base64 is decoded, non-negative timings are kept, `_resourceType`
//! is read back, and entry comments are preserved.

use std::io::Write;

use serde_json::{json, Value};

use crate::websocket::{
    summarize_connections, WebSocketEvent, WebSocketEventKind, WebSocketMessageType,
};
use crate::{
    CaptureError, CapturedBody, CapturedExchange, CapturedRequest, CapturedResponse, Initiator,
    NameValue, ResourceType, StackFrame, Timings,
};

pub fn to_har_json(entries: &[CapturedExchange]) -> String {
    let har_entries: Vec<Value> = entries.iter().map(entry_to_har).collect();
    let doc = json!({
        "log": {
            "version": "1.2",
            "creator": {
                "name": "RAPIDON",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "pages": [],
            "entries": har_entries,
        }
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

/// HAR export including WebSocket connections as extension entries,
/// merged with the HTTP entries in chronological order (by entry
/// start). With no WebSocket events this is identical to
/// [`to_har_json`].
pub fn to_har_json_with_websockets(
    entries: &[CapturedExchange],
    ws_events: &[WebSocketEvent],
) -> String {
    if ws_events.is_empty() {
        return to_har_json(entries);
    }
    let har_entries: Vec<Value> = merged_har_entries(entries, ws_events);
    let doc = json!({
        "log": {
            "version": "1.2",
            "creator": {
                "name": "RAPIDON",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "pages": [],
            "entries": har_entries,
        }
    });
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
}

/// One HAR entry (HTTP exchange or WebSocket connection) with its
/// chronological sort key.
enum HarItem<'a> {
    Http(&'a CapturedExchange),
    WebSocket(Vec<&'a WebSocketEvent>),
}

impl HarItem<'_> {
    fn started_at_unix_ms(&self) -> u64 {
        match self {
            HarItem::Http(e) => e.started_at_unix_ms,
            HarItem::WebSocket(events) => events
                .iter()
                .find(|e| e.kind == WebSocketEventKind::Open)
                .map(|e| e.timestamp_unix_ms)
                .unwrap_or_else(|| {
                    events.iter().map(|e| e.timestamp_unix_ms).min().unwrap_or(0)
                }),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            HarItem::Http(e) => entry_to_har(e),
            HarItem::WebSocket(events) => websocket_entry_to_har(events),
        }
    }
}

fn merged_items<'a>(
    entries: &'a [CapturedExchange],
    ws_events: &'a [WebSocketEvent],
) -> Vec<HarItem<'a>> {
    let mut items: Vec<HarItem<'a>> = entries.iter().map(HarItem::Http).collect();
    // Group WebSocket events by connection, first-seen order.
    let mut groups: Vec<Vec<&'a WebSocketEvent>> = Vec::new();
    for e in ws_events {
        match groups
            .iter_mut()
            .find(|g| g[0].connection_id == e.connection_id)
        {
            Some(g) => g.push(e),
            None => groups.push(vec![e]),
        }
    }
    items.extend(groups.into_iter().map(HarItem::WebSocket));
    items.sort_by_key(|item| item.started_at_unix_ms());
    items
}

fn merged_har_entries(
    entries: &[CapturedExchange],
    ws_events: &[WebSocketEvent],
) -> Vec<Value> {
    merged_items(entries, ws_events)
        .iter()
        .map(|item| item.to_value())
        .collect()
}

/// Streaming HAR export including WebSocket extension entries.
/// Only references are collected for the chronological merge; each
/// entry is serialized and written one at a time.
pub fn write_har_json_with_websockets<W: Write>(
    entries: &[CapturedExchange],
    ws_events: &[WebSocketEvent],
    w: &mut W,
) -> std::io::Result<usize> {
    write!(
        w,
        "{{\"log\":{{\"version\":\"1.2\",\"creator\":{{\"name\":\"RAPIDON\",\"version\":{}}},\"pages\":[],\"entries\":[",
        serde_json::to_string(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| "\"0\"".into())
    )?;
    let mut count = 0usize;
    for item in merged_items(entries, ws_events) {
        if count > 0 {
            w.write_all(b",")?;
        }
        serde_json::to_writer(&mut *w, &item.to_value())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        count += 1;
    }
    w.write_all(b"]}}")?;
    w.flush()?;
    Ok(count)
}

/// Chrome-style `_initiator` object; only supplied fields appear.
fn initiator_to_har(initiator: &Initiator) -> Value {
    let mut obj = serde_json::Map::new();
    if let Some(kind) = &initiator.kind {
        obj.insert("type".into(), json!(kind));
    }
    if let Some(url) = &initiator.url {
        obj.insert("url".into(), json!(url));
    }
    if let Some(line) = initiator.line {
        obj.insert("lineNumber".into(), json!(line));
    }
    if let Some(column) = initiator.column {
        obj.insert("columnNumber".into(), json!(column));
    }
    if !initiator.stack.is_empty() {
        let frames: Vec<Value> = initiator
            .stack
            .iter()
            .map(|f| {
                let mut frame = serde_json::Map::new();
                if let Some(name) = &f.function_name {
                    frame.insert("functionName".into(), json!(name));
                }
                if let Some(url) = &f.url {
                    frame.insert("url".into(), json!(url));
                }
                if let Some(line) = f.line {
                    frame.insert("lineNumber".into(), json!(line));
                }
                if let Some(column) = f.column {
                    frame.insert("columnNumber".into(), json!(column));
                }
                Value::Object(frame)
            })
            .collect();
        obj.insert("stack".into(), json!({ "callFrames": frames }));
    }
    Value::Object(obj)
}

fn initiator_from_har(v: Option<&Value>) -> Option<Initiator> {
    let obj = v?.as_object()?;
    let text = |k: &str| {
        obj.get(k)
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    };
    let num = |k: &str| obj.get(k).and_then(|x| x.as_u64()).map(|n| n as u32);
    let stack = obj
        .get("stack")
        .and_then(|s| s.get("callFrames"))
        .and_then(|f| f.as_array())
        .map(|frames| {
            frames
                .iter()
                .map(|f| StackFrame {
                    function_name: f
                        .get("functionName")
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string()),
                    url: f.get("url").and_then(|x| x.as_str()).map(|s| s.to_string()),
                    line: f.get("lineNumber").and_then(|x| x.as_u64()).map(|n| n as u32),
                    column: f
                        .get("columnNumber")
                        .and_then(|x| x.as_u64())
                        .map(|n| n as u32),
                })
                .collect()
        })
        .unwrap_or_default();
    let initiator = Initiator {
        kind: text("type"),
        url: text("url"),
        line: num("lineNumber"),
        column: num("columnNumber"),
        stack,
    };
    if initiator.is_empty() {
        None
    } else {
        Some(initiator)
    }
}

/// One WebSocket connection as a HAR entry with the documented
/// `_webSocketMessages` / `_webSocketConnection` extensions. The
/// handshake itself was not supplied by the producer, so status is
/// 0 and headers are empty — documented in the comment, not faked
/// as a 101 the producer never reported.
fn websocket_entry_to_har(events: &[&WebSocketEvent]) -> Value {
    let owned: Vec<WebSocketEvent> = events.iter().map(|e| (*e).clone()).collect();
    let conn = summarize_connections(&owned)
        .into_iter()
        .next()
        .expect("non-empty event group");
    let started = conn
        .opened_at_unix_ms
        .unwrap_or(conn.first_event_at_unix_ms);
    let ended = conn
        .closed_at_unix_ms
        .unwrap_or(conn.last_event_at_unix_ms);
    let duration_ms = ended.saturating_sub(started) as f64;
    let url = conn.url.clone().unwrap_or_default();

    let mut messages: Vec<Value> = Vec::new();
    for e in events {
        let (kind, opcode) = match e.kind {
            WebSocketEventKind::MessageSent => {
                ("send", e.message_type.map(|t| t.opcode()).unwrap_or(1))
            }
            WebSocketEventKind::MessageReceived => {
                ("receive", e.message_type.map(|t| t.opcode()).unwrap_or(1))
            }
            _ => continue,
        };
        let (data, encoding) = match &e.payload {
            Some(body) => body_text(body),
            None => (String::new(), None),
        };
        let mut msg = json!({
            "type": kind,
            "time": e.timestamp_unix_ms as f64 / 1000.0,
            "opcode": opcode,
            "data": data,
        });
        if let Some(enc) = encoding {
            msg["_encoding"] = json!(enc);
        }
        if let Some(body) = &e.payload {
            if body.truncated || body.dropped {
                msg["_truncated"] = json!(true);
            }
            if let Some(n) = body.original_size {
                msg["_originalSize"] = json!(n);
            }
        } else {
            msg["_payloadNotSupplied"] = json!(true);
        }
        messages.push(msg);
    }

    let mut connection = json!({
        "connectionId": conn.connection_id,
        "state": conn.state,
        "messagesSent": conn.messages_sent,
        "messagesReceived": conn.messages_received,
        "bytesSent": conn.bytes_sent,
        "bytesReceived": conn.bytes_received,
    });
    if let Some(v) = conn.opened_at_unix_ms {
        connection["openedAtUnixMs"] = json!(v);
    }
    if let Some(v) = conn.closed_at_unix_ms {
        connection["closedAtUnixMs"] = json!(v);
    }
    if let Some(v) = conn.close_code {
        connection["closeCode"] = json!(v);
    }
    if let Some(v) = &conn.close_reason {
        connection["closeReason"] = json!(v);
    }
    if let Some(v) = &conn.protocol {
        connection["protocol"] = json!(v);
    }

    let mut entry = json!({
        "startedDateTime": format_rfc3339_utc(started),
        "time": duration_ms,
        "request": {
            "method": "GET",
            "url": url,
            "httpVersion": "",
            "cookies": [],
            "headers": [],
            "queryString": query_string_json(&url),
            "headersSize": -1,
            "bodySize": 0,
        },
        "response": {
            "status": 0,
            "statusText": "",
            "httpVersion": "",
            "cookies": [],
            "headers": [],
            "content": {"size": 0, "mimeType": "application/octet-stream", "text": ""},
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": 0,
        },
        "cache": {},
        "timings": {
            "blocked": -1.0, "dns": -1.0, "connect": -1.0, "ssl": -1.0,
            "send": -1.0, "wait": -1.0, "receive": -1.0,
        },
        "_resourceType": "websocket",
        "_webSocketMessages": messages,
        "_webSocketConnection": connection,
        "comment": "RAPIDON: WebSocket connection (extension entry); handshake status/headers were not supplied by the producer, so response status is 0; messages are in _webSocketMessages",
    });
    if let Some(initiator) = &conn.initiator {
        entry["_initiator"] = initiator_to_har(initiator);
    }
    entry
}

/// Streaming HAR export: writes the document entry by entry without
/// building a JSON tree for the whole log or cloning the entries.
/// Output is compact JSON (semantically identical to
/// [`to_har_json`]). Returns the number of entries written.
pub fn write_har_json<'a, W: Write>(
    entries: impl IntoIterator<Item = &'a CapturedExchange>,
    w: &mut W,
) -> std::io::Result<usize> {
    write!(
        w,
        "{{\"log\":{{\"version\":\"1.2\",\"creator\":{{\"name\":\"RAPIDON\",\"version\":{}}},\"pages\":[],\"entries\":[",
        serde_json::to_string(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| "\"0\"".into())
    )?;
    let mut count = 0usize;
    for e in entries {
        if count > 0 {
            w.write_all(b",")?;
        }
        serde_json::to_writer(&mut *w, &entry_to_har(e))
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        count += 1;
    }
    w.write_all(b"]}}")?;
    w.flush()?;
    Ok(count)
}

fn body_size_field(body: Option<&CapturedBody>) -> i64 {
    match body {
        None => 0,
        Some(b) => match b.original_size {
            Some(n) => n as i64,
            // Truncated upstream, original unknown: -1 per spec.
            None => -1,
        },
    }
}

fn truncation_comment(kind: &str, body: &CapturedBody) -> Option<String> {
    if body.dropped {
        Some(match body.original_size {
            Some(n) => format!(
                "RAPIDON: {kind} body not stored (body policy = drop); original size {n} bytes"
            ),
            None => format!(
                "RAPIDON: {kind} body not stored (body policy = drop); original size unknown"
            ),
        })
    } else if body.truncated {
        Some(match body.original_size {
            Some(n) => format!(
                "RAPIDON: {kind} body truncated to {} of {n} bytes",
                body.stored_size
            ),
            None => format!(
                "RAPIDON: {kind} body truncated upstream; stored {} bytes, original size unknown",
                body.stored_size
            ),
        })
    } else {
        None
    }
}

fn entry_to_har(e: &CapturedExchange) -> Value {
    let request = &e.request;
    let mut comments: Vec<String> = Vec::new();
    if let Some(c) = &e.comment {
        if !c.is_empty() {
            comments.push(c.clone());
        }
    }
    if let Some(b) = &request.body {
        if let Some(c) = truncation_comment("request", b) {
            comments.push(c);
        }
    }
    if let Some(r) = &e.response {
        if let Some(b) = &r.body {
            if let Some(c) = truncation_comment("response", b) {
                comments.push(c);
            }
        }
        if r.http_version.is_empty() {
            comments.push(
                "RAPIDON: HTTP version not exposed by the producer; httpVersion is empty"
                    .to_string(),
            );
        }
    }
    let timings = e.timings.clone().unwrap_or_default();
    if !timings.any_known() {
        comments.push(
            "RAPIDON: timing split not measured; timings are -1 and the total is in `time`"
                .to_string(),
        );
    }

    let response_version = e
        .response
        .as_ref()
        .map(|r| r.http_version.clone())
        .unwrap_or_default();
    let mut req = json!({
        "method": request.method,
        "url": request.url,
        // The request version is not recorded separately; the
        // response version is the closest measured fact. Empty when
        // the producer did not expose a version at all.
        "httpVersion": response_version,
        "cookies": cookies_from_headers(&request.headers, "cookie"),
        "headers": headers_json(&request.headers),
        "queryString": query_string_json(&request.url),
        "headersSize": -1,
        "bodySize": body_size_field(request.body.as_ref()),
    });
    // postData describes a request body that was actually sent.
    // A bodyless request (the producer records an empty body for
    // every GET) gets no postData at all -- not an invented
    // {mimeType: "application/octet-stream", text: ""}. An empty
    // body with a real Content-Type still exports, with that type.
    let has_body = request.body.as_ref().is_some_and(|body| {
        body.stored_size > 0
            || body.original_size.is_some_and(|n| n > 0)
            || body.mime_type.is_some()
            || header_value(&request.headers, "content-type").is_some()
    });
    if let Some(body) = request.body.as_ref().filter(|_| has_body) {
        let (text, encoding) = body_text(body);
        let mime = body
            .mime_type
            .clone()
            .or_else(|| {
                header_value(&request.headers, "content-type")
                    .map(|v| {
                        v.split(';').next().unwrap_or(v).trim().to_string()
                    })
            })
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let mut post_data = json!({
            "mimeType": mime,
            "text": text,
        });
        if mime.starts_with("application/x-www-form-urlencoded") && encoding.is_none() {
            post_data["params"] = form_params_json(&text);
        }
        if let Some(enc) = encoding {
            post_data["encoding"] = json!(enc);
        }
        if let Some(c) = truncation_comment("request", body) {
            post_data["comment"] = json!(c);
        }
        req["postData"] = post_data;
    }

    let response = match &e.response {
        Some(r) => {
            let (text, encoding) = match &r.body {
                Some(b) => body_text(b),
                None => (String::new(), None),
            };
            let mut content = json!({
                "size": body_size_field(r.body.as_ref()),
                "mimeType": r.mime_type.clone().unwrap_or_else(|| "application/octet-stream".to_string()),
                "text": text,
            });
            if let Some(enc) = encoding {
                content["encoding"] = json!(enc);
            }
            if let Some(b) = &r.body {
                if let Some(c) = truncation_comment("response", b) {
                    content["comment"] = json!(c);
                }
            }
            json!({
                "status": r.status,
                "statusText": status_text(r.status),
                "httpVersion": r.http_version,
                "cookies": cookies_from_headers(&r.headers, "set-cookie"),
                "headers": headers_json(&r.headers),
                "content": content,
                "redirectURL": header_value(&r.headers, "location").unwrap_or(""),
                "headersSize": -1,
                "bodySize": body_size_field(r.body.as_ref()),
            })
        }
        None => json!({
            "status": 0,
            "statusText": e.error.clone().unwrap_or_default(),
            "httpVersion": "",
            "cookies": [],
            "headers": [],
            "content": {"size": 0, "mimeType": "application/octet-stream", "text": ""},
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": 0,
        }),
    };

    // HAR 1.2: entry `time` is the sum of the timings split
    // (ssl is part of connect, -1 splits are excluded). When no
    // split was measured, the measured total duration stands.
    let split_sum: f64 = [
        timings.blocked,
        timings.dns,
        timings.connect,
        timings.send,
        timings.wait,
        timings.receive,
    ]
    .iter()
    .filter_map(|v| *v)
    .filter(|v| *v >= 0.0)
    .sum();
    let entry_time = if split_sum > 0.0 {
        split_sum
    } else {
        e.duration_ms
    };
    let mut entry = json!({
        "startedDateTime": format_rfc3339_utc(e.started_at_unix_ms),
        "time": entry_time,
        "request": req,
        "response": response,
        "cache": {},
        "timings": {
            "blocked": timings.blocked.unwrap_or(-1.0),
            "dns": timings.dns.unwrap_or(-1.0),
            "connect": timings.connect.unwrap_or(-1.0),
            "ssl": timings.ssl.unwrap_or(-1.0),
            "send": timings.send.unwrap_or(-1.0),
            "wait": timings.wait.unwrap_or(-1.0),
            "receive": timings.receive.unwrap_or(-1.0),
        },
    });
    if let Some(rt) = e.resource_type {
        entry["_resourceType"] = json!(rt.as_str().to_ascii_lowercase());
    }
    if let Some(initiator) = &e.initiator {
        entry["_initiator"] = initiator_to_har(initiator);
    }
    if !comments.is_empty() {
        entry["comment"] = json!(comments.join("; "));
    }
    entry
}

// ---------------------------------------------------------------------
// HAR import
// ---------------------------------------------------------------------

/// Parse a HAR 1.2 document into exchanges. Ids are assigned
/// sequentially from 1 here; `CaptureStore::import_har` reassigns
/// store-local ids and applies the store's body policy/capacity.
pub fn from_har_json(text: &str) -> Result<Vec<CapturedExchange>, CaptureError> {
    Ok(from_har_json_full(text)?.0)
}

/// Parse a HAR document into HTTP exchanges plus WebSocket events
/// reconstructed from `_webSocketMessages` extension entries (ours
/// or Chrome's). WebSocket entries are not also returned as HTTP
/// exchanges. For Chrome entries without `_webSocketConnection`,
/// the connection id is synthesized as `har-ws-<entry index>` and
/// open/close events exist only when the timestamps are present in
/// the document — nothing else is invented.
pub fn from_har_json_full(
    text: &str,
) -> Result<(Vec<CapturedExchange>, Vec<WebSocketEvent>), CaptureError> {
    let doc: Value =
        serde_json::from_str(text).map_err(|e| CaptureError::InvalidHar(e.to_string()))?;
    let entries = doc
        .get("log")
        .and_then(|l| l.get("entries"))
        .and_then(|e| e.as_array())
        .ok_or_else(|| CaptureError::InvalidHar("missing log.entries array".into()))?;
    let mut out = Vec::with_capacity(entries.len());
    let mut ws_events = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        if entry.get("_webSocketMessages").is_some() {
            ws_events.extend(websocket_events_from_har(entry, i)?);
        } else {
            out.push(entry_from_har(entry, (out.len() + 1) as u64)?);
        }
    }
    Ok((out, ws_events))
}

fn websocket_events_from_har(
    entry: &Value,
    index: usize,
) -> Result<Vec<WebSocketEvent>, CaptureError> {
    let conn = entry.get("_webSocketConnection");
    let connection_id = conn
        .and_then(|c| c.get("connectionId"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("har-ws-{}", index + 1));
    let url = entry
        .get("request")
        .and_then(|r| r.get("url"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let initiator = initiator_from_har(entry.get("_initiator"));
    let mut events = Vec::new();
    if let Some(opened) = conn
        .and_then(|c| c.get("openedAtUnixMs"))
        .and_then(|v| v.as_u64())
    {
        let mut e = WebSocketEvent::open(
            connection_id.clone(),
            opened,
            url.clone().unwrap_or_default(),
        );
        if url.is_none() {
            e.url = None;
        }
        e.protocol = conn
            .and_then(|c| c.get("protocol"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        e.initiator = initiator.clone();
        events.push(e);
    }
    let messages = entry
        .get("_webSocketMessages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default();
    for msg in &messages {
        let sent = match msg.get("type").and_then(|v| v.as_str()) {
            Some("send") => true,
            Some("receive") => false,
            _ => continue,
        };
        let timestamp_unix_ms = msg
            .get("time")
            .and_then(|v| v.as_f64())
            .filter(|t| t.is_finite() && *t >= 0.0)
            .map(|t| (t * 1000.0).round() as u64)
            .unwrap_or(0);
        let message_type = msg
            .get("opcode")
            .and_then(|v| v.as_u64())
            .and_then(WebSocketMessageType::from_opcode)
            .unwrap_or(WebSocketMessageType::Text);
        let data = msg.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let payload = if msg.get("_encoding").and_then(|v| v.as_str()) == Some("base64") {
            base64_decode(data)
                .ok_or_else(|| CaptureError::InvalidHar("invalid base64 ws data".into()))?
        } else {
            data.as_bytes().to_vec()
        };
        let mut e = if sent {
            WebSocketEvent::message_sent(
                connection_id.clone(),
                timestamp_unix_ms,
                message_type,
                payload,
            )
        } else {
            WebSocketEvent::message_received(
                connection_id.clone(),
                timestamp_unix_ms,
                message_type,
                payload,
            )
        };
        if let Some(body) = &mut e.payload {
            if let Some(n) = msg.get("_originalSize").and_then(|v| v.as_u64()) {
                body.original_size = Some((n as usize).max(body.stored_size));
                body.truncated = body.original_size.unwrap_or(0) > body.stored_size;
            }
            if msg.get("_truncated").and_then(|v| v.as_bool()) == Some(true) {
                body.truncated = true;
            }
        }
        if msg.get("_payloadNotSupplied").and_then(|v| v.as_bool()) == Some(true) {
            e.payload = None;
        }
        events.push(e);
    }
    if let Some(closed) = conn
        .and_then(|c| c.get("closedAtUnixMs"))
        .and_then(|v| v.as_u64())
    {
        events.push(WebSocketEvent::close(
            connection_id,
            closed,
            conn.and_then(|c| c.get("closeCode"))
                .and_then(|v| v.as_u64())
                .map(|n| n as u16),
            conn.and_then(|c| c.get("closeReason"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        ));
    }
    Ok(events)
}

fn entry_from_har(entry: &Value, id: u64) -> Result<CapturedExchange, CaptureError> {
    let bad = |what: &str| CaptureError::InvalidHar(format!("entry {id}: {what}"));
    let req = entry.get("request").ok_or_else(|| bad("missing request"))?;
    let method = req
        .get("method")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("missing request.method"))?
        .to_string();
    let url = req
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("missing request.url"))?
        .to_string();
    let request_body = match req.get("postData") {
        Some(pd) => Some(body_from_har(pd, "text")?),
        None => None,
    };
    let resp = entry.get("response");
    let status = resp
        .and_then(|r| r.get("status"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u16;
    let (response, error) = if status == 0 {
        let err = resp
            .and_then(|r| r.get("statusText"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        (None, err)
    } else {
        let r = resp.unwrap();
        let content = r.get("content");
        let body = match content {
            Some(c) if c.get("text").is_some() => Some(body_from_har(c, "text")?),
            _ => None,
        };
        let mime_type = content
            .and_then(|c| c.get("mimeType"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());
        (
            Some(CapturedResponse {
                status,
                http_version: r
                    .get("httpVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                url: url.clone(),
                headers: headers_from_har(r.get("headers")),
                body,
                mime_type,
            }),
            None,
        )
    };
    let started_at_unix_ms = entry
        .get("startedDateTime")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339_utc_ms)
        .unwrap_or(0);
    let duration_ms = entry
        .get("time")
        .and_then(|v| v.as_f64())
        .filter(|t| t.is_finite() && *t >= 0.0)
        .unwrap_or(0.0);
    let timings = entry.get("timings").map(|t| {
        let get = |k: &str| {
            t.get(k)
                .and_then(|v| v.as_f64())
                .filter(|x| x.is_finite() && *x >= 0.0)
        };
        Timings {
            blocked: get("blocked"),
            dns: get("dns"),
            connect: get("connect"),
            ssl: get("ssl"),
            send: get("send"),
            wait: get("wait"),
            receive: get("receive"),
            total: None,
        }
    });
    let timings = timings.filter(|t| t.any_known());
    Ok(CapturedExchange {
        id,
        started_at_unix_ms,
        duration_ms,
        request: CapturedRequest {
            method,
            url,
            headers: headers_from_har(req.get("headers")),
            body: request_body,
        },
        response,
        error,
        resource_type: entry
            .get("_resourceType")
            .and_then(|v| v.as_str())
            .and_then(ResourceType::parse),
        timings,
        comment: entry
            .get("comment")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        initiator: initiator_from_har(entry.get("_initiator")),
    })
}

fn body_from_har(obj: &Value, text_key: &str) -> Result<CapturedBody, CaptureError> {
    let text = obj.get(text_key).and_then(|v| v.as_str()).unwrap_or("");
    let bytes = if obj.get("encoding").and_then(|v| v.as_str()) == Some("base64") {
        base64_decode(text)
            .ok_or_else(|| CaptureError::InvalidHar("invalid base64 body".into()))?
    } else {
        text.as_bytes().to_vec()
    };
    let mime_type = obj
        .get("mimeType")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());
    // `size`/`bodySize` in the source document is the original size
    // when it exceeds the stored text; preserve that as truncation.
    let declared = obj
        .get("size")
        .and_then(|v| v.as_i64())
        .filter(|n| *n >= 0)
        .map(|n| n as usize);
    let truncated = declared.map(|n| n > bytes.len()).unwrap_or(false);
    let original_size = Some(declared.unwrap_or(bytes.len()).max(bytes.len()));
    Ok(CapturedBody {
        stored_size: bytes.len(),
        bytes,
        truncated,
        dropped: false,
        original_size,
        mime_type,
    })
}

fn headers_from_har(v: Option<&Value>) -> Vec<NameValue> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(|x| x.as_array()) {
        for h in arr {
            if let (Some(name), Some(value)) = (
                h.get("name").and_then(|x| x.as_str()),
                h.get("value").and_then(|x| x.as_str()),
            ) {
                out.push(NameValue {
                    name: name.to_string(),
                    value: value.to_string(),
                });
            }
        }
    }
    out
}

fn headers_json(headers: &[NameValue]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|h| json!({"name": h.name, "value": h.value}))
            .collect(),
    )
}

fn header_value<'a>(headers: &'a [NameValue], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// Parse Cookie / Set-Cookie headers into HAR cookie objects
/// (name/value only; attributes are not split out).
fn cookies_from_headers(headers: &[NameValue], header_name: &str) -> Value {
    let mut cookies = Vec::new();
    for h in headers.iter().filter(|h| h.name.eq_ignore_ascii_case(header_name)) {
        // For Set-Cookie, only the first pair is the cookie itself.
        let value = if header_name == "set-cookie" {
            h.value.split(';').next().unwrap_or("")
        } else {
            &h.value
        };
        for pair in value.split(';') {
            let pair = pair.trim();
            if let Some((name, val)) = pair.split_once('=') {
                cookies.push(json!({"name": name.trim(), "value": val.trim()}));
            }
        }
    }
    Value::Array(cookies)
}

fn query_string_json(url: &str) -> Value {
    let mut out = Vec::new();
    if let Some(q) = url.split('?').nth(1) {
        let q = q.split('#').next().unwrap_or(q);
        for pair in q.split('&').filter(|s| !s.is_empty()) {
            let (name, value) = match pair.split_once('=') {
                Some((n, v)) => (n, v),
                None => (pair, ""),
            };
            out.push(json!({
                "name": percent_decode(name),
                "value": percent_decode(value),
            }));
        }
    }
    Value::Array(out)
}

fn form_params_json(text: &str) -> Value {
    let mut out = Vec::new();
    for pair in text.split('&').filter(|s| !s.is_empty()) {
        let (name, value) = match pair.split_once('=') {
            Some((n, v)) => (n, v),
            None => (pair, ""),
        };
        out.push(json!({
            "name": percent_decode(name),
            "value": percent_decode(value),
        }));
    }
    Value::Array(out)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Text bodies stay text; binary bodies become base64 per HAR spec.
fn body_text(body: &CapturedBody) -> (String, Option<&'static str>) {
    match std::str::from_utf8(&body.bytes) {
        Ok(s) if !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) => {
            (s.to_string(), None)
        }
        _ => (base64_encode(&body.bytes), Some("base64")),
    }
}

pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    if cleaned.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks(4) {
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut acc: u32 = 0;
        for (i, &c) in chunk.iter().enumerate() {
            if c == b'=' {
                if i < 2 {
                    return None;
                }
            } else {
                acc |= val(c)? << (18 - 6 * i);
            }
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

pub fn status_text(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        418 => "I'm a teapot",
        422 => "Unprocessable Content",
        425 => "Too Early",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// Format unix epoch milliseconds as RFC 3339 UTC
/// (`2023-11-14T22:13:20.000Z`) without a date/time dependency.
/// Civil-from-days algorithm after Howard Hinnant.
pub fn format_rfc3339_utc(unix_ms: u64) -> String {
    let secs = (unix_ms / 1000) as i64;
    let ms = unix_ms % 1000;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (hh, mm, ss) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

/// Parse an RFC 3339 timestamp (`2023-11-14T22:13:20.123Z` or with a
/// `+03:00` offset) to unix epoch milliseconds. Returns `None` for
/// anything malformed or before the epoch.
pub fn parse_rfc3339_utc_ms(s: &str) -> Option<u64> {
    let (date, rest) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let mut dparts = date.split('-');
    let year: i64 = dparts.next()?.parse().ok()?;
    let month: i64 = dparts.next()?.parse().ok()?;
    let day: i64 = dparts.next()?.parse().ok()?;
    if dparts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Split time from zone designator.
    let (time, offset_secs): (&str, i64) = if let Some(t) = rest.strip_suffix('Z') {
        (t, 0)
    } else if let Some(idx) = rest.rfind(['+', '-']) {
        if idx == 0 {
            return None;
        }
        let (t, zone) = rest.split_at(idx);
        let sign: i64 = if zone.starts_with('-') { -1 } else { 1 };
        let zone = &zone[1..];
        let (zh, zm) = match zone.split_once(':') {
            Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
            None if zone.len() == 4 => (
                zone[..2].parse::<i64>().ok()?,
                zone[2..].parse::<i64>().ok()?,
            ),
            None => (zone.parse::<i64>().ok()?, 0),
        };
        (t, sign * (zh * 3600 + zm * 60))
    } else {
        (rest, 0)
    };
    let (hms, frac_ms) = match time.split_once('.') {
        Some((hms, frac)) => {
            let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                return None;
            }
            let mut ms_str = digits.clone();
            while ms_str.len() < 3 {
                ms_str.push('0');
            }
            (hms, ms_str[..3].parse::<i64>().ok()?)
        }
        None => (time, 0),
    };
    let mut tparts = hms.split(':');
    let hh: i64 = tparts.next()?.parse().ok()?;
    let mm: i64 = tparts.next()?.parse().ok()?;
    let ss: i64 = tparts.next()?.parse().ok()?;
    if tparts.next().is_some() || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3600 + mm * 60 + ss - offset_secs;
    if secs < 0 {
        return None;
    }
    Some((secs as u64) * 1000 + frac_ms as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_known_values() {
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_utc(1_700_000_000_000),
            "2023-11-14T22:13:20.000Z"
        );
        assert_eq!(
            format_rfc3339_utc(1_700_000_000_123),
            "2023-11-14T22:13:20.123Z"
        );
        // Leap day
        assert_eq!(
            format_rfc3339_utc(1_709_164_800_000),
            "2024-02-29T00:00:00.000Z"
        );
    }

    #[test]
    fn rfc3339_parse_roundtrip_and_offsets() {
        for ms in [0u64, 1_700_000_000_123, 1_709_164_800_000] {
            assert_eq!(parse_rfc3339_utc_ms(&format_rfc3339_utc(ms)), Some(ms));
        }
        // +03:00 offset: 01:13:20+03:00 == 22:13:20Z previous day.
        assert_eq!(
            parse_rfc3339_utc_ms("2023-11-15T01:13:20.000+03:00"),
            Some(1_700_000_000_000)
        );
        assert_eq!(parse_rfc3339_utc_ms("not a date"), None);
        assert_eq!(parse_rfc3339_utc_ms("2023-13-01T00:00:00Z"), None);
    }

    #[test]
    fn base64_known_values() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        for data in [&b""[..], b"f", b"fo", b"foo", b"\x00\xff\xfe binary"] {
            assert_eq!(base64_decode(&base64_encode(data)).unwrap(), data);
        }
        assert_eq!(base64_decode("!!!not-base64"), None);
        assert_eq!(base64_decode("abc"), None);
    }
}
