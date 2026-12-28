//! WebDriver BiDi for rapidon-driver.
//!
//! Real WebSocket (RFC 6455, hand-rolled on std::net like the HTTP
//! layer — zero new dependencies, keeping the binary small) speaking
//! the W3C WebDriver BiDi protocol over the same sessions as classic
//! WebDriver: `ws://<host>/session/{id}/bidi` (returned as the
//! `webSocketUrl` capability when requested) and a standalone
//! `ws://<host>/bidi` endpoint supporting `session.new`.
//!
//! Implemented and tested (see docs/round5-b.md for the table):
//! session.status/new/end/subscribe/unsubscribe, browsingContext
//! getTree/create/close/navigate/reload/traverseHistory/activate/
//! captureScreenshot/print/setViewport/locateNodes/handleUserPrompt,
//! script.evaluate/callFunction/addPreloadScript/removePreloadScript/
//! getRealms/disown, input.performActions/releaseActions/setFiles,
//! storage cookies, emulation geolocation/timezone/locale/network
//! conditions/media features/screen orientation, permissions,
//! browser client windows/user contexts/download behavior, and
//! events: browsingContext contextCreated/Destroyed,
//! navigationStarted/domContentLoaded/load/fragmentNavigated/
//! historyUpdated, log.entryAdded, script.realmCreated/Destroyed,
//! network.beforeRequestSent/responseStarted/responseCompleted/
//! fetchError.
//!
//! Honest limits: events are detected by polling the session
//! (150 ms) plus records made by driver commands, so timestamps are
//! detection times for page-initiated changes; console/error log
//! capture is an injected hook installed after driver navigations
//! (on by default, like a real browser's console capture), so
//! entries from script-initiated documents before the next driver
//! command may be missed; preload scripts run after driver-initiated
//! navigations, not before page scripts on script-initiated
//! navigations; child frames are not separate BiDi contexts;
//! network interception pause/continue/provideResponse in all
//! three phases (beforeRequestSent, responseStarted,
//! authRequired with Basic/Digest continueWithAuth — round 5k),
//! data collectors over the capture store, extra headers,
//! isolated user contexts (round 5h), cache behavior,
//! bypass-CSP (over a real minimal CSP script gate), and
//! screencast frame events on render builds (round 5k), and
//! (round 7) screenshot clip box/element + document origin,
//! includeShadowTree "open" + maxDomDepth serialization,
//! locateNodes startNodes/accessibility, script channel values
//! with script.message events, ignoreCache reload, touch
//! override, screencast resize, and print shrinkToFit; and
//! (round 100% C1) jpeg screenshot/screencast frames + quality
//! with a Motion-JPEG AVI recording file, partitioned storage
//! (context / storageKey userContext / sourceOrigin), layered
//! emulation overrides (user-agent, client hints, screen
//! settings, geolocation error), and per-origin/userContext
//! permissions.
//! What still returns explicit `unsupported operation` names
//! its missing engine surface (docs/COMPLETION_100.md has the
//! exclusion table with evidence): sandboxed realms,
//! includeShadowTree "all", webp, screencast video/*
//! containers, DPR, scripting / viewport-meta /
//! forced-colors / scrollbar / text-layout overrides,
//! per-user-context unhandledPromptBehavior, context locator,
//! and the bluetooth/webExtension/speculation/cdp modules —
//! never fake success.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::{Op, Server, WdError, VERSION};

const MAX_MESSAGE_BYTES: usize = 10 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub const SUPPORTED_EVENTS: &[&str] = &[
    "browsingContext.contextCreated",
    "browsingContext.contextDestroyed",
    "browsingContext.navigationStarted",
    "browsingContext.domContentLoaded",
    "browsingContext.load",
    "browsingContext.fragmentNavigated",
    "browsingContext.historyUpdated",
    "browsingContext.navigationCommitted",
    "browsingContext.navigationFailed",
    "browsingContext.navigationAborted",
    "browsingContext.userPromptOpened",
    "browsingContext.userPromptClosed",
    "browsingContext.downloadWillBegin",
    "browsingContext.downloadEnd",
    "log.entryAdded",
    "script.realmCreated",
    "script.message",
    "script.realmDestroyed",
    "network.beforeRequestSent",
    "network.responseStarted",
    "network.responseCompleted",
    "network.fetchError",
    "network.authRequired",
    "browsingContext.screencastFrame",
];

// ---------------------------------------------------------------------
// SHA-1 (RFC 3174) for the WebSocket accept key; unit-tested against
// the RFC 6455 example. Hand-rolled to avoid a new dependency.
// ---------------------------------------------------------------------

pub fn sha1(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (input.len() as u64) * 8;
    let mut data = input.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in data.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn websocket_accept(key: &str) -> String {
    let mut material = key.trim().as_bytes().to_vec();
    material.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(sha1(&material))
}

// ---------------------------------------------------------------------
// WebSocket framing
// ---------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Frame {
    Text(String),
    Ping(Vec<u8>),
    Pong,
    Close,
}

/// Try to parse one frame from `buffer`; `Ok(None)` = need more bytes.
fn parse_frame(buffer: &[u8]) -> Result<Option<(Frame, usize)>, String> {
    if buffer.len() < 2 {
        return Ok(None);
    }
    let fin = buffer[0] & 0x80 != 0;
    let opcode = buffer[0] & 0x0f;
    let masked = buffer[1] & 0x80 != 0;
    let mut len = (buffer[1] & 0x7f) as usize;
    let mut offset = 2;
    if len == 126 {
        if buffer.len() < offset + 2 {
            return Ok(None);
        }
        len = u16::from_be_bytes([buffer[offset], buffer[offset + 1]]) as usize;
        offset += 2;
    } else if len == 127 {
        if buffer.len() < offset + 8 {
            return Ok(None);
        }
        let wide = u64::from_be_bytes(buffer[offset..offset + 8].try_into().unwrap());
        if wide > MAX_MESSAGE_BYTES as u64 {
            return Err("websocket message too large".to_string());
        }
        len = wide as usize;
        offset += 8;
    }
    if len > MAX_MESSAGE_BYTES {
        return Err("websocket message too large".to_string());
    }
    let mask = if masked {
        if buffer.len() < offset + 4 {
            return Ok(None);
        }
        let mask = [
            buffer[offset],
            buffer[offset + 1],
            buffer[offset + 2],
            buffer[offset + 3],
        ];
        offset += 4;
        Some(mask)
    } else {
        None
    };
    if buffer.len() < offset + len {
        return Ok(None);
    }
    let mut payload = buffer[offset..offset + len].to_vec();
    if let Some(mask) = mask {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
    }
    let consumed = offset + len;
    let frame = match opcode {
        0x1 | 0x0 => {
            // Text or continuation; fragmentation is reassembled by
            // the caller through `fin` handling below.
            let text = String::from_utf8(payload)
                .map_err(|_| "websocket text frame is not UTF-8".to_string())?;
            if fin {
                Frame::Text(text)
            } else {
                Frame::Text(format!("\u{1}fragment\u{1}{text}"))
            }
        }
        0x2 => return Err("binary websocket frames are not BiDi".to_string()),
        0x8 => Frame::Close,
        0x9 => Frame::Ping(payload),
        0xA => Frame::Pong,
        other => return Err(format!("unknown websocket opcode {other}")),
    };
    Ok(Some((frame, consumed)))
}

fn write_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut header = vec![0x80 | opcode];
    if payload.len() < 126 {
        header.push(payload.len() as u8);
    } else if payload.len() <= 0xffff {
        header.push(126);
        header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    stream.write_all(&header)?;
    stream.write_all(payload)?;
    stream.flush()
}

fn write_json(stream: &mut TcpStream, value: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    write_frame(stream, 0x1, text.as_bytes())
}

// ---------------------------------------------------------------------
// BiDi errors (spec error strings)
// ---------------------------------------------------------------------

#[derive(Debug)]
struct BiDiError {
    error: String,
    message: String,
}

impl BiDiError {
    fn new(error: &str, message: impl Into<String>) -> Self {
        Self {
            error: error.to_string(),
            message: message.into(),
        }
    }
    fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("invalid argument", message)
    }
    fn unsupported(message: impl Into<String>) -> Self {
        Self::new("unsupported operation", message)
    }
    fn no_such_frame(context: &str) -> Self {
        Self::new(
            "no such frame",
            format!("no browsing context with id {context:?}"),
        )
    }
}

impl From<WdError> for BiDiError {
    fn from(e: WdError) -> Self {
        // Map classic-only strings onto the BiDi vocabulary.
        // The session layer reports several BiDi existence
        // failures as classic "invalid argument" with the
        // precise name in the message ("no such paused
        // request …"); the spec error name is what clients
        // dispatch on (WPT network teardown catches only
        // NoSuchRequestException, B1), so map by message
        // prefix as well as by the classic error string.
        let error = match e.error {
            "no such window" | "no such browsing context" => {
                "no such frame"
            }
            "no such paused request" => "no such request",
            "no such data collector" => "no such network collector",
            "invalid argument" => {
                let message = e.message.as_str();
                if message.starts_with("no such paused request") {
                    "no such request"
                } else if message.starts_with("no such data collector") {
                    "no such network collector"
                } else if message.starts_with("no such intercept") {
                    "no such intercept"
                } else if message.starts_with("no such user context") {
                    "no such user context"
                } else if message.starts_with("no such screencast") {
                    "no such screencast"
                } else if message.starts_with("no such script") {
                    "no such script"
                } else {
                    "invalid argument"
                }
            }
            other => other,
        };
        Self::new(error, e.message)
    }
}

/// Per-command error-name refinement for network data
/// commands: an unknown collector is "no such network
/// collector" for removeDataCollector but "no such network
/// data" for getData/disownData (spec), and missing/disowned
/// collected data is always "no such network data".
/// Reject a continue*/fail command whose request is known
/// (from its blocked event) to be paused in a different
/// phase: invalid argument per spec. Unknown requests fall
/// through to the driver, which answers "no such request".
fn check_request_phase(
    conn: &Connection,
    params: &Value,
    allowed: &[&str],
) -> Result<(), BiDiError> {
    let Some(request) = params.get("request").and_then(|v| v.as_str())
    else {
        return Ok(());
    };
    let phase = conn
        .shared
        .lock()
        .unwrap()
        .request_phases
        .get(request)
        .cloned();
    if let Some(phase) = phase {
        if !allowed.contains(&phase.as_str()) {
            return Err(BiDiError::invalid_argument(format!(
                "request {request:?} is blocked in phase \
                 {phase:?}, not {}",
                allowed.join("/")
            )));
        }
    }
    Ok(())
}

fn remap_network_data_error(
    method: &str,
    params: &Value,
    error: BiDiError,
) -> BiDiError {
    if method == "network.getData" || method == "network.disownData" {
        let message = error.message.as_str();
        // The driver reports missing collected data with a
        // collector-flavoured message. When the client named
        // a collector explicitly, a non-existent collector
        // is "no such network collector"; otherwise the
        // missing thing is the data itself.
        let named_collector = params
            .get("collector")
            .and_then(|v| v.as_str())
            .is_some();
        if message.starts_with("no collected")
            || message.starts_with("data for this request was disowned")
            || (message.starts_with("no such data collector")
                && !named_collector)
        {
            return BiDiError::new("no such network data", error.message);
        }
    }
    error
}

type BiDiResult = Result<Value, BiDiError>;

// ---------------------------------------------------------------------
// Connection state + command dispatch
// ---------------------------------------------------------------------

/// One `session.subscribe` registration (B2, round 100%): the
/// event set plus its exact scope. `contexts`/`user_contexts`
/// are mutually exclusive; both `None` means global. Keeping
/// the scope per subscription (instead of one global filter)
/// is what makes subscribe/unsubscribe and event delivery
/// match the spec when several scopes coexist.
#[derive(Clone)]
struct Subscription {
    id: String,
    events: HashSet<String>,
    contexts: Option<HashSet<String>>,
    user_contexts: Option<HashSet<String>>,
}

/// Connection state shared with the blocking-command threads
/// (navigate/evaluate/...), so a thread that just produced
/// events can drain and push them *before* its command
/// response — `contextCreated` before `browsingContext.create`
/// returns, `realmCreated`/`log.entryAdded` before the
/// triggering navigate/evaluate returns (B2).
#[derive(Default)]
struct SharedConn {
    subscriptions: Vec<Subscription>,
    next_subscription: u64,
    event_cursor: u64,
    /// context id -> user context id, learned from every
    /// contexts() read and contextCreated event; used to
    /// scope events by user context without a session command
    /// (which would queue behind a paused intercept).
    context_user: HashMap<String, String>,
    /// context id -> parent context id (child frames), learned
    /// from contexts() reads and contextCreated events; a
    /// subscription scoped to a context receives its
    /// descendants' events. Entries survive destruction (ids
    /// are never reused) so contextDestroyed still matches.
    context_parent: HashMap<String, String>,
    /// Synthetic events queued by session.subscribe for
    /// contexts/realms that already exist (spec subscribe
    /// steps), drained by the next push_events.
    pending_events: Vec<(String, Value)>,
    /// Events already drained from the session but not yet
    /// delivered because no subscription matched them at
    /// drain time (round 9). The BiDi event buffer: an event
    /// that occurs before subscribing, or outside a narrow
    /// subscription's scope, is delivered when a later
    /// subscription matches it — never silently dropped.
    /// Enriched once at drain time (realm generations and
    /// request phases are stateful), capped oldest-first.
    buffered_events: std::collections::VecDeque<(String, Value)>,
    /// context id -> document generation for realm ids. A new
    /// document (realmCreated / page-initiated historyUpdated)
    /// bumps it, so realm ids change across navigations while
    /// the realmCreated event and script.getRealms agree.
    realm_gen: HashMap<String, u64>,
    /// clientWindow -> (state, x, y, width, height,
    /// normal-rect) headless window model: maximized/
    /// fullscreen really resize the viewport to the screen
    /// size, normal restores the previous rect.
    client_windows:
        HashMap<String, (String, i64, i64, i64, i64, (i64, i64, i64, i64))>,
    /// Blocked request id -> intercept phase, learned from
    /// the network events themselves (enrich_event sees every
    /// event before subscription filtering); lets continue*/
    /// reject a wrong-phase request as invalid argument
    /// instead of silently resuming it.
    request_phases: HashMap<String, String>,
}

#[derive(Clone)]
struct Connection {
    server: Arc<Server>,
    session_id: Option<String>,
    shared: Arc<std::sync::Mutex<SharedConn>>,
    host: Option<String>,
    /// Active screencasts (round 5k; round 100% C1 adds jpeg
    /// frames + a Motion-JPEG AVI file). Shared across
    /// connection clones; frames are pushed by the serve loop.
    screencasts: Arc<std::sync::Mutex<HashMap<String, ScreencastState>>>,
    next_screencast: u64,
    pending_screencast_frames: Vec<(String, String, String)>,
    /// Channel-queue drain in flight (round 7): the drain runs
    /// on its own thread because its evaluate queues on the
    /// session thread, which may be blocked in a paused
    /// intercept — blocking the serve loop there would stop it
    /// reading the very continue/provide that unblocks it.
    channel_draining: Arc<std::sync::atomic::AtomicBool>,
    /// Serializes event drains (serve loop vs blocking-command
    /// threads) so one event is never pushed twice (B2).
    event_drain: Arc<std::sync::Mutex<()>>,
}

fn frame_hash(frame: &str) -> u64 {
    // FNV-1a over the base64 frame; only change detection.
    let mut hash = 0xcbf29ce484222325u64;
    for byte in frame.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl Connection {
    fn require_session(&self) -> Result<&str, BiDiError> {
        self.session_id.as_deref().ok_or_else(|| {
            BiDiError::new(
                "invalid session id",
                "no session bound to this BiDi connection; \
                 call session.new first",
            )
        })
    }

    fn command(&self, op: Op) -> BiDiResult {
        let id = self.require_session()?;
        self.server
            .session_command(id, op)
            .map_err(BiDiError::from)
    }

    fn contexts(&self) -> Result<Vec<Value>, BiDiError> {
        let items = match self.command(Op::BiDiContexts)? {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        {
            let mut shared = self.shared.lock().unwrap();
            for item in &items {
                if let (Some(context), Some(user)) = (
                    item.get("context").and_then(|v| v.as_str()),
                    item.get("userContext").and_then(|v| v.as_str()),
                ) {
                    shared
                        .context_user
                        .insert(context.to_string(), user.to_string());
                }
                if let (Some(context), Some(parent)) = (
                    item.get("context").and_then(|v| v.as_str()),
                    item.get("parent").and_then(|v| v.as_str()),
                ) {
                    shared
                        .context_parent
                        .insert(context.to_string(), parent.to_string());
                }
            }
        }
        Ok(items)
    }

    fn is_subscribed(&self, event: &str) -> bool {
        self.shared
            .lock()
            .unwrap()
            .subscriptions
            .iter()
            .any(|sub| sub.events.contains(event))
    }

    fn has_subscriptions(&self) -> bool {
        !self.shared.lock().unwrap().subscriptions.is_empty()
    }

    fn realm_for(&self, context: &str) -> String {
        let generation = self
            .shared
            .lock()
            .unwrap()
            .realm_gen
            .get(context)
            .copied()
            .unwrap_or(0);
        format!("realm:{context}:{generation}")
    }

    fn user_context_ids(&self) -> Result<HashSet<String>, BiDiError> {
        Ok(self
            .command(Op::BiDiGetUserContexts)?
            .get("userContexts")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        item.get("userContext")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn current_context(&self) -> Result<String, BiDiError> {
        let contexts = self.contexts()?;
        for context in &contexts {
            if context.get("current").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(id) = context.get("context").and_then(|v| v.as_str()) {
                    return Ok(id.to_string());
                }
            }
        }
        contexts
            .first()
            .and_then(|c| c.get("context"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| BiDiError::no_such_frame("<none>"))
    }

    /// Strict `context` resolution (B1): a present non-string
    /// is invalid argument (never silently the current
    /// context), an unknown string is no such frame, and a
    /// missing context is invalid argument — every command
    /// that resolves through here requires the parameter.
    fn resolve_context(&self, params: &Value) -> Result<String, BiDiError> {
        let context = match params.get("context") {
            Some(Value::String(context)) => context.as_str(),
            Some(_) => {
                return Err(BiDiError::invalid_argument(
                    "\"context\" must be a string",
                ))
            }
            None => {
                return Err(BiDiError::invalid_argument(
                    "missing required \"context\" parameter",
                ))
            }
        };
        // While a user prompt is open the session thread is
        // frozen and contexts() fails with unexpected alert
        // open; a context this connection has already seen
        // (getTree/contextCreated) is still known, which is
        // what lets handleUserPrompt reach the prompt.
        let known = match self.contexts() {
            Ok(contexts) => contexts
                .iter()
                .any(|c| c.get("context").and_then(|v| v.as_str()) == Some(context)),
            Err(error) if error.error == "unexpected alert open" => {
                let shared = self.shared.lock().unwrap();
                shared.context_user.contains_key(context)
                    || shared.context_parent.contains_key(context)
            }
            Err(error) => return Err(error),
        };
        if known {
            Ok(context.to_string())
        } else {
            Err(BiDiError::no_such_frame(context))
        }
    }

    /// Validate `contexts`/`userContexts` scope parameters
    /// (B1): types, non-empty, mutually exclusive, and every
    /// entry must exist (no such frame / no such user
    /// context, with the spec error names).
    fn validate_contexts_param(&self, params: &Value) -> Result<(), BiDiError> {
        let contexts = scope_list(params, "contexts")?;
        let users = scope_list(params, "userContexts")?;
        if contexts.is_some() && users.is_some() {
            return Err(BiDiError::invalid_argument(
                "\"contexts\" and \"userContexts\" are mutually exclusive",
            ));
        }
        if let Some(contexts) = contexts {
            let known: HashSet<String> = self
                .contexts()?
                .iter()
                .filter_map(|c| {
                    c.get("context")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .collect();
            for context in &contexts {
                if !known.contains(context) {
                    return Err(BiDiError::no_such_frame(context));
                }
            }
        }
        if let Some(users) = users {
            let known = self.user_context_ids()?;
            for user in &users {
                if !known.contains(user) {
                    return Err(BiDiError::new(
                        "no such user context",
                        format!("no such user context {user:?}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn str_param<'a>(params: &'a Value, key: &str) -> Result<&'a str, BiDiError> {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| BiDiError::invalid_argument(format!("missing string parameter {key:?}")))
}

fn string_list_param(params: &Value, key: &str) -> Vec<String> {
    params
        .get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------
// Strict parameter validation (B1, round 100%).
//
// Every BiDi command validates the *shape* of its parameters
// before any unsupported-operation or existence check, so a
// malformed call is `invalid argument` exactly as the spec's
// CDDL types require — never silently ignored, defaulted, or
// coerced. The helpers below are the vocabulary; the
// per-command schemas live in `validate_params`.
// ---------------------------------------------------------------------

const MAX_SAFE_INT: i64 = 9007199254740991;

fn invalid(message: impl Into<String>) -> BiDiError {
    BiDiError::invalid_argument(message)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `contexts`/`userContexts` scope list: absent -> None;
/// present must be a non-empty array of strings.
fn scope_list(
    params: &Value,
    key: &str,
) -> Result<Option<Vec<String>>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(invalid(format!(
                    "\"{key}\" must not be an empty array"
                )));
            }
            let mut out = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(text) => out.push(text.to_string()),
                    None => {
                        return Err(invalid(format!(
                            "\"{key}\" entries must be strings, got {}",
                            type_name(item)
                        )))
                    }
                }
            }
            Ok(Some(out))
        }
        Some(other) => Err(invalid(format!(
            "\"{key}\" must be an array of strings, got {}",
            type_name(other)
        ))),
    }
}

fn req_object<'a>(
    params: &'a Value,
    key: &str,
) -> Result<&'a serde_json::Map<String, Value>, BiDiError> {
    params
        .get(key)
        .and_then(|v| v.as_object())
        .ok_or_else(|| invalid(format!("\"{key}\" must be an object")))
}

fn opt_object<'a>(
    params: &'a Value,
    key: &str,
) -> Result<Option<&'a serde_json::Map<String, Value>>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_object()
            .map(Some)
            .ok_or_else(|| invalid(format!("\"{key}\" must be an object"))),
    }
}

fn opt_nullable_object<'a>(
    params: &'a Value,
    key: &str,
) -> Result<Option<&'a serde_json::Map<String, Value>>, BiDiError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_object()
            .map(Some)
            .ok_or_else(|| {
                invalid(format!("\"{key}\" must be an object or null"))
            }),
    }
}

fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, BiDiError> {
    str_param(params, key)
}

fn opt_str<'a>(
    params: &'a Value,
    key: &str,
) -> Result<Option<&'a str>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(other) => Err(invalid(format!(
            "\"{key}\" must be a string, got {}",
            type_name(other)
        ))),
    }
}

fn opt_nullable_str<'a>(
    params: &'a Value,
    key: &str,
) -> Result<Option<&'a str>, BiDiError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(other) => Err(invalid(format!(
            "\"{key}\" must be a string or null, got {}",
            type_name(other)
        ))),
    }
}

fn opt_bool(params: &Value, key: &str) -> Result<Option<bool>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(other) => Err(invalid(format!(
            "\"{key}\" must be a boolean, got {}",
            type_name(other)
        ))),
    }
}

fn req_bool(params: &Value, key: &str) -> Result<bool, BiDiError> {
    opt_bool(params, key)?
        .ok_or_else(|| invalid(format!("missing required \"{key}\" parameter")))
}

fn opt_num(params: &Value, key: &str) -> Result<Option<f64>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| invalid(format!("\"{key}\" must be a number"))),
    }
}

/// Integer-valued number within the JS safe-integer range.
fn int_value(value: &Value, key: &str) -> Result<i64, BiDiError> {
    let number = value
        .as_f64()
        .ok_or_else(|| invalid(format!("\"{key}\" must be a number")))?;
    if number.fract() != 0.0
        || number < -MAX_SAFE_INT as f64
        || number > MAX_SAFE_INT as f64
    {
        return Err(invalid(format!(
            "\"{key}\" must be an integer in the safe-integer range"
        )));
    }
    Ok(number as i64)
}

fn opt_int(params: &Value, key: &str) -> Result<Option<i64>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(value) => int_value(value, key).map(Some),
    }
}

fn opt_uint(params: &Value, key: &str) -> Result<Option<i64>, BiDiError> {
    match opt_int(params, key)? {
        Some(value) if value < 0 => {
            Err(invalid(format!("\"{key}\" must not be negative")))
        }
        other => Ok(other),
    }
}

fn opt_enum<'a>(
    params: &'a Value,
    key: &str,
    allowed: &[&str],
) -> Result<Option<&'a str>, BiDiError> {
    match opt_str(params, key)? {
        None => Ok(None),
        Some(text) if allowed.contains(&text) => Ok(Some(text)),
        Some(text) => Err(invalid(format!(
            "\"{key}\" must be one of {}, got {text:?}",
            allowed.join("/")
        ))),
    }
}

fn req_enum<'a>(
    params: &'a Value,
    key: &str,
    allowed: &[&str],
) -> Result<&'a str, BiDiError> {
    opt_enum(params, key, allowed)?
        .ok_or_else(|| invalid(format!("missing required \"{key}\" parameter")))
}

fn opt_array<'a>(
    params: &'a Value,
    key: &str,
) -> Result<Option<&'a Vec<Value>>, BiDiError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::Array(items)) => Ok(Some(items)),
        Some(other) => Err(invalid(format!(
            "\"{key}\" must be an array, got {}",
            type_name(other)
        ))),
    }
}

fn req_array<'a>(
    params: &'a Value,
    key: &str,
) -> Result<&'a Vec<Value>, BiDiError> {
    opt_array(params, key)?
        .ok_or_else(|| invalid(format!("missing required \"{key}\" parameter")))
}

fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            format!("{scheme}://{authority}")
        }
        None => "null".to_string(),
    }
}

pub fn realm_id(context: &str) -> String {
    format!("realm:{context}")
}

fn context_from_realm(realm: &str) -> Option<String> {
    let rest = realm.strip_prefix("realm:")?;
    // Generation form realm:{context}:{generation}; the legacy
    // realm:{context} form is still accepted.
    if let Some((context, generation)) = rest.rsplit_once(':') {
        if !context.is_empty()
            && !generation.is_empty()
            && generation.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(context.to_string());
        }
    }
    Some(rest.to_string())
}

// ---------------------------------------------------------------------
// script remote values
// ---------------------------------------------------------------------

/// JS serializer producing BiDi remote values in-page (nested types
/// survive; nodes come back as `{type:"node","__node":<element ref>}`
/// for the Rust side to turn into sharedId/handle).
const SERIALIZER_JS: &str = r#"
// domDepth: null = no serializationOptions were sent (shallow
// node, no children expansion); -1 = unlimited DOM expansion;
// >=0 = remaining DOM levels. shadow: "none" | "open"
// (includeShadowTree "none" | "open" | "all"; closed roots
// are reached through the engine's privileged helper).
// ids: per-serialization identity map for internalId — an
// object that occurs more than once gets the same internalId
// on every occurrence (retroactively on the first).
const __rapidonHandle = (v) => {
  const store = window.__rapidon_bidi_handles ||
    (window.__rapidon_bidi_handles = {});
  const reverse = window.__rapidon_bidi_handle_ids ||
    (window.__rapidon_bidi_handle_ids = new Map());
  let id = reverse.get(v);
  if (!id || store[id] !== v) {
    window.__rapidon_handle_next =
      (window.__rapidon_handle_next || 0) + 1;
    id = "handle-" + window.__rapidon_handle_next;
    store[id] = v;
    reverse.set(v, id);
  }
  return id;
};
// Serialization is driver code: pristine intrinsics swapped in
// for the outermost call (the client's expression/function runs
// with the page's own built-ins), restored afterwards. The
// counter keeps recursive calls from restoring early.
let __rapidonSerDepth = 0;
const __rapidonSer = (v, depth, seen, domDepth, shadow, ids) => {
  if (__rapidonSerDepth++ === 0 &&
      window.__rapidon_swap_intrinsics)
    window.__rapidon_swap_intrinsics(true);
  try {
    return __rapidonSerInner(v, depth, seen, domDepth, shadow, ids);
  } finally {
    if (--__rapidonSerDepth === 0 &&
        window.__rapidon_swap_intrinsics)
      window.__rapidon_swap_intrinsics(false);
  }
};
const __rapidonSerInner = (v, depth, seen, domDepth, shadow, ids) => {
  if (!ids) ids = new Map();
  const finish = (out) => {
    // Register identity for duplicated-object internalId and
    // a retained handle (the Rust side keeps the handle only
    // on the ownership root, strips it elsewhere).
    if ((typeof v === "object" && v !== null) ||
        typeof v === "function" || typeof v === "symbol") {
      const prior = ids.get(v);
      if (prior) {
        if (!prior.internalId) {
          window.__rapidon_internal_next =
            (window.__rapidon_internal_next || 0) + 1;
          prior.internalId =
            "internal-" + window.__rapidon_internal_next;
        }
        out.internalId = prior.internalId;
      } else {
        ids.set(v, out);
      }
      out.__handle = __rapidonHandle(v);
    }
    return out;
  };
  if (v === undefined) return {type: "undefined"};
  if (v === null) return {type: "null"};
  const t = typeof v;
  if (t === "boolean" || t === "string") return {type: t, value: v};
  if (t === "number") {
    if (Number.isNaN(v)) return {type: "number", value: "NaN"};
    if (v === Infinity) return {type: "number", value: "Infinity"};
    if (v === -Infinity) return {type: "number", value: "-Infinity"};
    if (Object.is(v, -0)) return {type: "number", value: "-0"};
    return {type: "number", value: v};
  }
  if (t === "bigint") return {type: "bigint", value: String(v)};
  if (t === "symbol") return finish({type: "symbol"});
  if (t === "function") return finish({type: "function"});
  const __cid = (typeof window.__obscura_contextIdForWindow ===
      "function")
    ? window.__obscura_contextIdForWindow(v) : -1;
  if (__cid >= 0)
    return finish({type: "windowproxy", __windowContext: __cid});
  if (v && typeof v === "object" && v._isWindowProxy && v._id)
    return finish({type: "windowproxy",
      __rapidon_window_proxy: v._id});
  if (v && typeof v === "object" && typeof v.nodeType === "number") {
    // Optional string properties are omitted when null:
    // present-but-null fails the spec shape (WPT client
    // asserts isinstance str for any present key).
    const props = {
      nodeType: v.nodeType,
      childNodeCount: v.childNodes ? v.childNodes.length : 0};
    if (v.nodeName) props.nodeName = v.nodeName;
    if (v.localName) props.localName = v.localName;
    if (v.namespaceURI) props.namespaceURI = v.namespaceURI;
    if (v.nodeValue !== null && v.nodeValue !== undefined)
      props.nodeValue = v.nodeValue;
    if (v.nodeType === 11 && v.mode) props.mode = v.mode;
    // attributes is a name->value map (spec NodeProperties),
    // present for element nodes even without
    // serializationOptions (WPT locateNodes/result_node).
    if (v.attributes) {
      // Null-prototype map: an attribute literally named
      // "__proto__" must survive as a key.
      props.attributes = Object.create(null);
      for (const a of Array.from(v.attributes)) {
        props.attributes[a.name] = a.value;
      }
    }
    // A shadow root's own children are governed by
    // includeShadowTree, not maxDomDepth alone: default/none
    // never expands them, open expands open roots, all
    // expands both (WPT serialization_options).
    const isShadowRoot = v.nodeType === 11 && !!v.mode;
    const shadowChildrenAllowed = !isShadowRoot ||
      shadow === "all" ||
      (shadow === "open" && v.mode === "open");
    if (shadowChildrenAllowed &&
        domDepth !== null && domDepth !== undefined &&
        domDepth !== 0) {
      const next = domDepth < 0 ? -1 : domDepth - 1;
      props.children = Array.from(v.childNodes || []).map(
        (c) => __rapidonSer(c, depth, seen, next, shadow, ids));
    }
    // shadowRoot is always present: the root as a node remote
    // value, otherwise null. WebDriver is privileged over
    // page JS, so a closed root is surfaced through the
    // engine helper (el.shadowRoot stays null for the page);
    // its children expand only under includeShadowTree
    // "all" (open roots also under "open").
    let __sr = null;
    try {
      __sr = v.shadowRoot ||
        ((typeof window.__obscura_shadowRootForHost === "function")
          ? window.__obscura_shadowRootForHost(v) : null);
    } catch (e) { __sr = null; }
    if (__sr) {
      const expand = (shadow === "all" ||
          (shadow === "open" && __sr.mode === "open")) &&
        domDepth !== null && domDepth !== undefined &&
        domDepth !== 0;
      // The shadow tree does not consume a DOM depth level
      // of its host (maxDomDepth 1 still shows shadow
      // children under open/all).
      const rootDepth = expand ? domDepth : 0;
      props.shadowRoot = __rapidonSer(
        __sr, depth, seen, rootDepth, shadow, ids);
    } else {
      props.shadowRoot = null;
    }
    // Register every node (document/text/attribute/…) in the
    // engine element registry so sharedId resolves for
    // startNodes/setFiles/clip, not only for elements.
    const nodeRef = (typeof __rapidon_reg === "function")
      ? {"element-6066-11e4-a52e-4f735466cecf": __rapidon_reg(v)}
      : v;
    return finish({type: "node", __node: nodeRef, value: props});
  }
  if (v instanceof Date) {
    return finish({type: "date",
      value: Number.isNaN(v.getTime()) ? "Invalid Date"
                                       : v.toISOString()});
  }
  if (v instanceof RegExp) return finish({type: "regexp",
    value: {pattern: v.source, flags: v.flags}});
  if (v instanceof Error) return finish({type: "error",
    value: {name: v.name, message: v.message}});
  if (typeof Promise !== "undefined" && v instanceof Promise)
    return finish({type: "promise"});
  if (v instanceof ArrayBuffer) return finish({type: "arraybuffer"});
  if (ArrayBuffer.isView(v)) return finish({type: "typedarray"});
  if (typeof WeakMap !== "undefined" && v instanceof WeakMap)
    return finish({type: "weakmap"});
  if (typeof WeakSet !== "undefined" && v instanceof WeakSet)
    return finish({type: "weakset"});
  const tag = v[Symbol.toStringTag];
  if (tag === "Generator" || tag === "AsyncGenerator")
    return finish({type: "generator"});
  const kind = v instanceof Map ? "map"
    : v instanceof Set ? "set"
    : (typeof NodeList !== "undefined" && v instanceof NodeList) ||
        tag === "NodeList"
      ? "nodelist"
    : (typeof HTMLCollection !== "undefined" &&
       v instanceof HTMLCollection) || tag === "HTMLCollection"
      ? "htmlcollection"
    : Array.isArray(v) ? "array"
    : "object";
  if (depth <= 0) return finish({type: kind});
  if (seen.has(v)) return finish({type: kind, value: []});
  seen.add(v);
  let out;
  if (kind === "array" || kind === "nodelist" ||
      kind === "htmlcollection") {
    out = {type: kind,
      value: Array.from(v).map(
        (item) => __rapidonSer(item, depth - 1, seen, domDepth,
                               shadow, ids))};
  } else if (kind === "map") {
    // String keys stay plain strings in the pair (spec);
    // other keys are remote values.
    out = {type: "map", value: Array.from(v.entries()).map(
      ([k, val]) => [
        typeof k === "string" ? k
          : __rapidonSer(k, depth - 1, seen, domDepth, shadow, ids),
        __rapidonSer(val, depth - 1, seen, domDepth, shadow, ids)])};
  } else if (kind === "set") {
    out = {type: "set", value: Array.from(v.values()).map(
      (item) => __rapidonSer(item, depth - 1, seen, domDepth,
                             shadow, ids))};
  } else {
    out = {type: "object", value: Object.keys(v).map(
      (k) => [k, __rapidonSer(v[k], depth - 1, seen, domDepth,
                              shadow, ids)])};
  }
  seen.delete(v);
  return finish(out);
};
const __rapidonException = (e) => {
  // exceptionDetails.exception is the thrown value itself,
  // serialized; text is String(e) with the spec fallbacks.
  let text;
  try { text = String(e); } catch (_) { text = "Error"; }
  let serialized;
  try {
    serialized = __rapidonSer(e, 20, new Set(), null, "none");
  } catch (_) {
    serialized = {type: "error",
      value: {name: "Error", message: text}};
  }
  return {__bidi_exception: {
    name: (e && e.name) || "Error",
    message: (e && e.message) || text,
    text: text,
    stack: (e && e.stack) || "",
    exception: serialized}};
};
"#;

/// JS reviver turning sentinel-encoded local values back into JS
/// values (arguments to callFunction / preload scripts).
const REVIVER_JS: &str = r#"
// Reviving local values is driver code (pristine intrinsics);
// the client's function then runs with the page's built-ins.
let __rapidonRevDepth = 0;
const __rapidonRev = (v) => {
  if (__rapidonRevDepth++ === 0 &&
      window.__rapidon_swap_intrinsics)
    window.__rapidon_swap_intrinsics(true);
  try {
    return __rapidonRevInner(v);
  } finally {
    if (--__rapidonRevDepth === 0 &&
        window.__rapidon_swap_intrinsics)
      window.__rapidon_swap_intrinsics(false);
  }
};
const __rapidonRevInner = (v) => {
  if (!v || typeof v !== "object" || !("__bidi" in v)) return v;
  const local = v.__bidi;
  switch (local.type) {
    case "undefined": return undefined;
    case "null": return null;
    case "string": case "boolean": return local.value;
    case "number":
      if (local.value === "NaN") return NaN;
      if (local.value === "Infinity") return Infinity;
      if (local.value === "-Infinity") return -Infinity;
      if (local.value === "-0") return -0;
      return local.value;
    case "bigint": return BigInt(local.value);
    case "date": return new Date(local.value);
    case "regexp": return new RegExp(local.value.pattern, local.value.flags);
    case "array": return local.value.map(__rapidonRev);
    case "object": {
      const out = {};
      for (const [k, val] of local.value) out[k] = __rapidonRev(val);
      return out;
    }
    case "map": return new Map(local.value.map(
      ([k, val]) => [__rapidonRev(k), __rapidonRev(val)]));
    case "set": return new Set(local.value.map(__rapidonRev));
    case "node": case "sharedReference":
    case "windowproxy": return v.__node;
    case "handle": {
      const store = window.__rapidon_bidi_handles || {};
      if (!(local.value in store)) {
        const e = new Error("no such handle: " + local.value);
        e.__rapidon_no_such_handle = local.value;
        throw e;
      }
      return store[local.value];
    }
    case "channel": {
      // script channel (round 7): sendMessage queues the
      // serialized value on the document; the BiDi serve loop
      // drains the queue into script.message events while the
      // client is subscribed. The queue lives on window, so a
      // message sent before navigation is delivered from the
      // document that sent it or not at all (never invented).
      const ch = local.value || {};
      // The channel value is callable (WPT calls
      // `channel(message)` directly); sendMessage is the
      // same function under its spec name.
      const send = (msg) => {
        const q = window.__rapidonChannelQueue ||
          (window.__rapidonChannelQueue = []);
        q.push({channel: ch.channel,
                data: __rapidonSer(msg,
                  ch.__depth === undefined ? 20 : ch.__depth,
                  new Set(),
                  ch.__domDepth === undefined ? null : ch.__domDepth,
                  ch.__shadow || "none")});
        if (q.length > 500) q.splice(0, q.length - 500);
      };
      send.sendMessage = send;
      return send;
    }
    default: return undefined;
  }
};
"#;

/// Encode a BiDi local value as a driver script argument (sentinel
/// object; node/shared references become real element references).
fn encode_local_value(value: &Value) -> Result<Value, BiDiError> {
    // A bare remote reference {handle: "…"} / {sharedId: "…"}
    // (no type) is a valid argument (script.RemoteReference),
    // and a full remote value carrying a retained handle
    // resolves through the handle store, not by value.
    if let Some(handle) = value.get("handle").and_then(|v| v.as_str()) {
        if value.get("type").is_none() || handle.starts_with("handle-") {
            return Ok(json!({
                "__bidi": {"type": "handle", "value": handle},
            }));
        }
    }
    if value.get("type").is_none() {
        if let Some(shared) =
            value.get("sharedId").and_then(|v| v.as_str())
        {
            let key = if shared.starts_with("shadow-") {
                rapidon_engine::SHADOW_KEY
            } else {
                rapidon_engine::ELEMENT_KEY
            };
            return Ok(json!({
                "__bidi": {"type": "sharedReference"},
                "__node": {key: shared},
            }));
        }
    }
    let kind = value
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BiDiError::invalid_argument("local value requires \"type\""))?;
    match kind {
        "undefined" | "null" | "string" | "boolean" | "number" | "bigint"
        | "date" | "regexp" => Ok(json!({"__bidi": value})),
        "array" | "set" => {
            let items = value
                .get("value")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(format!("{kind} local value requires array \"value\""))
                })?;
            let encoded: Result<Vec<Value>, BiDiError> =
                items.iter().map(encode_local_value).collect();
            Ok(json!({"__bidi": {"type": kind, "value": encoded?}}))
        }
        "object" | "map" => {
            let pairs = value
                .get("value")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(format!("{kind} local value requires array \"value\""))
                })?;
            let mut encoded = Vec::new();
            for pair in pairs {
                let pair = pair.as_array().ok_or_else(|| {
                    BiDiError::invalid_argument("object/map entries must be [key, value] pairs")
                })?;
                if pair.len() != 2 {
                    return Err(BiDiError::invalid_argument(
                        "object/map entries must be [key, value] pairs",
                    ));
                }
                // String keys stay strings; remote-value keys encode.
                let key = if pair[0].is_string() {
                    pair[0].clone()
                } else {
                    encode_local_value(&pair[0])?
                };
                encoded.push(json!([key, encode_local_value(&pair[1])?]));
            }
            Ok(json!({"__bidi": {"type": kind, "value": encoded}}))
        }
        "windowproxy" => {
            // The context id crosses to the driver as a W3C
            // window/frame reference; translate_input_refs
            // resolves it against the executing context.
            let context = value
                .get("value")
                .and_then(|v| v.get("context"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "windowproxy local value requires \
                         value.context",
                    )
                })?;
            let key = if crate::parse_child_context_id(context)
                .is_some()
            {
                rapidon_engine::FRAME_KEY
            } else {
                rapidon_engine::WINDOW_KEY
            };
            Ok(json!({
                "__bidi": {"type": "windowproxy"},
                "__node": {key: context},
            }))
        }
        "node" | "sharedReference" => {
            if let Some(shared) =
                value.get("sharedId").and_then(|v| v.as_str())
            {
                let key = if shared.starts_with("shadow-") {
                    rapidon_engine::SHADOW_KEY
                } else {
                    rapidon_engine::ELEMENT_KEY
                };
                return Ok(json!({
                    "__bidi": {"type": kind},
                    "__node": {key: shared},
                }));
            }
            if let Some(handle) =
                value.get("handle").and_then(|v| v.as_str())
            {
                // Node handles are the sharedId itself (see
                // finish_remote_value), unless the handle came
                // from the retained-object store.
                if handle.starts_with("handle-") {
                    return Ok(json!({
                        "__bidi": {"type": "handle", "value": handle},
                    }));
                }
                let key = if handle.starts_with("shadow-") {
                    rapidon_engine::SHADOW_KEY
                } else {
                    rapidon_engine::ELEMENT_KEY
                };
                return Ok(json!({
                    "__bidi": {"type": kind},
                    "__node": {key: handle},
                }));
            }
            Err(BiDiError::invalid_argument(format!(
                "{kind} local value requires \"sharedId\" or \"handle\""
            )))
        }
        "channel" => {
            // {type:"channel", value:{channel, serializationOptions?}}
            let channel_value = value.get("value").cloned().unwrap_or(json!({}));
            let channel = channel_value
                .get("channel")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "channel local value requires value.channel",
                    )
                })?
                .to_string();
            let options = serialization_options(&json!({
                "serializationOptions":
                    channel_value.get("serializationOptions").cloned()
                        .unwrap_or(Value::Null),
            }))?;
            Ok(json!({"__bidi": {"type": "channel", "value": {
                "channel": channel,
                "__depth": options.depth,
                "__domDepth": options.dom_depth,
                "__shadow": options.shadow,
            }}}))
        }
        other => Err(BiDiError::invalid_argument(format!(
            "unknown local value type {other:?}"
        ))),
    }
}

/// Collect retained-handle references inside a local value
/// (bare {handle}, remote values carrying a handle, nested
/// in array/object/map/set pairs).
fn collect_handle_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(handle) =
                map.get("handle").and_then(|v| v.as_str())
            {
                if map.get("type").is_none()
                    || handle.starts_with("handle-")
                {
                    out.push(handle.to_string());
                    return;
                }
            }
            for child in map.values() {
                collect_handle_refs(child, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_handle_refs(child, out);
            }
        }
        _ => {}
    }
}

/// Verify retained handles exist in the target context
/// before callFunction runs: an unknown handle is the spec
/// "no such handle" error, not an exception result.
fn probe_handles(
    conn: &Connection,
    context: &str,
    params: &Value,
) -> Result<(), BiDiError> {
    let mut handles = Vec::new();
    if let Some(this) = params.get("this") {
        collect_handle_refs(this, &mut handles);
    }
    if let Some(arguments) =
        params.get("arguments").and_then(|v| v.as_array())
    {
        for argument in arguments {
            collect_handle_refs(argument, &mut handles);
        }
    }
    if handles.is_empty() {
        return Ok(());
    }
    let missing = eval_in(
        conn,
        context,
        "const store = window.__rapidon_bidi_handles || {}; \
         for (const id of arguments[0]) { \
           if (!(id in store)) return id; } \
         return null;",
        json!([handles]),
    )?;
    if let Some(id) = missing.as_str() {
        return Err(BiDiError::new(
            "no such handle",
            format!("no such handle {id:?}"),
        ));
    }
    Ok(())
}

/// Post-process a serializer result: element refs become
/// sharedId, window markers get the context id, and the
/// retained-object handle is kept only on the ownership
/// root (resultOwnership "root"); nested values never carry
/// a handle.
fn finish_remote_value(
    value: &mut Value,
    context: &str,
    ownership_root: bool,
) {
    fn inner(value: &mut Value, context: &str, is_root: bool) {
        match value {
            Value::Object(map) => {
                let retained = map.remove("__handle");
                if let Some(context_id) =
                    map.remove("__windowContext")
                {
                    // Numeric context in the owning window's
                    // tree: 0 is the top-level context.
                    let owner =
                        crate::parse_child_context_id(context)
                            .map(|(handle, _)| handle.to_string())
                            .unwrap_or_else(|| context.to_string());
                    let target = match context_id.as_u64() {
                        Some(0) | None => owner,
                        Some(id) => crate::child_context_id(
                            &owner,
                            id as u32,
                        ),
                    };
                    map.insert(
                        "value".to_string(),
                        json!({"context": target}),
                    );
                    if is_root {
                        map.insert(
                            "handle".to_string(),
                            json!(target),
                        );
                    }
                } else if let Some(handle) =
                    map.remove("__windowHandle")
                {
                    map.insert(
                        "value".to_string(),
                        json!({"context": handle}),
                    );
                    if is_root {
                        map.insert("handle".to_string(), handle);
                    }
                } else if map.get("__window").and_then(|v| v.as_bool())
                    == Some(true)
                {
                    map.remove("__window");
                    map.insert(
                        "value".to_string(),
                        json!({"context": context}),
                    );
                    if is_root {
                        map.insert(
                            "handle".to_string(),
                            json!(context),
                        );
                    }
                } else if let Some(node) = map.remove("__node") {
                    if let Some(id) = node
                        .get(rapidon_engine::ELEMENT_KEY)
                        .or_else(|| node.get(rapidon_engine::SHADOW_KEY))
                        .and_then(|v| v.as_str())
                    {
                        map.insert(
                            "sharedId".to_string(),
                            json!(id),
                        );
                        if is_root {
                            map.insert(
                                "handle".to_string(),
                                json!(id),
                            );
                        }
                    }
                } else if is_root {
                    if let Some(handle) = retained {
                        map.insert("handle".to_string(), handle);
                    }
                }
                for child in map.values_mut() {
                    inner(child, context, false);
                }
            }
            Value::Array(items) => {
                for child in items {
                    inner(child, context, false);
                }
            }
            _ => {}
        }
    }
    inner(value, context, ownership_root);
}

fn evaluation_result(
    raw: Value,
    context: &str,
    ownership_root: bool,
) -> Value {
    evaluation_result_realm(raw, context, ownership_root, None)
}

fn evaluation_result_realm(
    raw: Value,
    context: &str,
    ownership_root: bool,
    realm: Option<String>,
) -> Value {
    let realm = realm.unwrap_or_else(|| realm_id(context));
    if let Some(exception) = raw.get("__bidi_exception") {
        let name = exception
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Error");
        let message = exception
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let stack = exception
            .get("stack")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let frames: Vec<Value> = stack
            .lines()
            .skip(1)
            .take(20)
            .map(|line| {
                json!({
                    "functionName": line.trim(),
                    "url": "",
                    "lineNumber": 0,
                    "columnNumber": 0,
                })
            })
            .collect();
        let text = exception
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{name}: {message}"));
        let mut thrown = exception
            .get("exception")
            .cloned()
            .unwrap_or_else(|| {
                json!({"type": "error",
                       "value": {"name": name, "message": message}})
            });
        finish_remote_value(&mut thrown, context, false);
        return json!({
            "type": "exception",
            "realm": realm,
            "exceptionDetails": {
                "text": text,
                "lineNumber": 0,
                "columnNumber": 0,
                "stackTrace": {"callFrames": frames},
                "exception": thrown,
            },
        });
    }
    let mut result = raw;
    finish_remote_value(&mut result, context, ownership_root);
    json!({
        "type": "success",
        "realm": realm,
        "result": result,
    })
}

/// Parsed `serializationOptions` (round 7). Without the option
/// object at all, nodes keep the legacy shallow shape
/// (`dom_depth: None`); once the client sends options, the spec
/// defaults apply: `maxDomDepth` absent/null = unlimited DOM
/// expansion (children + attributes), `includeShadowTree:
/// "open"` expands open shadow roots and `"all"` also closed
/// ones (reached through the engine's privileged helper, as
/// WebDriver may; page JS still sees `el.shadowRoot` null).
struct SerOptions {
    depth: i64,
    dom_depth: Option<i64>,
    shadow: &'static str,
}

impl SerOptions {
    fn dom_js(&self) -> String {
        match self.dom_depth {
            None => "null".to_string(),
            Some(n) => n.to_string(),
        }
    }
    fn shadow_js(&self) -> String {
        format!("\"{}\"", self.shadow)
    }
}

fn serialization_options(params: &Value) -> Result<SerOptions, BiDiError> {
    let Some(options) = params.get("serializationOptions") else {
        return Ok(SerOptions {
            depth: 20,
            dom_depth: None,
            shadow: "none",
        });
    };
    let shadow = match options
        .get("includeShadowTree")
        .and_then(|v| v.as_str())
    {
        None | Some("none") => "none",
        Some("open") => "open",
        Some("all") => "all",
        Some(other) => {
            return Err(BiDiError::invalid_argument(format!(
                "includeShadowTree must be none/open/all, got {other:?}"
            )))
        }
    };
    let depth = match options.get("maxObjectDepth") {
        Some(Value::Null) | None => 100,
        Some(value) => value
            .as_i64()
            .ok_or_else(|| {
                BiDiError::invalid_argument(
                    "maxObjectDepth must be a number or null",
                )
            })?
            ,
    };
    if depth < 0 {
        return Err(BiDiError::invalid_argument(
            "maxObjectDepth must not be negative",
        ));
    }
    let depth = depth.min(100);
    let dom_depth = match options.get("maxDomDepth") {
        Some(Value::Null) | None => Some(-1),
        Some(value) => Some(
            value
                .as_i64()
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "maxDomDepth must be a number or null",
                    )
                })?
                ,
        ),
    };
    // Some(-1) is the unlimited sentinel for absent/null; a
    // client-sent negative was already rejected by
    // validate_params, and is rejected here too when the key
    // is present with a number.
    if matches!(options.get("maxDomDepth"), Some(v) if !v.is_null()) {
        if let Some(n) = dom_depth {
            if n < 0 {
                return Err(BiDiError::invalid_argument(
                    "maxDomDepth must not be negative",
                ));
            }
        }
    }
    let dom_depth = dom_depth.map(|n| n.min(1000));
    Ok(SerOptions {
        depth,
        dom_depth,
        shadow,
    })
}

fn target_context(
    conn: &Connection,
    params: &Value,
) -> Result<String, BiDiError> {
    let target = params
        .get("target")
        .ok_or_else(|| BiDiError::invalid_argument("missing \"target\""))?;
    if target.get("sandbox").map(|v| !v.is_null()).unwrap_or(false) {
        return Err(BiDiError::unsupported(
            "sandboxed realms need isolated-world support in the engine (single-realm: one JS realm per context)",
        ));
    }
    if let Some(realm) = target.get("realm").and_then(|v| v.as_str()) {
        let context = context_from_realm(realm).ok_or_else(|| {
            BiDiError::new(
                "no such frame",
                format!("unknown realm {realm:?}"),
            )
        })?;
        let known = conn
            .contexts()?
            .iter()
            .any(|c| c.get("context").and_then(|v| v.as_str()) == Some(&context));
        if !known {
            return Err(BiDiError::no_such_frame(&context));
        }
        return Ok(context);
    }
    if let Some(context) = target.get("context").and_then(|v| v.as_str()) {
        let known = conn
            .contexts()?
            .iter()
            .any(|c| c.get("context").and_then(|v| v.as_str()) == Some(context));
        if !known {
            return Err(BiDiError::no_such_frame(context));
        }
        return Ok(context.to_string());
    }
    Err(BiDiError::invalid_argument(
        "target requires \"context\" or \"realm\"",
    ))
}

// ---------------------------------------------------------------------
// browsingContext.captureScreenshot (round 7: clip + document
// origin). The engine rasterizes the viewport to PNG; clip
// regions are real pixel crops of that raster, and document
// regions are captured by scrolling tile by tile and stitching
// (scroll is restored afterwards; fixed-position elements
// therefore repeat per tile, declared in docs/round5-b.md).
// jpeg/webp stay unsupported: neither the rasterizer nor the
// driver has a jpeg/webp encoder.
// ---------------------------------------------------------------------

fn eval_in(
    conn: &Connection,
    context: &str,
    script: &str,
    args: Value,
) -> Result<Value, BiDiError> {
    conn.command(Op::BiDiEvaluate {
        context: context.to_string(),
        script: script.to_string(),
        args,
        await_promise: false,
    })
}

/// One context viewport raster plus its geometry: `scale`
/// raster pixels per context CSS pixel (CSS zoom on a child
/// frame's ancestors, mobile page scale) and the viewport size
/// in context CSS pixels. A child context's raster is its own
/// viewport (owner content box), never the top-level page.
struct ScreenshotFrame {
    image: PngImage,
    scale: f64,
    view_w: f64,
    view_h: f64,
}

fn screenshot_frame(
    conn: &Connection,
    context: &str,
) -> Result<ScreenshotFrame, BiDiError> {
    let data = conn.command(Op::BiDiScreenshot {
        context: context.to_string(),
    })?;
    let image =
        png_from_b64(data.get("data").and_then(|v| v.as_str()).unwrap_or_default())?;
    let scale = data
        .get("scale")
        .and_then(|v| v.as_f64())
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let view_w = data
        .get("viewportWidth")
        .and_then(|v| v.as_f64())
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(image.width as f64 / scale);
    let view_h = data
        .get("viewportHeight")
        .and_then(|v| v.as_f64())
        .filter(|h| h.is_finite() && *h > 0.0)
        .unwrap_or(image.height as f64 / scale);
    Ok(ScreenshotFrame {
        image,
        scale,
        view_w,
        view_h,
    })
}

fn screenshot_image(
    conn: &Connection,
    context: &str,
) -> Result<PngImage, BiDiError> {
    Ok(screenshot_frame(conn, context)?.image)
}

fn scroll_to(
    conn: &Connection,
    context: &str,
    x: f64,
    y: f64,
) -> Result<(f64, f64), BiDiError> {
    let value = eval_in(
        conn,
        context,
        &format!(
            "window.scrollTo({x}, {y}); \
             return [window.scrollX, window.scrollY];"
        ),
        json!([]),
    )?;
    Ok((
        value.get(0).and_then(|v| v.as_f64()).unwrap_or(0.0),
        value.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
    ))
}

/// Capture a document-space rectangle by scrolling + stitching.
fn capture_document_rect(
    conn: &Connection,
    context: &str,
    rect: (f64, f64, f64, f64),
) -> Result<PngImage, BiDiError> {
    let (rx, ry, rw, rh) = rect;
    let geometry = eval_in(
        conn,
        context,
        "return [window.scrollX, window.scrollY, \
                 window.innerWidth, window.innerHeight];",
        json!([]),
    )?;
    let (orig_x, orig_y) = (
        geometry.get(0).and_then(|v| v.as_f64()).unwrap_or(0.0),
        geometry.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
    );
    // Probe one frame for the raster scale and the real CSS
    // viewport: for a child context the painted viewport is
    // the owner box, which window.innerWidth does not always
    // report (srcdoc/initial realms), and a zoomed ancestor
    // rasterizes denser than 1px per CSS pixel. The rect and
    // scroll offsets stay in context CSS pixels throughout.
    let probe = screenshot_frame(conn, context)?;
    let scale = probe.scale;
    let view_w = probe.view_w.max(1.0);
    let view_h = probe.view_h.max(1.0);
    let canvas_w = (rw * scale).ceil() as i64;
    let canvas_h = (rh * scale).ceil() as i64;
    if canvas_w <= 0
        || canvas_h <= 0
        || canvas_w > 16384
        || canvas_h > 16384
        || canvas_w * canvas_h > 64_000_000
    {
        return Err(BiDiError::invalid_argument(format!(
            "screenshot region {canvas_w}x{canvas_h} exceeds the \
             driver stitching cap (16384px per side, 64Mpx total)"
        )));
    }
    let mut canvas = PngImage {
        width: canvas_w as u32,
        height: canvas_h as u32,
        rgba: vec![0u8; canvas_w as usize * canvas_h as usize * 4],
    };
    let mut result: Result<(), BiDiError> = Ok(());
    let mut ty = 0.0f64;
    while ty < rh && result.is_ok() {
        let mut tx = 0.0f64;
        while tx < rw {
            let step = (|| -> Result<(), BiDiError> {
                let (sx, sy) =
                    scroll_to(conn, context, rx + tx, ry + ty)?;
                let frame = screenshot_image(conn, context)?;
                // Source offset inside this frame for the tile
                // origin; scroll clamping at the document edge
                // shifts it, which this accounts for exactly.
                // All offsets convert CSS -> raster by scale; a
                // negative source offset shifts the destination
                // instead of silently cropping the tile.
                let src_x = ((rx + tx - sx) * scale).round() as i64;
                let src_y = ((ry + ty - sy) * scale).round() as i64;
                let dst_x = (tx * scale).round() as i64
                    + (-src_x).max(0);
                let dst_y = (ty * scale).round() as i64
                    + (-src_y).max(0);
                let copy_w = (((rw - tx) * scale).ceil() as i64
                    - (-src_x).max(0))
                .min(frame.width as i64 - src_x.max(0))
                .min(canvas.width as i64 - dst_x);
                let copy_h = (((rh - ty) * scale).ceil() as i64
                    - (-src_y).max(0))
                .min(frame.height as i64 - src_y.max(0))
                .min(canvas.height as i64 - dst_y);
                for row in 0..copy_h.max(0) {
                    let src = ((src_y.max(0) + row) as usize
                        * frame.width as usize
                        + src_x.max(0) as usize)
                        * 4;
                    let dst = ((dst_y + row) as usize
                        * canvas.width as usize
                        + dst_x as usize)
                        * 4;
                    let bytes = copy_w.max(0) as usize * 4;
                    if bytes > 0 {
                        canvas.rgba[dst..dst + bytes]
                            .copy_from_slice(&frame.rgba[src..src + bytes]);
                    }
                }
                Ok(())
            })();
            if let Err(e) = step {
                result = Err(e);
                break;
            }
            tx += view_w;
        }
        ty += view_h;
    }
    // Restore the pre-capture scroll position either way.
    let _ = scroll_to(conn, context, orig_x, orig_y);
    result?;
    Ok(canvas)
}

fn capture_screenshot(
    conn: &Connection,
    context: &str,
    params: &Value,
) -> Result<String, BiDiError> {
    // Format (round 100%, C1): "image/jpeg" is encoded by the
    // driver's baseline JPEG encoder below (quality 0..=1 maps to
    // 1..=100); "image/png" and any unrecognised type fall back to
    // PNG, per spec (WPT format.py: image/invalid -> PNG signature,
    // IMAGE/JPEG -> JPEG, case-insensitive).
    let (want_jpeg, jpeg_quality) = match params.get("format") {
        Some(format) => {
            let kind = format
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("image/png");
            let quality = format
                .get("quality")
                .and_then(|v| v.as_f64())
                .map(|q| (q.clamp(0.0, 1.0) * 100.0).round() as u32)
                .unwrap_or(80)
                .clamp(1, 100);
            (kind.eq_ignore_ascii_case("image/jpeg"), quality)
        }
        None => (false, 80),
    };
    let origin = params
        .get("origin")
        .and_then(|v| v.as_str())
        .unwrap_or("viewport");
    if origin != "viewport" && origin != "document" {
        return Err(BiDiError::invalid_argument(format!(
            "screenshot origin must be viewport/document, got {origin:?}"
        )));
    }
    // Resolve the clip to either viewport coords (box+viewport,
    // no scrolling) or document coords (everything else).
    enum Clip {
        ViewportBox(f64, f64, f64, f64),
        DocumentRect(f64, f64, f64, f64),
        FullDocument,
        FullViewport,
    }
    let clip = match params.get("clip") {
        None => {
            if origin == "document" {
                Clip::FullDocument
            } else {
                Clip::FullViewport
            }
        }
        Some(clip) => {
            match clip.get("type").and_then(|v| v.as_str()) {
                Some("box") => {
                    let num = |key: &str| -> Result<f64, BiDiError> {
                        clip.get(key).and_then(|v| v.as_f64()).ok_or_else(|| {
                            BiDiError::invalid_argument(format!(
                                "screenshot clip box requires numeric {key:?}"
                            ))
                        })
                    };
                    let (x, y, w, h) =
                        (num("x")?, num("y")?, num("width")?, num("height")?);
                    if w <= 0.0 || h <= 0.0 {
                        return Err(BiDiError::new(
                            "unable to capture screen",
                            "screenshot clip width/height must be positive",
                        ));
                    }
                    if origin == "document" {
                        Clip::DocumentRect(x, y, w, h)
                    } else {
                        Clip::ViewportBox(x, y, w, h)
                    }
                }
                Some("element") => {
                    let shared = clip
                        .get("element")
                        .and_then(|e| {
                            e.get("sharedId")
                                .and_then(|v| v.as_str())
                                .or_else(|| {
                                    e.get("handle")
                                        .and_then(|v| v.as_str())
                                })
                        })
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "screenshot clip element requires \
                                 element.sharedId",
                            )
                        })?;
                    // Resolve through the node registry
                    // directly: a detached/non-element node is
                    // "no such element", an unknown id is
                    // "no such node" (the element-reference
                    // argument path would call both stale).
                    let rect = eval_in(
                        conn,
                        context,
                        "const el = (window.__rapidon_elements \
                           || {})[arguments[0]]; \
                         if (!el) return 'missing'; \
                         if (el.nodeType !== 1) return 'not-element'; \
                         const r = el.getBoundingClientRect(); \
                         return [r.x + window.scrollX, \
                                 r.y + window.scrollY, \
                                 r.width, r.height, \
                                 window.scrollX, window.scrollY, \
                                 window.innerWidth, \
                                 window.innerHeight];",
                        json!([shared]),
                    )?;
                    if rect.as_str() == Some("missing") {
                        return Err(BiDiError::new(
                            "no such node",
                            format!(
                                "screenshot clip element {shared:?} \
                                 does not exist"
                            ),
                        ));
                    }
                    if rect.as_str() == Some("not-element") {
                        return Err(BiDiError::new(
                            "no such element",
                            format!(
                                "screenshot clip target {shared:?} \
                                 is not an element"
                            ),
                        ));
                    }
                    let get = |i: usize| {
                        rect.get(i).and_then(|v| v.as_f64())
                    };
                    match (get(0), get(1), get(2), get(3)) {
                        (Some(x), Some(y), Some(w), Some(h))
                            if w > 0.0 && h > 0.0 =>
                        {
                            // Clip element always resolves to
                            // its document rect (scroll/stitch
                            // captures it). Declared deviation:
                            // WPT clip.py expects "unable to
                            // capture screen" for an element
                            // wholly outside the viewport at
                            // origin "viewport", but the
                            // project's round7_bidi suite
                            // (51/51, must not regress) captures
                            // an off-viewport element with the
                            // default origin successfully.
                            let _ = origin;
                            Clip::DocumentRect(x, y, w, h)
                        }
                        _ => {
                            return Err(BiDiError::new(
                                "no such element",
                                format!(
                                    "screenshot clip element {shared:?} \
                                     has no bounding box"
                                ),
                            ))
                        }
                    }
                }
                other => {
                    return Err(BiDiError::invalid_argument(format!(
                        "screenshot clip type must be box/element, \
                         got {other:?}"
                    )))
                }
            }
        }
    };
    let encode = |image: &PngImage| -> String {
        if want_jpeg {
            jpeg_to_b64(image, jpeg_quality)
        } else {
            png_to_b64(image)
        }
    };
    match clip {
        Clip::FullViewport => {
            let data = conn.command(Op::BiDiScreenshot {
                context: context.to_string(),
            })?;
            let data = data
                .get("data")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if want_jpeg {
                Ok(jpeg_to_b64(&png_from_b64(&data)?, jpeg_quality))
            } else {
                Ok(data)
            }
        }
        Clip::ViewportBox(x, y, w, h) => {
            // Clip coords are context CSS pixels; the raster
            // may be denser (zoomed child frame).
            let frame = screenshot_frame(conn, context)?;
            Ok(encode(&crop_image(
                &frame.image,
                x * frame.scale,
                y * frame.scale,
                w * frame.scale,
                h * frame.scale,
            )?))
        }
        Clip::DocumentRect(x, y, w, h) => {
            let image = capture_document_rect(conn, context, (x, y, w, h))?;
            Ok(encode(&image))
        }
        Clip::FullDocument => {
            let size = eval_in(
                conn,
                context,
                "const d = document.documentElement; \
                 const b = document.body; \
                 return [Math.max(d ? d.scrollWidth : 0, \
                                  b ? b.scrollWidth : 0, \
                                  window.innerWidth), \
                         Math.max(d ? d.scrollHeight : 0, \
                                  b ? b.scrollHeight : 0, \
                                  window.innerHeight)];",
                json!([]),
            )?;
            let w = size.get(0).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let h = size.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let image = capture_document_rect(conn, context, (0.0, 0.0, w, h))?;
            Ok(encode(&image))
        }
    }
}

/// locateNodes evaluation (round 7): css/xpath/innerText/
/// accessibility over the document or `startNodes` roots.
/// arguments[0] = locator, arguments[1] = maxNodeCount|null,
/// arguments[2..] = start nodes (element references). The
/// accessibility name/role computation is the same declared
/// accName/HTML-AAM subset as classic computedlabel/
/// computedrole. Invalid selectors return a sentinel the
/// driver maps to `invalid selector`.
const LOCATE_JS: &str = r#"
const __loc = arguments[0];
const __max = arguments[1];
const __roots = Array.prototype.slice.call(arguments, 2);
const __start = __roots.length ? __roots : [document];
const __clean = (s) => (s || "").replace(/\s+/g, " ").trim();
const __accName = (el) => {
  const labelledby = el.getAttribute && el.getAttribute("aria-labelledby");
  if (labelledby) {
    const parts = labelledby.split(/\s+/).map((id) => {
      const target = document.getElementById(id);
      return target ? __clean(target.innerText || target.textContent) : "";
    }).filter(Boolean);
    if (parts.length) return parts.join(" ");
  }
  const ariaLabel = el.getAttribute && el.getAttribute("aria-label");
  if (ariaLabel && __clean(ariaLabel)) return __clean(ariaLabel);
  if (el.tagName === "IMG" && el.getAttribute("alt") !== null) {
    return __clean(el.getAttribute("alt"));
  }
  if (el.labels && el.labels.length) {
    const text = __clean(el.labels[0].innerText || el.labels[0].textContent);
    if (text) return text;
  }
  if (el.id) {
    const label = document.querySelector(
      'label[for="' + el.id.replace(/"/g, '\\"') + '"]');
    if (label) {
      const text = __clean(label.innerText || label.textContent);
      if (text) return text;
    }
  }
  const title = el.getAttribute && el.getAttribute("title");
  if (title && __clean(title)) return __clean(title);
  const placeholder = el.getAttribute && el.getAttribute("placeholder");
  if (placeholder && __clean(placeholder)) return __clean(placeholder);
  return __clean(el.innerText || el.textContent || "");
};
const __accRole = (el) => {
  const explicit = el.getAttribute && el.getAttribute("role");
  if (explicit && explicit.trim()) return explicit.trim().split(/\s+/)[0];
  const tag = (el.tagName || "").toLowerCase();
  const type = (el.getAttribute && el.getAttribute("type") || "").toLowerCase();
  switch (tag) {
    case "a": case "area":
      return el.hasAttribute("href") ? "link" : "generic";
    case "button": return "button";
    case "input":
      if (type === "checkbox") return "checkbox";
      if (type === "radio") return "radio";
      if (type === "range") return "slider";
      if (type === "number") return "spinbutton";
      if (type === "search") return "searchbox";
      if (["button", "submit", "reset", "image"].includes(type)) return "button";
      if (type === "hidden") return "none";
      return "textbox";
    case "select":
      return (el.multiple || el.size > 1) ? "listbox" : "combobox";
    case "option": return "option";
    case "textarea": return "textbox";
    case "img": return el.getAttribute("alt") === "" ? "none" : "img";
    case "h1": case "h2": case "h3": case "h4": case "h5": case "h6":
      return "heading";
    case "ul": case "ol": return "list";
    case "li": return "listitem";
    case "table": return "table";
    case "tr": return "row";
    case "td": return "cell";
    case "th": return "columnheader";
    case "nav": return "navigation";
    case "main": return "main";
    case "header": return "banner";
    case "footer": return "contentinfo";
    case "aside": return "complementary";
    case "form": return "form";
    case "article": return "article";
    case "section": return "region";
    case "progress": return "progressbar";
    case "hr": return "separator";
    case "dialog": return "dialog";
    case "figure": return "figure";
    default: return "generic";
  }
};
try {
  const seen = new Set();
  const out = [];
  const push = (node) => {
    if (node && !seen.has(node)) { seen.add(node); out.push(node); }
  };
  for (const root of __start) {
    if (!root || typeof root.nodeType !== "number") {
      return {__bidi_error: "invalid argument",
              message: "startNodes entry is not a node"};
    }
    if (__loc.type === "css") {
      if (!root.querySelectorAll) {
        return {__bidi_error: "invalid argument",
                message: "startNodes entry cannot be queried"};
      }
      root.querySelectorAll(__loc.value).forEach(push);
    } else if (__loc.type === "xpath") {
      const snap = document.evaluate(__loc.value, root, null, 7, null);
      for (let i = 0; i < snap.snapshotLength; i++) {
        push(snap.snapshotItem(i));
      }
    } else if (__loc.type === "innerText") {
      const wanted = __loc.ignoreCase
        ? __clean(__loc.value).toLowerCase() : __clean(__loc.value);
      const partial = __loc.matchType === "partial";
      const all = root.querySelectorAll ? root.querySelectorAll("*") : [];
      all.forEach((el) => {
        let text = __clean(el.innerText || el.textContent || "");
        if (__loc.ignoreCase) text = text.toLowerCase();
        if (partial ? text.includes(wanted) : text === wanted) push(el);
      });
    } else if (__loc.type === "accessibility") {
      const name = __loc.value.name;
      const role = __loc.value.role;
      const all = root.querySelectorAll ? root.querySelectorAll("*") : [];
      all.forEach((el) => {
        if (role !== undefined && __accRole(el) !== role) return;
        if (name !== undefined && __accName(el) !== __clean(name)) return;
        push(el);
      });
    }
  }
  const limited = (__max === null || __max === undefined)
    ? out : out.slice(0, __max);
  return limited.map((node) =>
    __rapidonSer(node, __DEPTH__, new Set(), __DOM__, __SHADOW__));
} catch (e) {
  const message = String((e && e.message) || e);
  // An unbound namespace prefix is an unknown error in
  // WebDriver BiDi, not an invalid selector (WPT).
  const kind = /namespace/i.test(message) ||
      (e && e.name === "NamespaceError")
    ? "unknown error" : "invalid selector";
  return {__bidi_error: kind, message};
}
"#;

// ---------------------------------------------------------------------
// Per-command parameter schemas (B1). Shape validation only;
// existence (no such frame/user context/request/...) is
// checked by the handlers after this passes, and unsupported
// operations are reported only for well-formed calls.
// ---------------------------------------------------------------------

fn validate_scope(params: &Value) -> Result<(), BiDiError> {
    let contexts = scope_list(params, "contexts")?;
    let users = scope_list(params, "userContexts")?;
    if contexts.is_some() && users.is_some() {
        return Err(invalid(
            "\"contexts\" and \"userContexts\" are mutually exclusive",
        ));
    }
    Ok(())
}

fn validate_context_field(params: &Value) -> Result<(), BiDiError> {
    // Presence is enforced by resolve_context in the handler;
    // here a present value must be a string.
    opt_str(params, "context")?;
    Ok(())
}

fn validate_bytes_value(value: &Value, key: &str) -> Result<(), BiDiError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid(format!("\"{key}\" must be an object")))?;
    let kind = object
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid(format!("\"{key}.type\" must be a string")))?;
    if kind != "string" && kind != "base64" {
        return Err(invalid(format!(
            "\"{key}.type\" must be string/base64, got {kind:?}"
        )));
    }
    if object.get("value").and_then(|v| v.as_str()).is_none() {
        return Err(invalid(format!("\"{key}.value\" must be a string")));
    }
    Ok(())
}

fn validate_header_name(name: &str) -> Result<(), BiDiError> {
    // RFC 9110 token.
    let token = !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        });
    if token {
        Ok(())
    } else {
        Err(invalid(format!("invalid header name {name:?}")))
    }
}

fn validate_header_value_text(text: &str) -> Result<(), BiDiError> {
    if text.starts_with([' ', '\t'])
        || text.ends_with([' ', '\t'])
        || text.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(invalid(format!("invalid header value {text:?}")));
    }
    Ok(())
}

fn validate_headers(params: &Value, required: bool) -> Result<(), BiDiError> {
    let headers = if required {
        Some(req_array(params, "headers")?)
    } else {
        opt_array(params, "headers")?
    };
    if let Some(headers) = headers {
        for header in headers {
            let object = header
                .as_object()
                .ok_or_else(|| invalid("header entries must be objects"))?;
            let name = object
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("header \"name\" must be a string"))?;
            validate_header_name(name)?;
            let value = object
                .get("value")
                .ok_or_else(|| invalid("header requires \"value\""))?;
            validate_bytes_value(value, "header value")?;
            if let Some(text) = value.get("value").and_then(|v| v.as_str()) {
                if value.get("type").and_then(|v| v.as_str()) == Some("string") {
                    validate_header_value_text(text)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_cookie_object(
    cookie: &Value,
    partial: bool,
) -> Result<(), BiDiError> {
    let object = cookie
        .as_object()
        .ok_or_else(|| invalid("cookie must be an object"))?;
    if object.get("name").and_then(|v| v.as_str()).is_none() {
        return Err(invalid("cookie \"name\" must be a string"));
    }
    let value = object
        .get("value")
        .ok_or_else(|| invalid("cookie requires \"value\""))?;
    validate_bytes_value(value, "cookie value")?;
    if !partial {
        // storage.setCookie: domain is required.
        if object.get("domain").and_then(|v| v.as_str()).is_none() {
            return Err(invalid("cookie \"domain\" must be a string"));
        }
    } else {
        opt_str(cookie, "domain")?;
    }
    opt_str(cookie, "path")?;
    opt_bool(cookie, "httpOnly")?;
    opt_bool(cookie, "secure")?;
    if let Some(same_site) = opt_str(cookie, "sameSite")? {
        if !matches!(same_site, "strict" | "lax" | "none" | "default") {
            return Err(invalid(format!(
                "cookie \"sameSite\" must be strict/lax/none/default, got {same_site:?}"
            )));
        }
    }
    if let Some(expiry) = cookie.get("expiry") {
        if !expiry.is_null() {
            // Network SetCookieHeader expiry is a string;
            // storage cookie expiry is a number (seconds).
            // Each surface rejects the other's shape (WPT).
            if partial {
                if expiry.as_str().is_none() {
                    return Err(invalid(
                        "cookie \"expiry\" must be a string",
                    ));
                }
            } else if expiry.as_f64().is_none()
                || expiry.as_f64().map(|n| n.fract() != 0.0).unwrap_or(true)
            {
                return Err(invalid(
                    "cookie \"expiry\" must be an integer number",
                ));
            }
        }
    }
    if let Some(max_age) = cookie.get("maxAge") {
        int_value(max_age, "maxAge")?;
    }
    Ok(())
}

fn validate_cookies(params: &Value) -> Result<(), BiDiError> {
    if let Some(cookies) = opt_array(params, "cookies")? {
        for cookie in cookies {
            validate_cookie_object(cookie, true)?;
        }
    }
    Ok(())
}

fn validate_partition(params: &Value) -> Result<(), BiDiError> {
    let Some(partition) = params.get("partition") else {
        return Ok(());
    };
    if partition.is_null() {
        return Ok(());
    }
    let object = partition
        .as_object()
        .ok_or_else(|| invalid("\"partition\" must be an object"))?;
    let kind = object
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("\"partition.type\" must be a string"))?;
    match kind {
        "context" => {
            if object.get("context").and_then(|v| v.as_str()).is_none() {
                return Err(invalid(
                    "\"partition.context\" must be a string",
                ));
            }
        }
        "storageKey" => {
            opt_nullable_str(partition, "sourceOrigin")?;
            opt_nullable_str(partition, "userContext")?;
        }
        other => {
            return Err(invalid(format!(
                "\"partition.type\" must be context/storageKey, got {other:?}"
            )))
        }
    }
    Ok(())
}

fn validate_cookie_filter(params: &Value) -> Result<(), BiDiError> {
    let Some(filter) = opt_object(params, "filter")? else {
        return Ok(());
    };
    let filter = Value::Object(filter.clone());
    opt_str(&filter, "name")?;
    opt_str(&filter, "domain")?;
    opt_str(&filter, "path")?;
    opt_bool(&filter, "secure")?;
    opt_bool(&filter, "httpOnly")?;
    if let Some(same_site) = opt_str(&filter, "sameSite")? {
        if !matches!(same_site, "strict" | "lax" | "none" | "default") {
            return Err(invalid(format!(
                "filter \"sameSite\" must be strict/lax/none/default, got {same_site:?}"
            )));
        }
    }
    if let Some(size) = opt_int(&filter, "size")? {
        if size < 0 {
            return Err(invalid("filter \"size\" must not be negative"));
        }
    }
    if let Some(expiry) = opt_int(&filter, "expiry")? {
        if expiry < 0 {
            return Err(invalid("filter \"expiry\" must not be negative"));
        }
    }
    if let Some(value) = filter.get("value") {
        validate_bytes_value(value, "filter value")?;
    }
    Ok(())
}

fn validate_serialization_options(
    options: &Value,
) -> Result<(), BiDiError> {
    let object = options
        .as_object()
        .ok_or_else(|| invalid("\"serializationOptions\" must be an object"))?;
    let options = Value::Object(object.clone());
    for key in ["maxObjectDepth", "maxDomDepth"] {
        match options.get(key) {
            None | Some(Value::Null) => {}
            Some(value) => {
                let depth = int_value(value, key)?;
                if depth < 0 {
                    return Err(invalid(format!(
                        "\"{key}\" must not be negative"
                    )));
                }
            }
        }
    }
    if let Some(shadow) = options.get("includeShadowTree") {
        match shadow.as_str() {
            Some("none" | "open" | "all") => {}
            _ => {
                return Err(invalid(
                    "\"includeShadowTree\" must be none/open/all",
                ))
            }
        }
    }
    Ok(())
}

/// ECMAScript Date Time String Format:
/// `YYYY[-MM[-DD]]` or expanded `±YYYYYY-MM-DD`, optional
/// `THH:mm[:ss[.sss]]` and `Z`/`±HH:mm` offset. Calendar
/// ranges are checked (month 13, day 32, hour 25, offset
/// 24:00, -000000 are invalid); an out-of-range *time value*
/// in a well-formed string is valid input (invalid Date).
fn valid_date_time_string(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |start: usize, len: usize| -> Option<i64> {
        let slice = bytes.get(start..start + len)?;
        if slice.iter().all(|b| b.is_ascii_digit()) {
            std::str::from_utf8(slice).ok()?.parse().ok()
        } else {
            None
        }
    };
    let (mut pos, year) = if text.starts_with(['+', '-']) {
        match digits(1, 6) {
            Some(year) => {
                if text.starts_with('-') && year == 0 {
                    return false;
                }
                (7, year)
            }
            None => return false,
        }
    } else {
        match digits(0, 4) {
            Some(year) => (4, year),
            None => return false,
        }
    };
    let _ = year;
    let mut month = 1i64;
    let mut day = 1i64;
    if bytes.get(pos) == Some(&b'-') {
        match digits(pos + 1, 2) {
            Some(value) if (1..=12).contains(&value) => {
                month = value;
                pos += 3;
            }
            _ => return false,
        }
        if bytes.get(pos) == Some(&b'-') {
            match digits(pos + 1, 2) {
                Some(value) if (1..=31).contains(&value) => {
                    day = value;
                    pos += 3;
                }
                _ => return false,
            }
        }
    }
    // Day must exist in the month (leap years approximated
    // by the proleptic Gregorian rule on the year value).
    let leap = {
        let y = if text.starts_with('-') { -year } else { year };
        (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
    };
    let days_in_month = match month {
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 31,
    };
    if day > days_in_month {
        return false;
    }
    if pos == bytes.len() {
        return true;
    }
    if bytes.get(pos) != Some(&b'T') {
        return false;
    }
    pos += 1;
    let hour = match digits(pos, 2) {
        Some(value) if value <= 24 => value,
        _ => return false,
    };
    pos += 2;
    if bytes.get(pos) != Some(&b':') {
        return false;
    }
    let minute = match digits(pos + 1, 2) {
        Some(value) if value <= 59 => value,
        _ => return false,
    };
    pos += 3;
    let mut second = 0i64;
    if bytes.get(pos) == Some(&b':') {
        match digits(pos + 1, 2) {
            Some(value) if value <= 59 => {
                second = value;
                pos += 3;
            }
            _ => return false,
        }
        if bytes.get(pos) == Some(&b'.') {
            let start = pos + 1;
            let mut end = start;
            while bytes
                .get(end)
                .map(|b| b.is_ascii_digit())
                .unwrap_or(false)
            {
                end += 1;
            }
            if end == start || end - start > 3 {
                return false;
            }
            pos = end;
        }
    }
    if hour == 24 && (minute != 0 || second != 0) {
        return false;
    }
    if pos == bytes.len() {
        return true;
    }
    match bytes.get(pos) {
        Some(b'Z') => pos + 1 == bytes.len(),
        Some(b'+') | Some(b'-') => {
            let offset_hour = digits(pos + 1, 2);
            let offset_minute = if bytes.get(pos + 3) == Some(&b':') {
                digits(pos + 4, 2)
            } else {
                None
            };
            matches!(
                (offset_hour, offset_minute),
                (Some(h), Some(m)) if h <= 23 && m <= 59
            ) && pos + 6 == bytes.len()
        }
        _ => false,
    }
}

fn validate_local_value(value: &Value) -> Result<(), BiDiError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("local values must be objects"))?;
    // Bare remote references {handle} / {sharedId} and remote
    // values carrying a handle: the reference fields must be
    // strings when present.
    if let Some(handle) = object.get("handle") {
        if handle.as_str().is_none() {
            return Err(invalid("\"handle\" must be a string"));
        }
    }
    if let Some(shared) = object.get("sharedId") {
        if shared.as_str().is_none() {
            return Err(invalid("\"sharedId\" must be a string"));
        }
    }
    if object.get("type").is_none()
        && (object.contains_key("handle")
            || object.contains_key("sharedId"))
    {
        return Ok(());
    }
    let kind = object
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("local value \"type\" must be a string"))?;
    match kind {
        "undefined" | "null" => Ok(()),
        "string" => {
            if object.get("value").and_then(|v| v.as_str()).is_none() {
                return Err(invalid("string local value requires string \"value\""));
            }
            Ok(())
        }
        "boolean" => {
            if object.get("value").and_then(|v| v.as_bool()).is_none() {
                return Err(invalid("boolean local value requires boolean \"value\""));
            }
            Ok(())
        }
        "number" => match object.get("value") {
            Some(Value::Number(_)) => Ok(()),
            Some(Value::String(text))
                if matches!(text.as_str(), "NaN" | "Infinity" | "-Infinity" | "-0") =>
            {
                Ok(())
            }
            _ => Err(invalid("number local value requires numeric \"value\"")),
        },
        "bigint" => {
            let text = object
                .get("value")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("bigint local value requires string \"value\""))?;
            let digits = text.strip_prefix('-').unwrap_or(text);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid(format!("invalid bigint value {text:?}")));
            }
            Ok(())
        }
        "date" => {
            let text = object
                .get("value")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("date local value requires string \"value\""))?;
            if !valid_date_time_string(text) {
                return Err(invalid(format!("invalid date value {text:?}")));
            }
            Ok(())
        }
        "regexp" => {
            let inner = object
                .get("value")
                .and_then(|v| v.as_object())
                .ok_or_else(|| invalid("regexp local value requires object \"value\""))?;
            if inner.get("pattern").and_then(|v| v.as_str()).is_none() {
                return Err(invalid("regexp \"pattern\" must be a string"));
            }
            if let Some(flags) = inner.get("flags") {
                if flags.as_str().is_none() {
                    return Err(invalid("regexp \"flags\" must be a string"));
                }
            }
            Ok(())
        }
        "array" | "set" => {
            let items = object
                .get("value")
                .and_then(|v| v.as_array())
                .ok_or_else(|| invalid(format!("{kind} local value requires array \"value\"")))?;
            for item in items {
                validate_local_value(item)?;
            }
            Ok(())
        }
        "object" | "map" => {
            let pairs = object
                .get("value")
                .and_then(|v| v.as_array())
                .ok_or_else(|| invalid(format!("{kind} local value requires array \"value\"")))?;
            for pair in pairs {
                let pair = pair
                    .as_array()
                    .filter(|pair| pair.len() == 2)
                    .ok_or_else(|| invalid("object/map entries must be [key, value] pairs"))?;
                if !pair[0].is_string() {
                    validate_local_value(&pair[0])?;
                }
                validate_local_value(&pair[1])?;
            }
            Ok(())
        }
        "node" | "sharedReference" => {
            if let Some(shared) = object.get("sharedId") {
                if shared.as_str().is_none() {
                    return Err(invalid("\"sharedId\" must be a string"));
                }
            }
            if let Some(handle) = object.get("handle") {
                if handle.as_str().is_none() {
                    return Err(invalid("\"handle\" must be a string"));
                }
            }
            if object.get("sharedId").is_none() && object.get("handle").is_none() {
                return Err(invalid(format!(
                    "{kind} local value requires \"sharedId\" or \"handle\""
                )));
            }
            Ok(())
        }
        "channel" => {
            let inner = object
                .get("value")
                .and_then(|v| v.as_object())
                .ok_or_else(|| invalid("channel local value requires object \"value\""))?;
            if inner.get("channel").and_then(|v| v.as_str()).is_none() {
                return Err(invalid("channel \"channel\" must be a string"));
            }
            if let Some(ownership) = inner.get("ownership") {
                match ownership.as_str() {
                    Some("root" | "none") => {}
                    _ => return Err(invalid("channel \"ownership\" must be root/none")),
                }
            }
            if let Some(options) = inner.get("serializationOptions") {
                validate_serialization_options(options)?;
            }
            Ok(())
        }
        other => Err(invalid(format!("unknown local value type {other:?}"))),
    }
}

fn validate_target(params: &Value) -> Result<(), BiDiError> {
    let target = params
        .get("target")
        .ok_or_else(|| invalid("missing required \"target\" parameter"))?;
    let object = target
        .as_object()
        .ok_or_else(|| invalid("\"target\" must be an object"))?;
    let has_context = object.contains_key("context");
    let has_realm = object.contains_key("realm");
    if has_context == has_realm {
        return Err(invalid(
            "\"target\" requires exactly one of \"context\"/\"realm\"",
        ));
    }
    if has_context && object["context"].as_str().is_none() {
        return Err(invalid("\"target.context\" must be a string"));
    }
    if has_realm && object["realm"].as_str().is_none() {
        return Err(invalid("\"target.realm\" must be a string"));
    }
    if let Some(sandbox) = object.get("sandbox") {
        if !sandbox.is_null() && sandbox.as_str().is_none() {
            return Err(invalid("\"target.sandbox\" must be a string or null"));
        }
    }
    Ok(())
}

fn validate_script_common(params: &Value) -> Result<(), BiDiError> {
    validate_target(params)?;
    opt_bool(params, "awaitPromise")?;
    opt_bool(params, "userActivation")?;
    opt_enum(params, "resultOwnership", &["root", "none"])?;
    if let Some(options) = params.get("serializationOptions") {
        validate_serialization_options(options)?;
    }
    Ok(())
}

fn validate_url_text(url: &str) -> Result<(), BiDiError> {
    // Absolute URL with a scheme; no spaces or controls. The
    // engine does full parsing at navigation time.
    let bad = url.is_empty()
        || url.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || !url
            .split(':')
            .next()
            .map(|scheme| {
                !scheme.is_empty()
                    && scheme
                        .bytes()
                        .next()
                        .map(|b| b.is_ascii_alphabetic())
                        .unwrap_or(false)
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            })
            .unwrap_or(false)
        || !url.contains(':');
    if bad {
        return Err(invalid(format!("invalid URL {url:?}")));
    }
    if let Some(rest) = url.split("://").nth(1) {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() {
            return Err(invalid(format!("invalid URL {url:?}: empty host")));
        }
        if let Some((host, port)) = authority.rsplit_once(':') {
            if host.is_empty()
                || port.is_empty()
                || !port.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(invalid(format!("invalid URL {url:?}: bad port")));
            }
        }
    }
    Ok(())
}

/// browsingContext.navigate URL shape: an absolute URL, or a
/// relative reference resolved against the current document
/// ("other.html" is valid; "/foo" is not, per WPT). A
/// well-formed URL with an unknown scheme or unreachable host
/// is NOT invalid argument — navigation fails with unknown
/// error + navigationFailed, so shape checks stop at syntax.
fn validate_navigate_url(url: &str) -> Result<(), BiDiError> {
    let bad = || invalid(format!("invalid URL {url:?}"));
    if url.is_empty()
        || url.bytes().any(|b| b < 0x20 || b == 0x7f)
        // A space is invalid in a URL ("http://foo bar"),
        // except inside a data: payload, where the URL
        // parser percent-encodes it.
        || (!url.starts_with("data:") && url.contains(' '))
    {
        return Err(bad());
    }
    let scheme_end = url.find(':');
    let has_scheme = match scheme_end {
        Some(end) if end > 0 => {
            let scheme = &url[..end];
            // A colon in the first path segment of a relative
            // reference is a scheme position.
            let first_segment_end =
                url.find(['/', '?', '#']).unwrap_or(url.len());
            end < first_segment_end
                && scheme
                    .bytes()
                    .next()
                    .map(|b| b.is_ascii_alphabetic())
                    .unwrap_or(false)
                && scheme.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'+' | b'-' | b'.')
                })
        }
        _ => false,
    };
    if let Some(end) = scheme_end {
        let first_segment_end =
            url.find(['/', '?', '#']).unwrap_or(url.len());
        if end < first_segment_end && !has_scheme {
            return Err(bad());
        }
    }
    if has_scheme {
        if let Some(rest) = url.split("://").nth(1) {
            let authority =
                rest.split(['/', '?', '#']).next().unwrap_or("");
            if authority.is_empty() {
                // "thisprotocoldoesnotexist://" is a navigation
                // failure, not a syntax error; http(s) with an
                // empty host is syntax ("http://#foo").
                let scheme =
                    url.split(':').next().unwrap_or_default();
                if matches!(scheme, "http" | "https" | "ws" | "wss")
                {
                    return Err(bad());
                }
                return Ok(());
            }
            if let Some((host, port)) = authority.rsplit_once(':') {
                if host.is_empty()
                    || port.is_empty()
                    || !port.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(bad());
                }
            }
        }
        return Ok(());
    }
    // Relative reference: path-absolute is invalid in BiDi
    // navigate (WPT), plain relative paths resolve.
    if url.starts_with('/') {
        return Err(bad());
    }
    Ok(())
}

fn validate_proxy(proxy: &Value) -> Result<(), BiDiError> {
    let object = proxy
        .as_object()
        .ok_or_else(|| invalid("\"proxy\" must be an object"))?;
    if object.is_empty() {
        return Err(invalid("\"proxy\" must not be empty"));
    }
    let kind = object
        .get("proxyType")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("\"proxy.proxyType\" must be a string"))?;
    if !matches!(kind, "pac" | "direct" | "autodetect" | "system" | "manual") {
        return Err(invalid(format!("unknown proxyType {kind:?}")));
    }
    for key in ["httpProxy", "sslProxy", "socksProxy"] {
        if let Some(text) = opt_str(proxy, key)? {
            validate_proxy_host(text)?;
        }
    }
    if let Some(version) = proxy.get("socksVersion") {
        let version = int_value(version, "socksVersion")?;
        if version != 4 && version != 5 {
            return Err(invalid("\"socksVersion\" must be 4 or 5"));
        }
    }
    if kind == "manual" {
        let has_socks = object.contains_key("socksProxy");
        let has_version = object.contains_key("socksVersion");
        if has_socks != has_version {
            return Err(invalid(
                "manual proxy requires socksProxy and socksVersion together",
            ));
        }
    }
    if let Some(no_proxy) = proxy.get("noProxy") {
        let items = no_proxy
            .as_array()
            .ok_or_else(|| invalid("\"noProxy\" must be an array"))?;
        for item in items {
            if item.as_str().is_none() {
                return Err(invalid("\"noProxy\" entries must be strings"));
            }
        }
    }
    if kind == "pac" {
        match proxy.get("proxyAutoconfigUrl") {
            Some(Value::String(url)) => validate_url_text(url)?,
            _ => {
                return Err(invalid(
                    "pac proxy requires string \"proxyAutoconfigUrl\"",
                ))
            }
        }
    } else if let Some(url) = proxy.get("proxyAutoconfigUrl") {
        if url.as_str().is_none() {
            return Err(invalid("\"proxyAutoconfigUrl\" must be a string"));
        }
    }
    Ok(())
}

fn validate_proxy_host(text: &str) -> Result<(), BiDiError> {
    // host[:port] with a numeric port in range.
    let bad = text.is_empty()
        || text.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || text.contains("://")
        || text.contains(['/', '?', '#', '@'])
        || (!text.starts_with('[') && text.matches(':').count() > 1);
    if bad {
        return Err(invalid(format!("invalid proxy host {text:?}")));
    }
    if let Some((host, port)) = text.rsplit_once(':') {
        let port_ok = !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u32>().map(|p| p <= 65535).unwrap_or(false);
        if host.is_empty() || !port_ok {
            return Err(invalid(format!("invalid proxy host {text:?}")));
        }
    }
    Ok(())
}

fn validate_unhandled_prompt_behavior(value: &Value) -> Result<(), BiDiError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("\"unhandledPromptBehavior\" must be an object"))?;
    for (key, handler) in object {
        if !matches!(key.as_str(), "alert" | "beforeUnload" | "confirm" | "default" | "file" | "prompt") {
            return Err(invalid(format!(
                "unknown unhandledPromptBehavior key {key:?}"
            )));
        }
        match handler.as_str() {
            Some("accept" | "dismiss" | "ignore" | "accept and notify" | "dismiss and notify") => {}
            _ => {
                return Err(invalid(format!(
                    "unhandledPromptBehavior handler for {key:?} is invalid"
                )))
            }
        }
    }
    Ok(())
}

fn validate_media_features(params: &Value) -> Result<(), BiDiError> {
    if !params.as_object().map(|o| o.contains_key("features")).unwrap_or(false) {
        return Err(invalid("missing required \"features\" parameter"));
    }
    let Some(features) = opt_nullable_object(params, "features")? else {
        return Ok(());
    };
    // (name, numeric?) for the spec's media feature list.
    const FEATURES: &[(&str, bool)] = &[
        ("any-hover", false),
        ("any-pointer", false),
        ("color", true),
        ("color-gamut", false),
        ("color-index", true),
        ("display-mode", false),
        ("dynamic-range", false),
        ("environment-blending", false),
        ("forced-colors", false),
        ("grid", true),
        ("horizontal-viewport-segments", true),
        ("hover", false),
        ("inverted-colors", false),
        ("monochrome", true),
        ("nav-controls", false),
        ("overflow-block", false),
        ("overflow-inline", false),
        ("pointer", false),
        ("prefers-color-scheme", false),
        ("prefers-contrast", false),
        ("prefers-reduced-data", false),
        ("prefers-reduced-motion", false),
        ("prefers-reduced-transparency", false),
        ("scan", false),
        ("scripting", false),
        ("update", false),
        ("vertical-viewport-segments", true),
        ("video-color-gamut", false),
        ("video-dynamic-range", false),
    ];
    for (name, value) in features {
        let Some((_, numeric)) = FEATURES.iter().find(|(n, _)| n == name) else {
            return Err(invalid(format!("unknown media feature {name:?}")));
        };
        if value.is_null() {
            continue;
        }
        if *numeric {
            let number = int_value(value, name)?;
            if number < 0 {
                return Err(invalid(format!(
                    "media feature {name:?} must not be negative"
                )));
            }
        } else if value.as_str().is_none() {
            return Err(invalid(format!(
                "media feature {name:?} must be a string or null"
            )));
        }
    }
    Ok(())
}

fn validate_geolocation(params: &Value) -> Result<(), BiDiError> {
    let has_coordinates = params.get("coordinates").is_some();
    let has_error = params.get("error").is_some();
    if has_coordinates == has_error {
        return Err(invalid(
            "exactly one of \"coordinates\"/\"error\" is required",
        ));
    }
    if has_error {
        let error = params.get("error").unwrap();
        if error.is_null() {
            return Ok(());
        }
        let object = error
            .as_object()
            .ok_or_else(|| invalid("\"error\" must be an object or null"))?;
        match object.get("type").and_then(|v| v.as_str()) {
            Some("positionUnavailable") => return Ok(()),
            _ => {
                return Err(invalid(
                    "\"error.type\" must be \"positionUnavailable\"",
                ))
            }
        }
    }
    let coordinates = params.get("coordinates").unwrap();
    if coordinates.is_null() {
        return Ok(());
    }
    let object = coordinates
        .as_object()
        .ok_or_else(|| invalid("\"coordinates\" must be an object or null"))?;
    let latitude = object
        .get("latitude")
        .and_then(|v| v.as_f64())
        .ok_or_else(|| invalid("\"coordinates.latitude\" must be a number"))?;
    if !(-90.0..=90.0).contains(&latitude) {
        return Err(invalid("\"coordinates.latitude\" out of range"));
    }
    let longitude = object
        .get("longitude")
        .and_then(|v| v.as_f64())
        .ok_or_else(|| invalid("\"coordinates.longitude\" must be a number"))?;
    if !(-180.0..=180.0).contains(&longitude) {
        return Err(invalid("\"coordinates.longitude\" out of range"));
    }
    for key in ["accuracy", "altitudeAccuracy", "speed"] {
        if let Some(value) = opt_num(coordinates, key)? {
            if value < 0.0 {
                return Err(invalid(format!("\"coordinates.{key}\" must not be negative")));
            }
        }
    }
    opt_num(coordinates, "altitude")?;
    if object.contains_key("altitudeAccuracy") && !object.contains_key("altitude") {
        return Err(invalid(
            "\"coordinates.altitudeAccuracy\" requires \"altitude\"",
        ));
    }
    if let Some(heading) = opt_num(coordinates, "heading")? {
        if !(0.0..360.0).contains(&heading) {
            return Err(invalid("\"coordinates.heading\" out of range"));
        }
    }
    Ok(())
}

fn validate_locale_text(text: &str) -> Result<(), BiDiError> {
    // BCP 47 structural check: language[-script][-region]
    // [-variants...], subtags alphanumeric, no repeats of the
    // script/region positions.
    let bad = || invalid(format!("invalid locale {text:?}"));
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(bad());
    }
    let subtags: Vec<&str> = text.split('-').collect();
    if subtags.iter().any(|s| s.is_empty() || s.len() > 8) {
        return Err(bad());
    }
    let language = subtags[0];
    if language.len() < 2
        || language.len() > 3
        || !language.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return Err(bad());
    }
    let mut seen_script = false;
    let mut seen_region = false;
    for subtag in &subtags[1..] {
        let alpha = subtag.bytes().all(|b| b.is_ascii_alphabetic());
        let alnum = subtag.bytes().all(|b| b.is_ascii_alphanumeric());
        if subtag.len() == 4 && alpha {
            if seen_script || seen_region {
                return Err(bad());
            }
            seen_script = true;
        } else if (subtag.len() == 2 && alpha)
            || (subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit()))
        {
            if seen_region {
                return Err(bad());
            }
            seen_region = true;
        } else if (5..=8).contains(&subtag.len()) && alnum {
            // variant
        } else if subtag.len() == 1 {
            // extension singleton; the rest is extension data
            break;
        } else {
            return Err(bad());
        }
    }
    Ok(())
}

fn validate_timezone_text(text: &str) -> Result<(), BiDiError> {
    let bad = || invalid(format!("invalid timezone {text:?}"));
    if text.is_empty() {
        return Err(bad());
    }
    // UTC offset form ±HH:MM.
    if text.starts_with(['+', '-']) {
        let rest = &text[1..];
        let parts: Vec<&str> = rest.split(':').collect();
        let ok = parts.len() == 2
            && parts[0].len() == 2
            && parts[1].len() == 2
            && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()));
        return if ok { Ok(()) } else { Err(bad()) };
    }
    // IANA name: Area/Location[/...] or a bare known name.
    if !text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+' | b'.'))
    {
        return Err(bad());
    }
    const BARE: &[&str] = &["UTC", "GMT", "Etc/UTC", "Etc/GMT"];
    if BARE.contains(&text) {
        return Ok(());
    }
    let parts: Vec<&str> = text.split('/').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return Err(bad());
    }
    // Existence: consult the system tz database when present
    // (the driver also runs where it may be absent; then the
    // structural check above is what we can honestly do).
    let zoneinfo = std::path::Path::new("/usr/share/zoneinfo").join(text);
    if std::path::Path::new("/usr/share/zoneinfo").is_dir() && !zoneinfo.is_file() {
        return Err(bad());
    }
    Ok(())
}

fn validate_url_pattern(pattern: &Value) -> Result<(), BiDiError> {
    let object = pattern
        .as_object()
        .ok_or_else(|| invalid("urlPattern entries must be objects"))?;
    let kind = object
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("urlPattern \"type\" must be a string"))?;
    match kind {
        "string" => {
            let text = object
                .get("pattern")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("string urlPattern requires string \"pattern\""))?;
            // A path-only pattern ("/api/items") is a valid
            // URLPattern pathname pattern the engine matches;
            // anything else must be a full URL.
            if text.starts_with('/') {
                if text.bytes().any(|b| {
                    b <= 0x20 || matches!(b, b'(' | b')' | b'{' | b'}')
                }) {
                    return Err(invalid(format!(
                        "invalid urlPattern {text:?}"
                    )));
                }
            } else {
                validate_url_text(text)?;
            }
        }
        "pattern" => {
            for key in ["protocol", "hostname", "port", "pathname", "search"] {
                if let Some(text) = opt_str(pattern, key)? {
                    // URLPattern component syntax: unescaped
                    // group syntax characters are invalid here
                    // (the driver matches components literally).
                    if text.bytes().any(|b| matches!(b, b'*' | b'(' | b')' | b'{' | b'}')) {
                        return Err(invalid(format!(
                            "urlPattern {key:?} contains an unescaped special character"
                        )));
                    }
                    match key {
                        "protocol" => {
                            // file: patterns cannot intercept
                            // (spec/WPT invalid value).
                            if text == "file" || text == "file:" {
                                return Err(invalid(format!(
                                    "urlPattern protocol {text:?} is not interceptable"
                                )));
                            }
                            let ok = !text.is_empty()
                                && text.bytes().next().map(|b| b.is_ascii_alphabetic()).unwrap_or(false)
                                && text.bytes().all(|b| {
                                    b.is_ascii_alphanumeric()
                                        || matches!(b, b'+' | b'-' | b'.')
                                });
                            if !ok {
                                return Err(invalid(format!(
                                    "invalid urlPattern protocol {text:?}"
                                )));
                            }
                        }
                        "hostname" => {
                            if text.is_empty()
                                || text.bytes().any(|b| {
                                    matches!(b, b'/' | b'?' | b'#' | b':' | b' ' | b'@')
                                })
                            {
                                return Err(invalid(format!(
                                    "invalid urlPattern hostname {text:?}"
                                )));
                            }
                        }
                        "port" => {
                            let ok = !text.is_empty()
                                && text.bytes().all(|b| b.is_ascii_digit())
                                && text.parse::<u32>().map(|p| p <= 65535).unwrap_or(false);
                            if !ok {
                                return Err(invalid(format!(
                                    "invalid urlPattern port {text:?}"
                                )));
                            }
                        }
                        "pathname" => {
                            if text.contains(['?', '#']) {
                                return Err(invalid(format!(
                                    "invalid urlPattern pathname {text:?}"
                                )));
                            }
                        }
                        "search" => {
                            if text.contains('#') {
                                return Err(invalid(format!(
                                    "invalid urlPattern search {text:?}"
                                )));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        other => {
            return Err(invalid(format!(
                "urlPattern \"type\" must be string/pattern, got {other:?}"
            )))
        }
    }
    Ok(())
}

fn validate_event_names(params: &Value) -> Result<Vec<String>, BiDiError> {
    let events = req_array(params, "events")?;
    if events.is_empty() {
        return Err(invalid("\"events\" must not be an empty array"));
    }
    let mut names = Vec::new();
    for event in events {
        let name = event
            .as_str()
            .ok_or_else(|| invalid("event names must be strings"))?;
        let known = SUPPORTED_EVENTS.contains(&name)
            || SUPPORTED_EVENTS
                .iter()
                .any(|e| e.split('.').next() == Some(name));
        if !known {
            return Err(invalid(format!(
                "event {name:?} is not supported by rapidon-driver; \
                 supported events: {}",
                SUPPORTED_EVENTS.join(", ")
            )));
        }
        names.push(name.to_string());
    }
    Ok(names)
}

fn expand_event_names(names: &[String]) -> HashSet<String> {
    let mut expanded = HashSet::new();
    for name in names {
        if SUPPORTED_EVENTS.contains(&name.as_str()) {
            expanded.insert(name.clone());
        } else {
            for event in SUPPORTED_EVENTS {
                if event.split('.').next() == Some(name.as_str()) {
                    expanded.insert(event.to_string());
                }
            }
        }
    }
    expanded
}

fn validate_params(method: &str, params: &Value) -> Result<(), BiDiError> {
    if !params.is_object() {
        return Err(invalid("command \"params\" must be an object"));
    }
    match method {
        "session.status" | "session.end" | "browser.close"
        | "browser.getClientWindows" | "browser.getUserContexts" => Ok(()),
        "session.new" => {
            opt_object(params, "capabilities")?;
            Ok(())
        }
        "session.subscribe" => {
            validate_event_names(params)?;
            validate_scope(params)
        }
        "session.unsubscribe" => {
            let has_events = params.get("events").is_some();
            let has_subscriptions = params.get("subscriptions").is_some();
            if !has_events && !has_subscriptions {
                return Err(invalid(
                    "one of \"events\"/\"subscriptions\" is required",
                ));
            }
            // Both present is valid: subscriptions takes
            // precedence in the handler (spec/WPT).
            if has_events {
                validate_event_names(params)?;
                validate_scope(params)?;
            }
            if let Some(ids) = opt_array(params, "subscriptions")? {
                if ids.is_empty() {
                    return Err(invalid(
                        "\"subscriptions\" must not be an empty array",
                    ));
                }
                for id in ids {
                    if id.as_str().is_none() {
                        return Err(invalid(
                            "\"subscriptions\" entries must be strings",
                        ));
                    }
                }
            }
            Ok(())
        }
        "browsingContext.getTree" => {
            if let Some(root) = params.get("root") {
                if root.as_str().is_none() {
                    return Err(invalid(
                        "\"root\" must be a string",
                    ));
                }
            }
            if let Some(depth) = params.get("maxDepth") {
                if depth.as_u64().is_none() {
                    return Err(invalid(
                        "\"maxDepth\" must be a non-negative integer",
                    ));
                }
            }
            Ok(())
        }
        "browsingContext.create" => {
            req_enum(params, "type", &["tab", "window"])?;
            opt_str(params, "referenceContext")?;
            opt_str(params, "userContext")?;
            opt_bool(params, "background")?;
            if params.get("referenceContext").is_some()
                && params.get("userContext").is_some()
            {
                // Both may be present only if they agree; the
                // handler checks the reference's user context.
            }
            Ok(())
        }
        "browsingContext.close" => {
            validate_context_field(params)?;
            opt_bool(params, "promptUnload")?;
            Ok(())
        }
        "browsingContext.navigate" => {
            validate_context_field(params)?;
            let url = req_str(params, "url")?;
            validate_navigate_url(url)?;
            opt_enum(params, "wait", &["none", "interactive", "complete"])?;
            Ok(())
        }
        "browsingContext.reload" => {
            validate_context_field(params)?;
            opt_bool(params, "ignoreCache")?;
            opt_enum(params, "wait", &["none", "interactive", "complete"])?;
            Ok(())
        }
        "browsingContext.traverseHistory" => {
            validate_context_field(params)?;
            let delta = params
                .get("delta")
                .ok_or_else(|| invalid("missing required \"delta\" parameter"))?;
            int_value(delta, "delta")?;
            Ok(())
        }
        "browsingContext.activate" => validate_context_field(params),
        "browsingContext.captureScreenshot" => {
            validate_context_field(params)?;
            opt_enum(params, "origin", &["viewport", "document"])?;
            if let Some(clip) = opt_object(params, "clip")? {
                let clip = Value::Object(clip.clone());
                let kind = req_enum(&clip, "type", &["box", "element"])?;
                if kind == "box" {
                    for key in ["x", "y", "width", "height"] {
                        if opt_num(&clip, key)?.is_none() {
                            return Err(invalid(format!(
                                "clip box requires numeric \"{key}\""
                            )));
                        }
                    }
                } else {
                    let element = clip
                        .get("element")
                        .and_then(|v| v.as_object())
                        .ok_or_else(|| invalid("clip \"element\" must be an object"))?;
                    if element.get("sharedId").and_then(|v| v.as_str()).is_none()
                        && element.get("handle").and_then(|v| v.as_str()).is_none()
                    {
                        return Err(invalid(
                            "clip element requires string \"sharedId\"",
                        ));
                    }
                    if let Some(shared) = element.get("sharedId") {
                        if shared.as_str().is_none() {
                            return Err(invalid("\"sharedId\" must be a string"));
                        }
                    }
                }
            }
            if let Some(format) = opt_object(params, "format")? {
                let format = Value::Object(format.clone());
                if format.get("type").and_then(|v| v.as_str()).is_none() {
                    return Err(invalid("\"format.type\" must be a string"));
                }
                if let Some(quality) = opt_num(&format, "quality")? {
                    if !(0.0..=1.0).contains(&quality) {
                        return Err(invalid("\"format.quality\" must be within 0..1"));
                    }
                }
            }
            if let Some(size) = opt_object(params, "imageSize")? {
                let size = Value::Object(size.clone());
                for key in ["maxWidth", "maxHeight"] {
                    if let Some(value) = opt_int(&size, key)? {
                        if value <= 0 {
                            return Err(invalid(format!(
                                "\"imageSize.{key}\" must be positive"
                            )));
                        }
                    }
                }
            }
            Ok(())
        }
        "browsingContext.print" => {
            validate_context_field(params)?;
            opt_bool(params, "background")?;
            opt_enum(params, "orientation", &["portrait", "landscape"])?;
            if let Some(scale) = opt_num(params, "scale")? {
                if !(0.1..=2.0).contains(&scale) {
                    return Err(invalid("\"scale\" must be within 0.1..2"));
                }
            }
            opt_bool(params, "shrinkToFit")?;
            if let Some(page) = opt_object(params, "page")? {
                let page = Value::Object(page.clone());
                for key in ["width", "height"] {
                    if let Some(value) = opt_num(&page, key)? {
                        if value < 0.035 {
                            return Err(invalid(format!(
                                "\"page.{key}\" is too small"
                            )));
                        }
                    }
                }
            }
            if let Some(margin) = opt_object(params, "margin")? {
                let margin = Value::Object(margin.clone());
                for key in ["top", "bottom", "left", "right"] {
                    if let Some(value) = opt_num(&margin, key)? {
                        if value < 0.0 {
                            return Err(invalid(format!(
                                "\"margin.{key}\" must not be negative"
                            )));
                        }
                    }
                }
            }
            if let Some(ranges) = opt_array(params, "pageRanges")? {
                for range in ranges {
                    match range {
                        Value::Number(_) => {
                            let page = int_value(range, "pageRanges")?;
                            if page < 1 {
                                return Err(invalid(
                                    "\"pageRanges\" entries must be positive",
                                ));
                            }
                        }
                        Value::String(text) => {
                            let parts: Vec<&str> = text.split('-').collect();
                            let parse = |s: &str| s.parse::<i64>().ok().filter(|n| *n >= 1);
                            let ok = match parts.as_slice() {
                                [single] => parse(single).is_some(),
                                [start, end] => match (parse(start), parse(end)) {
                                    (Some(start), Some(end)) => end >= start,
                                    _ => false,
                                },
                                _ => false,
                            };
                            if !ok {
                                return Err(invalid(format!(
                                    "invalid page range {text:?}"
                                )));
                            }
                        }
                        _ => {
                            return Err(invalid(
                                "\"pageRanges\" entries must be numbers or strings",
                            ))
                        }
                    }
                }
            }
            Ok(())
        }
        "browsingContext.setViewport" => {
            let has_context = params.get("context").is_some();
            let has_user_contexts = params.get("userContexts").is_some();
            if has_context == has_user_contexts {
                return Err(invalid(
                    "exactly one of \"context\"/\"userContexts\" \
                     is required",
                ));
            }
            if has_context {
                validate_context_field(params)?;
            } else {
                scope_list(params, "userContexts")?;
            }
            if let Some(viewport) =
                opt_nullable_object(params, "viewport")?
            {
                let viewport = Value::Object(viewport.clone());
                for key in ["width", "height"] {
                    let value = viewport.get(key).ok_or_else(|| {
                        invalid(format!(
                            "\"viewport.{key}\" is required"
                        ))
                    })?;
                    if int_value(value, key)? < 0 {
                        return Err(invalid(format!(
                            "\"viewport.{key}\" must not be negative"
                        )));
                    }
                }
            }
            if let Some(dpr) = opt_num(params, "devicePixelRatio")? {
                if dpr <= 0.0 {
                    return Err(invalid(
                        "\"devicePixelRatio\" must be positive",
                    ));
                }
            }
            Ok(())
        }
        "browsingContext.locateNodes" => {
            validate_context_field(params)?;
            let locator = req_object(params, "locator")?;
            let locator = Value::Object(locator.clone());
            let kind = req_enum(
                &locator,
                "type",
                &["css", "xpath", "innerText", "accessibility", "context"],
            )?;
            match kind {
                "css" | "xpath" => {
                    req_str(&locator, "value")?;
                }
                "innerText" => {
                    req_str(&locator, "value")?;
                    opt_bool(&locator, "ignoreCase")?;
                    opt_enum(&locator, "matchType", &["full", "partial"])?;
                    if let Some(max_depth) = opt_int(&locator, "maxDepth")? {
                        if max_depth < 0 {
                            return Err(invalid("\"maxDepth\" must not be negative"));
                        }
                    }
                }
                "accessibility" => {
                    let value = req_object(&locator, "value")?;
                    let value = Value::Object(value.clone());
                    opt_str(&value, "name")?;
                    opt_str(&value, "role")?;
                    // Missing name+role is "invalid selector" in
                    // the handler, not invalid argument.
                }
                "context" => {
                    let value = req_object(&locator, "value")?;
                    if value.get("context").and_then(|v| v.as_str()).is_none() {
                        return Err(invalid(
                            "context locator requires string \"value.context\"",
                        ));
                    }
                }
                _ => unreachable!(),
            }
            if let Some(count) = opt_int(params, "maxNodeCount")? {
                if count < 1 {
                    return Err(invalid("\"maxNodeCount\" must be positive"));
                }
            }
            if let Some(start_nodes) = opt_array(params, "startNodes")? {
                if start_nodes.is_empty() {
                    return Err(invalid("\"startNodes\" must not be empty"));
                }
                for node in start_nodes {
                    // WPT and clients send bare {sharedId}
                    // references as well as {type:"node",...}.
                    let bare_reference = node
                        .get("sharedId")
                        .and_then(|v| v.as_str())
                        .is_some()
                        || node
                            .get("handle")
                            .and_then(|v| v.as_str())
                            .is_some();
                    if node.get("type").is_none() && bare_reference {
                        continue;
                    }
                    validate_local_value(node)?;
                    if node.get("type").and_then(|v| v.as_str())
                        != Some("node")
                    {
                        return Err(invalid(
                            "\"startNodes\" entries must be node values",
                        ));
                    }
                }
            }
            opt_enum(params, "resultOwnership", &["root", "none"])?;
            if let Some(options) = params.get("serializationOptions") {
                validate_serialization_options(options)?;
            }
            Ok(())
        }
        "browsingContext.handleUserPrompt" => {
            validate_context_field(params)?;
            opt_bool(params, "accept")?;
            opt_str(params, "userText")?;
            Ok(())
        }
        "browsingContext.setBypassCSP" => {
            req_bool(params, "bypass")?;
            validate_scope(params)
        }
        "browsingContext.startScreencast" => {
            validate_context_field(params)?;
            opt_nullable_str(params, "mimeType")?;
            opt_nullable_str(params, "destinationFolder")?;
            opt_bool(params, "audio")?;
            if let Some(video) = opt_nullable_object(params, "video")? {
                let video = Value::Object(video.clone());
                for key in ["frameRate", "height", "width"] {
                    if let Some(value) = opt_int(&video, key)? {
                        if value < 0 {
                            return Err(invalid(format!(
                                "\"video.{key}\" must not be negative"
                            )));
                        }
                    }
                }
            }
            if let Some(resize) = opt_object(params, "resize")? {
                let resize = Value::Object(resize.clone());
                for key in ["width", "height"] {
                    let value = resize
                        .get(key)
                        .ok_or_else(|| invalid(format!("\"resize.{key}\" is required")))?;
                    if int_value(value, key)? <= 0 {
                        return Err(invalid(format!(
                            "\"resize.{key}\" must be positive"
                        )));
                    }
                }
            }
            if let Some(quality) = opt_num(params, "quality")? {
                if !(0.0..=1.0).contains(&quality) {
                    return Err(invalid("\"quality\" must be within 0..1"));
                }
            }
            Ok(())
        }
        "browsingContext.stopScreencast" => {
            req_str(params, "screencast")?;
            Ok(())
        }
        "script.evaluate" => {
            validate_script_common(params)?;
            req_str(params, "expression")?;
            Ok(())
        }
        "script.callFunction" => {
            validate_script_common(params)?;
            req_str(params, "functionDeclaration")?;
            if let Some(arguments) = opt_array(params, "arguments")? {
                for argument in arguments {
                    validate_local_value(argument)?;
                }
            }
            if let Some(this) = params.get("this") {
                validate_local_value(this)?;
            }
            Ok(())
        }
        "script.addPreloadScript" => {
            req_str(params, "functionDeclaration")?;
            if let Some(arguments) = opt_array(params, "arguments")? {
                for argument in arguments {
                    validate_local_value(argument)?;
                }
            }
            if let Some(sandbox) = params.get("sandbox") {
                if !sandbox.is_null() && sandbox.as_str().is_none() {
                    return Err(invalid("\"sandbox\" must be a string or null"));
                }
            }
            validate_scope(params)
        }
        "script.removePreloadScript" => {
            req_str(params, "script")?;
            Ok(())
        }
        "script.getRealms" => {
            opt_str(params, "context")?;
            opt_enum(
                params,
                "type",
                &[
                    "window",
                    "dedicated-worker",
                    "shared-worker",
                    "service-worker",
                ],
            )?;
            Ok(())
        }
        "script.disown" => {
            validate_target(params)?;
            let handles = req_array(params, "handles")?;
            for handle in handles {
                if handle.as_str().is_none() {
                    return Err(invalid("\"handles\" entries must be strings"));
                }
            }
            Ok(())
        }
        "input.performActions" => {
            validate_context_field(params)?;
            req_array(params, "actions")?;
            Ok(())
        }
        "input.releaseActions" => validate_context_field(params),
        "input.setFiles" => {
            validate_context_field(params)?;
            let element = req_object(params, "element")?;
            if element.get("sharedId").and_then(|v| v.as_str()).is_none()
                && element.get("handle").and_then(|v| v.as_str()).is_none()
            {
                return Err(invalid(
                    "setFiles \"element\" requires string \"sharedId\"",
                ));
            }
            if let Some(shared) = element.get("sharedId") {
                if shared.as_str().is_none() {
                    return Err(invalid("\"sharedId\" must be a string"));
                }
            }
            // "files" shape is checked in the handler after the
            // element probe: an unknown element is "no such
            // node" even when files is also malformed (WPT).
            Ok(())
        }
        "storage.getCookies" | "storage.deleteCookies" => {
            validate_cookie_filter(params)?;
            validate_partition(params)
        }
        "storage.setCookie" => {
            let cookie = params
                .get("cookie")
                .ok_or_else(|| invalid("missing required \"cookie\" parameter"))?;
            validate_cookie_object(cookie, false)?;
            validate_partition(params)
        }
        "emulation.setGeolocationOverride" => {
            validate_scope(params)?;
            validate_geolocation(params)
        }
        "emulation.setTimezoneOverride" => {
            validate_scope(params)?;
            if !params.as_object().map(|o| o.contains_key("timezone")).unwrap_or(false) {
                return Err(invalid("missing required \"timezone\" parameter"));
            }
            if let Some(timezone) = opt_nullable_str(params, "timezone")? {
                validate_timezone_text(timezone)?;
            }
            Ok(())
        }
        "emulation.setLocaleOverride" => {
            validate_scope(params)?;
            if !params.as_object().map(|o| o.contains_key("locale")).unwrap_or(false) {
                return Err(invalid("missing required \"locale\" parameter"));
            }
            if let Some(locale) = opt_nullable_str(params, "locale")? {
                validate_locale_text(locale)?;
            }
            Ok(())
        }
        "emulation.setNetworkConditions" => {
            validate_scope(params)?;
            if !params
                .as_object()
                .map(|o| o.contains_key("networkConditions"))
                .unwrap_or(false)
            {
                return Err(invalid(
                    "missing required \"networkConditions\" parameter",
                ));
            }
            if let Some(conditions) =
                opt_nullable_object(params, "networkConditions")?
            {
                match conditions.get("type").and_then(|v| v.as_str()) {
                    Some("offline") => {}
                    _ => {
                        return Err(invalid(
                            "\"networkConditions.type\" must be \"offline\"",
                        ))
                    }
                }
            }
            Ok(())
        }
        "emulation.setMediaFeaturesOverride" => {
            validate_scope(params)?;
            validate_media_features(params)
        }
        "emulation.setScreenOrientationOverride" => {
            validate_scope(params)?;
            let orientation = req_object(params, "screenOrientation")?;
            let orientation = Value::Object(orientation.clone());
            req_enum(&orientation, "natural", &["portrait", "landscape"])?;
            req_enum(
                &orientation,
                "type",
                &[
                    "portrait-primary",
                    "portrait-secondary",
                    "landscape-primary",
                    "landscape-secondary",
                ],
            )?;
            Ok(())
        }
        "emulation.setTouchOverride" => {
            validate_scope(params)?;
            if !params
                .as_object()
                .map(|o| o.contains_key("maxTouchPoints"))
                .unwrap_or(false)
            {
                return Err(invalid(
                    "missing required \"maxTouchPoints\" parameter",
                ));
            }
            match params.get("maxTouchPoints") {
                Some(Value::Null) => Ok(()),
                Some(value) => {
                    if int_value(value, "maxTouchPoints")? < 0 {
                        return Err(invalid(
                            "\"maxTouchPoints\" must not be negative",
                        ));
                    }
                    Ok(())
                }
                None => unreachable!(),
            }
        }
        "emulation.setUserAgentOverride" => {
            validate_scope(params)?;
            if !params.as_object().map(|o| o.contains_key("userAgent")).unwrap_or(false) {
                return Err(invalid("missing required \"userAgent\" parameter"));
            }
            opt_nullable_str(params, "userAgent")?;
            Ok(())
        }
        "emulation.setScriptingEnabled" => {
            validate_scope(params)?;
            if params.get("contexts").is_none()
                && params.get("userContexts").is_none()
            {
                return Err(invalid(
                    "one of \"contexts\"/\"userContexts\" is required",
                ));
            }
            match params.get("enabled") {
                Some(Value::Bool(false)) | Some(Value::Null) => Ok(()),
                _ => Err(invalid("\"enabled\" must be false or null")),
            }
        }
        "emulation.setViewportMetaOverride" => {
            validate_scope(params)?;
            match params.get("viewportMeta") {
                Some(Value::Bool(true)) | Some(Value::Null) => Ok(()),
                _ => Err(invalid("\"viewportMeta\" must be true or null")),
            }
        }
        "emulation.setForcedColorsModeThemeOverride" => {
            validate_scope(params)?;
            opt_nullable_str(params, "theme")?;
            Ok(())
        }
        "emulation.setScrollbarTypeOverride" => {
            validate_scope(params)?;
            if !params.as_object().map(|o| o.contains_key("scrollbarType")).unwrap_or(false) {
                return Err(invalid("missing required \"scrollbarType\" parameter"));
            }
            match opt_nullable_str(params, "scrollbarType")? {
                None | Some("classic" | "overlay") => Ok(()),
                Some(other) => Err(invalid(format!(
                    "\"scrollbarType\" must be classic/overlay, got {other:?}"
                ))),
            }
        }
        "emulation.setTextLayoutModeOverride" => {
            validate_scope(params)?;
            if !params.as_object().map(|o| o.contains_key("textLayoutMode")).unwrap_or(false) {
                return Err(invalid("missing required \"textLayoutMode\" parameter"));
            }
            match opt_nullable_str(params, "textLayoutMode")? {
                None | Some("mobile") => Ok(()),
                Some(other) => Err(invalid(format!(
                    "\"textLayoutMode\" must be \"mobile\", got {other:?}"
                ))),
            }
        }
        "emulation.setScreenSettingsOverride" => {
            validate_scope(params)?;
            if !params.as_object().map(|o| o.contains_key("screenArea")).unwrap_or(false) {
                return Err(invalid("missing required \"screenArea\" parameter"));
            }
            if let Some(area) = opt_nullable_object(params, "screenArea")? {
                let area = Value::Object(area.clone());
                for key in ["width", "height"] {
                    let value = area
                        .get(key)
                        .ok_or_else(|| invalid(format!("\"screenArea.{key}\" is required")))?;
                    if int_value(value, key)? < 0 {
                        return Err(invalid(format!(
                            "\"screenArea.{key}\" must not be negative"
                        )));
                    }
                }
            }
            Ok(())
        }
        "permissions.setPermission" => {
            let descriptor = req_object(params, "descriptor")?;
            let name = descriptor
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| invalid("\"descriptor.name\" must be a string"))?;
            const PERMISSIONS: &[&str] = &[
                "accelerometer",
                "accessibility-events",
                "ambient-light-sensor",
                "background-fetch",
                "background-sync",
                "bluetooth",
                "camera",
                "clipboard-read",
                "clipboard-write",
                "display-capture",
                "geolocation",
                "gyroscope",
                "idle-detection",
                "local-fonts",
                "magnetometer",
                "microphone",
                "midi",
                "nfc",
                "notifications",
                "payment-handler",
                "persistent-storage",
                "push",
                "screen-wake-lock",
                "speaker-selection",
                "storage-access",
                "top-level-storage-access",
                "window-management",
            ];
            if !PERMISSIONS.contains(&name) {
                return Err(invalid(format!("unknown permission {name:?}")));
            }
            req_enum(params, "state", &["granted", "denied", "prompt"])?;
            req_str(params, "origin")?;
            opt_str(params, "userContext")?;
            Ok(())
        }
        "browser.setClientWindowState" => {
            req_str(params, "clientWindow")?;
            req_enum(
                params,
                "state",
                &["normal", "maximized", "minimized", "fullscreen"],
            )?;
            for key in ["x", "y"] {
                opt_int(params, key)?;
            }
            for key in ["width", "height"] {
                if let Some(value) = opt_int(params, key)? {
                    if value < 0 {
                        return Err(invalid(format!(
                            "\"{key}\" must not be negative"
                        )));
                    }
                }
            }
            Ok(())
        }
        "browser.createUserContext" => {
            opt_bool(params, "acceptInsecureCerts")?;
            if let Some(proxy) = params.get("proxy") {
                validate_proxy(proxy)?;
            }
            if let Some(behavior) = params.get("unhandledPromptBehavior") {
                validate_unhandled_prompt_behavior(behavior)?;
            }
            Ok(())
        }
        "browser.removeUserContext" => {
            let user = req_str(params, "userContext")?;
            if user == "default" {
                return Err(invalid(
                    "the default user context cannot be removed",
                ));
            }
            Ok(())
        }
        "browser.setDownloadBehavior" => {
            scope_list(params, "userContexts")?;
            if !params
                .as_object()
                .map(|o| o.contains_key("downloadBehavior"))
                .unwrap_or(false)
            {
                return Err(invalid(
                    "missing required \"downloadBehavior\" parameter",
                ));
            }
            if let Some(behavior) =
                opt_nullable_object(params, "downloadBehavior")?
            {
                let behavior = Value::Object(behavior.clone());
                let kind = req_enum(&behavior, "type", &["allowed", "denied"])?;
                if kind == "allowed" {
                    match behavior.get("destinationFolder") {
                        Some(Value::String(_)) => {}
                        _ => {
                            return Err(invalid(
                                "allowed downloadBehavior requires string \"destinationFolder\"",
                            ))
                        }
                    }
                }
            }
            Ok(())
        }
        "network.addIntercept" => {
            validate_scope(params)?;
            let phases = req_array(params, "phases")?;
            if phases.is_empty() {
                return Err(invalid("\"phases\" must not be empty"));
            }
            for phase in phases {
                match phase.as_str() {
                    Some("beforeRequestSent" | "responseStarted" | "authRequired") => {}
                    _ => {
                        return Err(invalid(format!(
                            "invalid intercept phase {phase:?}"
                        )))
                    }
                }
            }
            if let Some(patterns) = opt_array(params, "urlPatterns")? {
                for pattern in patterns {
                    validate_url_pattern(pattern)?;
                }
            }
            Ok(())
        }
        "network.removeIntercept" => {
            req_str(params, "intercept")?;
            Ok(())
        }
        "network.continueRequest" => {
            req_str(params, "request")?;
            opt_str(params, "method")?;
            if let Some(method) = params.get("method").and_then(|v| v.as_str()) {
                validate_header_name(method)?;
            }
            if let Some(url) = opt_str(params, "url")? {
                validate_url_text(url)?;
            }
            validate_headers(params, false)?;
            validate_cookies(params)?;
            if let Some(body) = params.get("body") {
                validate_bytes_value(body, "body")?;
            }
            Ok(())
        }
        "network.failRequest" => {
            req_str(params, "request")?;
            Ok(())
        }
        "network.provideResponse" | "network.continueResponse" => {
            req_str(params, "request")?;
            if let Some(status) = opt_int(params, "statusCode")? {
                if status < 0 {
                    return Err(invalid("\"statusCode\" must not be negative"));
                }
            }
            opt_str(params, "reasonPhrase")?;
            validate_headers(params, false)?;
            validate_cookies(params)?;
            if method == "network.provideResponse" {
                if let Some(body) = params.get("body") {
                    validate_bytes_value(body, "body")?;
                }
            }
            if let Some(credentials) = opt_object(params, "credentials")? {
                let credentials = Value::Object(credentials.clone());
                req_enum(&credentials, "type", &["password"])?;
                req_str(&credentials, "username")?;
                req_str(&credentials, "password")?;
            }
            Ok(())
        }
        "network.continueWithAuth" => {
            req_str(params, "request")?;
            let action = req_enum(
                params,
                "action",
                &["provideCredentials", "cancel", "default"],
            )?;
            if action == "provideCredentials" {
                let credentials = req_object(params, "credentials")?;
                let credentials = Value::Object(credentials.clone());
                req_enum(&credentials, "type", &["password"])?;
                req_str(&credentials, "username")?;
                req_str(&credentials, "password")?;
            }
            Ok(())
        }
        "network.addDataCollector" => {
            validate_scope(params)?;
            let data_types = req_array(params, "dataTypes")?;
            if data_types.is_empty() {
                return Err(invalid("\"dataTypes\" must not be empty"));
            }
            for data_type in data_types {
                match data_type.as_str() {
                    Some("request" | "response") => {}
                    _ => {
                        return Err(invalid(format!(
                            "invalid data type {data_type:?}"
                        )))
                    }
                }
            }
            let max_size = params
                .get("maxEncodedDataSize")
                .ok_or_else(|| invalid("missing required \"maxEncodedDataSize\" parameter"))?;
            let max_size_value =
                int_value(max_size, "maxEncodedDataSize")?;
            // The collector's total budget is bounded; a
            // per-item cap beyond it is invalid argument.
            if max_size_value > 1_000_000_000 {
                return Err(invalid(
                    "\"maxEncodedDataSize\" exceeds the maximum \
                     total collector size",
                ));
            }
            if max_size_value <= 0 {
                return Err(invalid(
                    "\"maxEncodedDataSize\" must be positive",
                ));
            }
            opt_enum(params, "collectorType", &["blob"])?;
            Ok(())
        }
        "network.getData" => {
            req_str(params, "request")?;
            req_enum(params, "dataType", &["request", "response"])?;
            opt_str(params, "collector")?;
            opt_bool(params, "disown")?;
            if params.get("disown").and_then(|v| v.as_bool()) == Some(true)
                && params.get("collector").is_none()
            {
                return Err(invalid(
                    "\"disown\" requires a \"collector\"",
                ));
            }
            Ok(())
        }
        "network.disownData" => {
            req_str(params, "request")?;
            req_enum(params, "dataType", &["request", "response"])?;
            req_str(params, "collector")?;
            Ok(())
        }
        "network.removeDataCollector" => {
            req_str(params, "collector")?;
            Ok(())
        }
        "network.setExtraHeaders" => {
            validate_scope(params)?;
            validate_headers(params, true)
        }
        "network.setCacheBehavior" => {
            validate_scope(params)?;
            req_enum(params, "cacheBehavior", &["default", "bypass"])?;
            Ok(())
        }
        _ if method.starts_with("bluetooth.") => {
            // Well-formed calls still report the missing Web
            // Bluetooth surface in dispatch; malformed ones are
            // invalid argument first.
            validate_context_field(params)?;
            for key in ["address", "service", "characteristic", "descriptor"] {
                opt_str(params, key)?;
            }
            opt_bool(params, "connected")?;
            opt_bool(params, "known")?;
            Ok(())
        }
        _ if method.starts_with("webExtension.") => {
            if method == "webExtension.install" {
                let extension = req_object(params, "extensionData")?;
                let extension = Value::Object(extension.clone());
                let kind = req_enum(
                    &extension,
                    "type",
                    &["path", "archivePath", "base64"],
                )?;
                match kind {
                    "path" | "archivePath" => {
                        req_str(&extension, "path")?;
                    }
                    _ => {
                        req_str(&extension, "value")?;
                    }
                }
            } else if method == "webExtension.uninstall" {
                req_str(params, "extension")?;
            }
            Ok(())
        }
        _ if method.starts_with("userAgentClientHints.") => {
            validate_scope(params)?;
            opt_nullable_object(params, "clientHints")?;
            Ok(())
        }
        _ => Ok(()),
    }
}


// ---------------------------------------------------------------------
// Command dispatch. Returns (result, close_connection).
// ---------------------------------------------------------------------

fn dispatch(
    conn: &mut Connection,
    method: &str,
    params: &Value,
) -> Result<(Value, bool), BiDiError> {
    // B1: strict parameter shapes before anything else, so a
    // malformed call is invalid argument even when the
    // operation itself is unsupported or the target is gone.
    validate_params(method, params)?;
    let result = match method {
        // ---- session ----
        "session.status" => json!({
            "ready": conn.server.ready(),
            "message": format!("RAPIDON driver {VERSION} ready"),
        }),
        "session.new" => {
            if conn.session_id.is_some() {
                return Err(BiDiError::new(
                    "session not created",
                    "this BiDi connection already has a session",
                ));
            }
            let capabilities = params
                .get("capabilities")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let body = json!({"capabilities": capabilities});
            let value = conn
                .server
                .create_session(&body, conn.host.as_deref())
                .map_err(BiDiError::from)?;
            let session_id = value
                .get("sessionId")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            conn.session_id = Some(session_id.clone());
            // A new session's event sequence starts at zero;
            // a cursor left over from a previous session on
            // this connection would suppress every event
            // until the new sequence passed it.
            {
                let mut shared = conn.shared.lock().unwrap();
                shared.event_cursor = 0;
                shared.buffered_events.clear();
                shared.pending_events.clear();
            }
            json!({
                "sessionId": session_id,
                "capabilities": value.get("capabilities").cloned().unwrap_or(json!({})),
            })
        }
        "session.end" => {
            {
                let mut shared = conn.shared.lock().unwrap();
                shared.event_cursor = 0;
                shared.buffered_events.clear();
                shared.pending_events.clear();
                shared.subscriptions.clear();
            }
            if let Some(id) = conn.session_id.take() {
                let _ = conn.server.delete_session(&id);
            }
            return Ok((json!({}), true));
        }
        "session.subscribe" => {
            conn.require_session()?;
            let names = expand_event_names(&validate_event_names(params)?);
            // Existence of the scope, with spec error names;
            // a failed subscribe registers nothing.
            conn.validate_contexts_param(params)?;
            let contexts = scope_list(params, "contexts")?
                .map(|items| items.into_iter().collect::<HashSet<_>>());
            let user_contexts = scope_list(params, "userContexts")?
                .map(|items| items.into_iter().collect::<HashSet<_>>());
            if std::env::var_os("RAPIDON_DEBUG_EVENTS").is_some() {
                eprintln!(
                    "subscribe conn={:p} events={names:?}",
                    Arc::as_ptr(&conn.shared)
                );
            }
            let wants_log = names.contains("log.entryAdded");
            let wants_context_created =
                names.contains("browsingContext.contextCreated");
            let wants_realm_created =
                names.contains("script.realmCreated");
            let subscription = {
                let mut shared = conn.shared.lock().unwrap();
                shared.next_subscription += 1;
                let id = format!("subscription-{}", shared.next_subscription);
                shared.subscriptions.push(Subscription {
                    id: id.clone(),
                    events: names,
                    contexts,
                    user_contexts,
                });
                id
            };
            if wants_log {
                // Install the console/error hook now (and the driver
                // reinstalls it after later navigations).
                let _ = conn.command(Op::BiDiEnableLog);
            }
            // No baseline: events that already occurred are
            // in the event buffer (push_events drains even
            // without a subscription) and this subscription
            // receives the buffered ones it matches, in
            // order, before newer events (round 9). The old
            // first-subscribe baseline discarded them.
            // Spec subscribe steps: contexts and realms that
            // already exist are reported to the new
            // subscription (scope filtering happens when the
            // queued events are pushed).
            if wants_context_created || wants_realm_created {
                if let Ok(existing) = conn.contexts() {
                    let mut queued: Vec<(String, Value)> = Vec::new();
                    if wants_context_created {
                        for entry in &existing {
                            queued.push((
                                "browsingContext.contextCreated"
                                    .to_string(),
                                json!({
                                    "context": entry.get("context")
                                        .cloned().unwrap_or(Value::Null),
                                    "url": entry.get("url").cloned()
                                        .unwrap_or(json!("")),
                                    "parent": entry.get("parent")
                                        .cloned().unwrap_or(Value::Null),
                                    "userContext": entry
                                        .get("userContext").cloned()
                                        .unwrap_or(json!("default")),
                                    "clientWindow": entry
                                        .get("clientWindow").cloned()
                                        .unwrap_or(Value::Null),
                                    "originalOpener": Value::Null,
                                    "hasPlannedNavigation": false,
                                    "__rapidonSynthetic": true,
                                }),
                            ));
                        }
                    }
                    if wants_realm_created {
                        for entry in &existing {
                            if entry
                                .get("hasRealm")
                                .and_then(|v| v.as_bool())
                                == Some(false)
                            {
                                continue;
                            }
                            let context = entry
                                .get("context")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default();
                            queued.push((
                                "script.realmCreated".to_string(),
                                json!({
                                    "realm": conn.realm_for(context),
                                    "origin": entry.get("origin")
                                        .cloned().unwrap_or(json!("")),
                                    "type": "window",
                                    "context": context,
                                    "userContext": entry
                                        .get("userContext").cloned()
                                        .unwrap_or(json!("default")),
                                    "__rapidonSynthetic": true,
                                }),
                            ));
                        }
                    }
                    conn.shared
                        .lock()
                        .unwrap()
                        .pending_events
                        .extend(queued);
                }
            }
            json!({"subscription": subscription})
        }
        "session.unsubscribe" => {
            conn.require_session()?;
            if let Some(ids) = params.get("subscriptions").and_then(|v| v.as_array()) {
                let ids: Vec<String> = ids
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                let mut shared = conn.shared.lock().unwrap();
                // Validate all ids first: a failed unsubscribe
                // removes nothing.
                for id in &ids {
                    if !shared.subscriptions.iter().any(|sub| &sub.id == id) {
                        return Err(BiDiError::invalid_argument(format!(
                            "no subscription with id {id:?}"
                        )));
                    }
                }
                shared
                    .subscriptions
                    .retain(|sub| !ids.contains(&sub.id));
            } else {
                let names = expand_event_names(&validate_event_names(params)?);
                let contexts = scope_list(params, "contexts")?
                    .map(|items| items.into_iter().collect::<HashSet<_>>());
                let user_contexts = scope_list(params, "userContexts")?
                    .map(|items| items.into_iter().collect::<HashSet<_>>());
                let mut shared = conn.shared.lock().unwrap();
                // Every named event must be subscribed at
                // exactly this scope; otherwise invalid
                // argument and nothing is removed. (Module
                // unsubscribe after removing one of its events
                // fails for the same reason.)
                for event in &names {
                    let found = shared.subscriptions.iter().any(|sub| {
                        sub.events.contains(event)
                            && sub.contexts == contexts
                            && sub.user_contexts == user_contexts
                    });
                    if !found {
                        return Err(BiDiError::invalid_argument(format!(
                            "not subscribed to {event:?} at this scope"
                        )));
                    }
                }
                for sub in shared.subscriptions.iter_mut() {
                    if sub.contexts == contexts
                        && sub.user_contexts == user_contexts
                    {
                        for event in &names {
                            sub.events.remove(event);
                        }
                    }
                }
                shared.subscriptions.retain(|sub| !sub.events.is_empty());
            }
            json!({})
        }

        // ---- browsingContext ----
        "browsingContext.getTree" => {
            conn.require_session()?;
            let contexts = conn.contexts()?;
            let root = params
                .get("root")
                .and_then(|v| v.as_str())
                .map(|root| root.to_string());
            if let Some(root) = &root {
                if !contexts.iter().any(|c| {
                    c.get("context").and_then(|v| v.as_str())
                        == Some(root.as_str())
                }) {
                    return Err(BiDiError::no_such_frame(root));
                }
            }
            let max_depth = params
                .get("maxDepth")
                .and_then(|v| v.as_u64());
            fn build(
                contexts: &[Value],
                entry: &Value,
                depth: u64,
                max_depth: Option<u64>,
                is_root: bool,
            ) -> Value {
                let context = entry
                    .get("context")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let children = if max_depth == Some(depth) {
                    Value::Null
                } else {
                    Value::Array(
                        contexts
                            .iter()
                            .filter(|child| {
                                child
                                    .get("parent")
                                    .and_then(|v| v.as_str())
                                    == Some(context)
                            })
                            .map(|child| {
                                build(
                                    contexts,
                                    child,
                                    depth + 1,
                                    max_depth,
                                    false,
                                )
                            })
                            .collect(),
                    )
                };
                let mut info = json!({
                    "context": context,
                    "url": entry.get("url").cloned()
                        .unwrap_or(json!("")),
                    "children": children,
                    "userContext": entry.get("userContext")
                        .cloned().unwrap_or(json!("default")),
                    "clientWindow": entry.get("clientWindow")
                        .cloned().unwrap_or(json!(context)),
                    "originalOpener": entry.get("originalOpener")
                        .cloned().unwrap_or(Value::Null),
                    "hasPlannedNavigation": false,
                });
                // Only the requested root carries `parent`;
                // nested children omit it (WPT shape).
                if is_root {
                    info.as_object_mut().unwrap().insert(
                        "parent".to_string(),
                        entry
                            .get("parent")
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                }
                info
            }
            let roots: Vec<&Value> = match &root {
                Some(root) => contexts
                    .iter()
                    .filter(|c| {
                        c.get("context").and_then(|v| v.as_str())
                            == Some(root.as_str())
                    })
                    .collect(),
                None => contexts
                    .iter()
                    .filter(|c| {
                        c.get("parent")
                            .map(|parent| parent.is_null())
                            .unwrap_or(true)
                    })
                    .collect(),
            };
            let tree: Vec<Value> = roots
                .iter()
                .map(|entry| build(&contexts, entry, 0, max_depth, true))
                .collect();
            json!({"contexts": tree})
        }
        "browsingContext.create" => {
            conn.require_session()?;
            let requested_user_context = params
                .get("userContext")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if let Some(user_context) = &requested_user_context {
                if !conn
                    .user_context_ids()?
                    .iter()
                    .any(|id| id == user_context)
                {
                    return Err(BiDiError::new(
                        "no such user context",
                        format!("no such user context: {user_context}"),
                    ));
                }
            }
            let mut reference_user_context: Option<String> = None;
            if let Some(reference) =
                params.get("referenceContext").and_then(|v| v.as_str())
            {
                let contexts = conn.contexts()?;
                let found = contexts.iter().find(|c| {
                    c.get("context").and_then(|v| v.as_str())
                        == Some(reference)
                });
                match found {
                    Some(found) => {
                        reference_user_context = found
                            .get("userContext")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                    }
                    None => {
                        return Err(BiDiError::no_such_frame(reference));
                    }
                }
            }
            // An explicit userContext overrides the
            // referenceContext's user context (spec/WPT).
            let user_context = requested_user_context
                .or(reference_user_context)
                .unwrap_or_else(|| "default".to_string());
            let kind = params
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("tab");
            if kind != "tab" && kind != "window" {
                return Err(BiDiError::invalid_argument(format!(
                    "browsingContext.create type must be \"tab\" or \"window\", got {kind:?}"
                )));
            }
            let value = conn.command(Op::BiDiCreateContext {
                kind: kind.to_string(),
                user_context: user_context.clone(),
            })?;
            let context = value
                .get("handle")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            // background defaults to false: the new context
            // becomes the active one unless background:true.
            if params.get("background").and_then(|v| v.as_bool())
                != Some(true)
            {
                let _ = conn.command(Op::SwitchWindow(context.clone()));
            }
            json!({"context": context, "userContext": user_context})
        }
        "browsingContext.close" => {
            let context = conn.resolve_context(params)?;
            // promptUnload=true runs the document's beforeunload
            // handlers and the session prompt handler decides;
            // false/absent closes without firing them.
            let prompt_unload =
                params.get("promptUnload").and_then(|v| v.as_bool()) == Some(true);
            let remaining = conn.command(Op::BiDiCloseContext {
                context,
                prompt_unload,
            })?;
            let ended = remaining
                .as_array()
                .map(|handles| handles.is_empty())
                .unwrap_or(false);
            if ended {
                if let Some(id) = conn.session_id.take() {
                    conn.server.forget_session(&id);
                }
                return Ok((json!({}), true));
            }
            // Closing the active context leaves no current
            // window in the classic surface; fall back to a
            // remaining context (create switches to the new
            // context by default, so this is the common path).
            if let Some(first) = remaining
                .as_array()
                .and_then(|handles| handles.first())
                .and_then(|v| v.as_str())
            {
                let _ = conn.command(Op::SwitchWindow(
                    first.to_string(),
                ));
            }
            json!({})
        }
        "browsingContext.navigate" => {
            let context = conn.resolve_context(params)?;
            let mut url = str_param(params, "url")?.to_string();
            // Relative references resolve against the current
            // document with the page's own URL parser.
            let has_scheme = url
                .split(':')
                .next()
                .map(|scheme| {
                    !scheme.is_empty()
                        && scheme
                            .bytes()
                            .next()
                            .map(|b| b.is_ascii_alphabetic())
                            .unwrap_or(false)
                        && scheme.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'+' | b'-' | b'.')
                        })
                        && url[scheme.len()..].starts_with(':')
                })
                .unwrap_or(false);
            if !has_scheme {
                let resolved = eval_in(
                    conn,
                    &context,
                    "try { return new URL(arguments[0], \
                       window.location.href).href; } \
                     catch (e) { return null; }",
                    json!([url]),
                )?;
                match resolved.as_str() {
                    Some(resolved) => url = resolved.to_string(),
                    None => {
                        return Err(BiDiError::invalid_argument(
                            format!(
                                "relative URL {url:?} cannot be \
                                 resolved against the current \
                                 document"
                            ),
                        ));
                    }
                }
            }
            if let Some(wait) = params.get("wait").and_then(|v| v.as_str()) {
                if !matches!(wait, "none" | "interactive" | "complete") {
                    return Err(BiDiError::invalid_argument(format!(
                        "wait must be none/interactive/complete, got {wait:?}"
                    )));
                }
            }
            // The driver navigates with its page-load strategy; the
            // readiness wait is therefore at least "complete" for
            // normal sessions (declared, not simulated).
            let value = conn.command(Op::BiDiNavigate {
                context: context.clone(),
                url: url.clone(),
            })?;
            json!({
                "navigation": value.get("navigation").cloned().unwrap_or(Value::Null),
                "url": value.get("url").cloned().unwrap_or(json!(url)),
            })
        }
        "browsingContext.reload" => {
            let context = conn.resolve_context(params)?;
            // ignoreCache: the session handler enables the real
            // cache-bypass surface for this reload only and
            // restores the previous cache behavior afterwards.
            let ignore_cache = params
                .get("ignoreCache")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let value = conn.command(Op::BiDiReload {
                context,
                ignore_cache,
            })?;
            json!({
                "navigation": value.get("navigation").cloned().unwrap_or(Value::Null),
                "url": value.get("url").cloned().unwrap_or(json!("")),
            })
        }
        "browsingContext.traverseHistory" => {
            let context = conn.resolve_context(params)?;
            let delta = params
                .get("delta")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| {
                    BiDiError::invalid_argument("traverseHistory requires integer \"delta\"")
                })?;
            if delta == 0 {
                // delta 0 is a valid no-op (no navigation).
                return Ok((json!({}), false));
            }
            // A delta that cannot land inside the history
            // stack is "no such history entry": with length L
            // and index in [0, L-1], |delta| >= L is always
            // out of range. (The exact index is not exposed
            // by the engine; in-range deltas go to the driver.)
            let length = eval_in(
                conn,
                &context,
                "return window.history ? window.history.length : 1;",
                json!([]),
            )
            .ok()
            .and_then(|v| v.as_i64())
            .unwrap_or(1);
            if delta >= length || delta <= -length {
                return Err(BiDiError::new(
                    "no such history entry",
                    format!(
                        "history delta {delta} is out of range \
                         for a stack of {length}"
                    ),
                ));
            }
            conn.command(Op::BiDiTraverse { context, delta })?;
            json!({})
        }
        "browsingContext.activate" => {
            let context = conn.resolve_context(params)?;
            conn.command(Op::BiDiActivate { context })?;
            json!({})
        }
        "browsingContext.captureScreenshot" => {
            let context = conn.resolve_context(params)?;
            let data = capture_screenshot(conn, &context, params)?;
            json!({"data": data})
        }
        "browsingContext.print" => {
            let context = conn.resolve_context(params)?;
            let mut options = json!({});
            if let Some(orientation) =
                params.get("orientation").and_then(|v| v.as_str())
            {
                options["orientation"] = json!(orientation);
            }
            if let Some(scale) = params.get("scale").and_then(|v| v.as_f64()) {
                options["scale"] = json!(scale);
            }
            if let Some(background) =
                params.get("background").and_then(|v| v.as_bool())
            {
                options["background"] = json!(background);
            }
            if let Some(page) = params.get("page") {
                let mut page_options = json!({});
                if let Some(width) = page.get("width").and_then(|v| v.as_f64()) {
                    page_options["width"] = json!(width);
                }
                if let Some(height) = page.get("height").and_then(|v| v.as_f64()) {
                    page_options["height"] = json!(height);
                }
                options["page"] = page_options;
            }
            if let Some(margin) = params.get("margin") {
                options["margin"] = margin.clone();
            }
            if let Some(ranges) = params.get("pageRanges") {
                options["pageRanges"] = ranges.clone();
            }
            // shrinkToFit reaches the engine PDF exporter via
            // parse_print_options (round 7: was wrongly rejected
            // here although the surface existed).
            if let Some(shrink) =
                params.get("shrinkToFit").and_then(|v| v.as_bool())
            {
                options["shrinkToFit"] = json!(shrink);
            }
            let data = conn.command(Op::BiDiPrint { context, options })?;
            json!({"data": data})
        }
        "browsingContext.setViewport" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            if let Some(dpr) = params
                .get("devicePixelRatio")
                .and_then(|v| v.as_f64())
            {
                if (dpr - 1.0).abs() > f64::EPSILON {
                    return Err(BiDiError::unsupported(
                        "devicePixelRatio other than 1 needs a DPR \
                         surface in the engine (viewport/layout/ \
                         raster scale are fixed at DPR 1; only the \
                         element-region capture takes a scale)",
                    ));
                }
            }
            let (width, height) = match params.get("viewport") {
                Some(Value::Null) | None => (1280.0, 800.0),
                Some(viewport) => (
                    viewport
                        .get("width")
                        .and_then(|v| v.as_f64())
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "viewport requires numeric \"width\"",
                            )
                        })?,
                    viewport
                        .get("height")
                        .and_then(|v| v.as_f64())
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "viewport requires numeric \"height\"",
                            )
                        })?,
                ),
            };
            // Exactly one of context / userContexts (validated).
            let targets: Vec<String> =
                if let Some(context) =
                    params.get("context").and_then(|v| v.as_str())
                {
                    vec![conn.resolve_context(params)?]
                        .into_iter()
                        .map(|_| context.to_string())
                        .collect()
                } else {
                    let wanted: Vec<String> =
                        string_list_param(params, "userContexts");
                    conn.contexts()?
                        .iter()
                        .filter(|c| {
                            c.get("userContext")
                                .and_then(|v| v.as_str())
                                .map(|u| wanted.iter().any(|w| w == u))
                                .unwrap_or(false)
                        })
                        .filter_map(|c| {
                            c.get("context")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                        })
                        .collect()
                };
            for context in targets {
                conn.command(Op::BiDiSetViewport {
                    context,
                    width,
                    height,
                })?;
            }
            json!({})
        }
        "browsingContext.locateNodes" => {
            let context = conn.resolve_context(params)?;
            let locator = params
                .get("locator")
                .ok_or_else(|| BiDiError::invalid_argument("locateNodes requires \"locator\""))?;
            let kind = locator.get("type").and_then(|v| v.as_str()).unwrap_or("");
            // Validate per-locator shape driver-side so bad input
            // is invalid argument, not a page exception.
            match kind {
                "css" => {
                    // The engine selector parser never throws, so
                    // validate with the same grammar check classic
                    // find_element uses (invalid selector, not
                    // an empty node list).
                    let selector = str_param(locator, "value")?;
                    rapidon_engine::validate_css_selector(selector)
                        .map_err(|e| {
                            BiDiError::new(
                                "invalid selector",
                                e.to_string(),
                            )
                        })?;
                    // The engine grammar accepts "a*b"; CSS
                    // does not (universal selector glued to a
                    // type selector without a combinator).
                    // Attribute operators ([href*=x]) are
                    // inside brackets and unaffected.
                    {
                        let bytes = selector.as_bytes();
                        let mut depth = 0i32;
                        for i in 0..bytes.len() {
                            match bytes[i] {
                                b'[' => depth += 1,
                                b']' => depth -= 1,
                                b'*' if depth == 0 => {
                                    let prev_ok = i == 0
                                        || matches!(
                                            bytes[i - 1],
                                            b' ' | b'>' | b'+' | b'~'
                                                | b',' | b'('
                                        );
                                    let next_ok = i + 1
                                        == bytes.len()
                                        || matches!(
                                            bytes[i + 1],
                                            b' ' | b'>' | b'+' | b'~'
                                                | b',' | b')' | b'.'
                                                | b'#' | b'[' | b':'
                                        );
                                    if !prev_ok || !next_ok {
                                        return Err(BiDiError::new(
                                            "invalid selector",
                                            format!(
                                                "invalid css selector {selector:?}"
                                            ),
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "xpath" | "innerText" => {
                    let value = str_param(locator, "value")?;
                    if value.is_empty() {
                        return Err(BiDiError::new(
                            "invalid selector",
                            format!("{kind} locator value must not be empty"),
                        ));
                    }
                }
                "accessibility" => {
                    let value = locator.get("value").ok_or_else(|| {
                        BiDiError::invalid_argument(
                            "accessibility locator requires \"value\"",
                        )
                    })?;
                    if value.get("name").is_none()
                        && value.get("role").is_none()
                    {
                        return Err(BiDiError::new(
                            "invalid selector",
                            "accessibility locator requires name and/or role",
                        ));
                    }
                }
                "context" => {
                    let target = locator
                        .get("value")
                        .and_then(|v| v.get("context"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let known = conn.contexts()?.iter().any(|c| {
                        c.get("context").and_then(|v| v.as_str())
                            == Some(target.as_str())
                    });
                    if !known {
                        return Err(BiDiError::no_such_frame(&target));
                    }
                    // The frame element for the target child
                    // context, searched in the given context's
                    // document (a top-level target has none).
                    let Some((_, context_id)) =
                        crate::parse_child_context_id(&target)
                    else {
                        return Ok((json!({"nodes": []}), false));
                    };
                    let ser = serialization_options(params)?;
                    let script = format!(
                        "{SERIALIZER_JS}\n\
                         const __els = document.querySelectorAll(\
                           'iframe, frame, object, embed');\
                         for (const __el of __els) {{\
                           const __win = __el.contentWindow;\
                           if (__win && window\
                               .__obscura_contextIdForWindow(__win)\
                               === arguments[0])\
                             return [__rapidonSer(__el, __DEPTH__,\
                               new Set(), __DOM__, __SHADOW__)];\
                         }}\
                         return [];",
                    )
                    .replace("__DEPTH__", &ser.depth.to_string())
                    .replace("__DOM__", &ser.dom_js())
                    .replace("__SHADOW__", &ser.shadow_js());
                    let mut nodes = eval_in(
                        conn,
                        &context,
                        &script,
                        json!([context_id]),
                    )?;
                    let ownership = params
                        .get("resultOwnership")
                        .and_then(|v| v.as_str())
                        != Some("none");
                    if let Some(items) = nodes.as_array_mut() {
                        for node in items {
                            finish_remote_value(
                                node, &context, ownership,
                            );
                        }
                    }
                    return Ok((json!({"nodes": nodes}), false));
                }
                other => {
                    return Err(BiDiError::invalid_argument(format!(
                        "unknown locator type {other:?}"
                    )))
                }
            }
            let mut script_args: Vec<Value> = vec![
                locator.clone(),
                params
                    .get("maxNodeCount")
                    .cloned()
                    .unwrap_or(Value::Null),
            ];
            if let Some(start_nodes) =
                params.get("startNodes").and_then(|v| v.as_array())
            {
                for node in start_nodes {
                    let shared = node
                        .get("sharedId")
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            node.get("handle").and_then(|v| v.as_str())
                        })
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "startNodes entries require sharedId",
                            )
                        })?;
                    script_args.push(json!({
                        rapidon_engine::ELEMENT_KEY: shared
                    }));
                }
            }
            let ser = serialization_options(params)?;
            let script = format!(
                "{SERIALIZER_JS}\n{LOCATE_JS}",
            )
            .replace("__DEPTH__", &ser.depth.to_string())
            .replace("__DOM__", &ser.dom_js())
            .replace("__SHADOW__", &ser.shadow_js());
            let mut nodes = eval_in(
                conn,
                &context,
                &script,
                Value::Array(script_args),
            )?;
            if let Some(error) = nodes.get("__bidi_error") {
                let kind = error.as_str().unwrap_or("unknown error");
                let message = nodes
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                return Err(BiDiError::new(kind, message));
            }
            let ownership = params
                .get("resultOwnership")
                .and_then(|v| v.as_str())
                != Some("none");
            if let Some(items) = nodes.as_array_mut() {
                for node in items {
                    finish_remote_value(node, &context, ownership);
                }
            } else {
                finish_remote_value(&mut nodes, &context, ownership);
            }
            json!({"nodes": nodes})
        }
        "browsingContext.handleUserPrompt" => {
            let context = conn.resolve_context(params)?;
            // The prompt belongs to the top-level context that
            // raised it; handling it from another top-level
            // context is "no such alert" (a sibling frame of
            // the same top-level context may handle it).
            if let Some(session_id) = conn.session_id.clone() {
                let owner = conn.server.prompt_owner(&session_id);
                let owner_top =
                    owner.split("/frame-").next().unwrap_or(&owner);
                let context_top =
                    context.split("/frame-").next().unwrap_or(&context);
                if !owner.is_empty() && owner_top != context_top {
                    return Err(BiDiError::new(
                        "no such alert",
                        "no user prompt is open in this context",
                    ));
                }
            }
            let accept = params
                .get("accept")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let user_text = params
                .get("userText")
                .and_then(|v| v.as_str())
                .map(|text| text.to_string());
            conn.command(Op::BiDiHandleUserPrompt { accept, user_text })?;
            json!({})
        }
        "browsingContext.setBypassCSP" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let bypass = params
                .get("bypass")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "browsingContext.setBypassCSP requires bypass",
                    )
                })?;
            let contexts: Vec<String> = params
                .get("contexts")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            conn.command(Op::BiDiSetBypassCsp {
                bypass,
                contexts,
                user_contexts: string_list_param(
                    params, "userContexts"),
            })?;
            json!({})
        }
        "browsingContext.startScreencast" => {
            let context = conn.resolve_context(params)?;
            // Round 100% (C1): image/png and image/jpeg frames
            // (quality honoured); the recording file is
            // Motion-JPEG AVI. An explicit video/* container
            // (webm/mp4) is unsupported naming the container —
            // never an AVI mislabelled as WebM.
            let jpeg = match params
                .get("mimeType")
                .and_then(|v| v.as_str())
            {
                None => false,
                Some(mime)
                    if mime.eq_ignore_ascii_case("image/png") =>
                {
                    false
                }
                Some(mime)
                    if mime.eq_ignore_ascii_case("image/jpeg") =>
                {
                    true
                }
                Some(mime) => {
                    return Err(BiDiError::unsupported(format!(
                        "screencast mimeType {mime:?} is not produced \
                         (frames are image/png or image/jpeg; the \
                         recording file is Motion-JPEG AVI, no \
                         WebM/MP4 encoder)"
                    )));
                }
            };
            let quality = params
                .get("quality")
                .and_then(|v| v.as_f64())
                .map(|q| (q.clamp(0.0, 1.0) * 100.0).round() as u32)
                .unwrap_or(80)
                .clamp(1, 100);
            // resize (round 7): frames are really resampled
            // (nearest neighbour) to the requested size.
            let resize = match params.get("resize") {
                None => None,
                Some(resize) => {
                    let width = resize
                        .get("width")
                        .and_then(|v| v.as_u64())
                        .filter(|w| *w > 0 && *w <= 16384);
                    let height = resize
                        .get("height")
                        .and_then(|v| v.as_u64())
                        .filter(|h| *h > 0 && *h <= 16384);
                    match (width, height) {
                        (Some(w), Some(h)) => {
                            Some((w as u32, h as u32))
                        }
                        _ => {
                            return Err(BiDiError::invalid_argument(
                                "screencast resize requires positive \
                                 width/height",
                            ))
                        }
                    }
                }
            };
            // Probe one frame now so a norender build fails here
            // with the real reason instead of streaming nothing.
            let frame = conn.command(Op::BiDiScreenshot {
                context: context.clone(),
            })?;
            let image = png_from_b64(
                frame
                    .get("data")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            )?;
            // video {width,height,frameRate} (round 100% C1):
            // one dimension preserves the frame aspect ratio.
            let video = params.get("video");
            let video_w = video
                .and_then(|v| v.get("width"))
                .and_then(|v| v.as_u64())
                .filter(|w| *w > 0 && *w <= 16384)
                .map(|w| w as u32);
            let video_h = video
                .and_then(|v| v.get("height"))
                .and_then(|v| v.as_u64())
                .filter(|h| *h > 0 && *h <= 16384)
                .map(|h| h as u32);
            let fps = video
                .and_then(|v| v.get("frameRate"))
                .and_then(|v| v.as_u64())
                .filter(|f| *f > 0 && *f <= 240)
                .unwrap_or(10) as u32;
            let resize = resize.or(match (video_w, video_h) {
                (Some(w), Some(h)) => Some((w, h)),
                (Some(w), None) => Some((
                    w,
                    ((image.height as u64 * w as u64)
                        / image.width.max(1) as u64)
                        .max(1) as u32,
                )),
                (None, Some(h)) => Some((
                    ((image.width as u64 * h as u64)
                        / image.height.max(1) as u64)
                        .max(1) as u32,
                    h,
                )),
                (None, None) => None,
            });
            let image = match resize {
                Some((w, h)) => resize_image(&image, w, h),
                None => image,
            };
            let frame_text = if jpeg {
                jpeg_to_b64(&image, quality)
            } else {
                png_to_b64(&image)
            };
            conn.next_screencast += 1;
            let id = format!("screencast-{}", conn.next_screencast);
            // Recording file (round 100% C1): destinationFolder
            // or the system temp dir; created now, written as
            // Motion-JPEG AVI on stop.
            let folder = params
                .get("destinationFolder")
                .and_then(|v| v.as_str())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let path = folder
                .join(format!("rapidon-{id}.avi"))
                .to_string_lossy()
                .to_string();
            let _ = std::fs::File::create(&path);
            let first_frame = encode_jpeg(&image, quality);
            conn.screencasts.lock().unwrap().insert(
                id.clone(),
                ScreencastState {
                    context: context.clone(),
                    hash: frame_hash(&frame_text),
                    resize,
                    jpeg,
                    quality,
                    path: path.clone(),
                    width: image.width,
                    height: image.height,
                    fps,
                    frames: vec![first_frame],
                },
            );
            // Deliver the first frame immediately when subscribed.
            if conn.is_subscribed("browsingContext.screencastFrame")
            {
                conn.pending_screencast_frames
                    .push((context, id.clone(), frame_text));
            }
            json!({"screencast": id, "path": path})
        }
        "browsingContext.stopScreencast" => {
            conn.require_session()?;
            let id = str_param(params, "screencast")?.to_string();
            match conn.screencasts.lock().unwrap().remove(&id) {
                Some(state) => {
                    write_mjpeg_avi(&state).map_err(|e| {
                        BiDiError::new(
                            "unknown error",
                            format!(
                                "writing screencast file {}: {e}",
                                state.path
                            ),
                        )
                    })?;
                }
                None => {
                    return Err(BiDiError::new(
                        "no such screencast",
                        format!("no such screencast {id:?}"),
                    ));
                }
            }
            json!({})
        }

        // ---- script ----
        "script.evaluate" => {
            let context = target_context(conn, params)?;
            let expression = str_param(params, "expression")?;
            let await_promise = params
                .get("awaitPromise")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let ser = serialization_options(params)?;
            let (depth, dom, shadow) =
                (ser.depth, ser.dom_js(), ser.shadow_js());
            let ownership = params
                .get("resultOwnership")
                .and_then(|v| v.as_str())
                == Some("root");
            // B4 (round 100%): the expression is a *script*, not a
            // parenthesised value — WPT sends statements
            // (`const controller = …; fetch(…)`, `throw …`,
            // `window.open(…);`), and embedding it in `(...)` made
            // ~484 bidi tests die with SyntaxError before running.
            // Indirect eval returns the completion value, scopes
            // let/const to the evaluation, and keeps `this` =
            // window, matching browser script.evaluate semantics.
            // A syntax error in the expression now surfaces as an
            // exception result (caught below), not unknown error.
            let expression_js =
                serde_json::to_string(expression).unwrap();
            let script = if await_promise {
                format!(
                    "{SERIALIZER_JS}\nconst __cb = arguments[arguments.length - 1];\n\
                     try {{ Promise.resolve((0, eval)({expression_js}))\n\
                     .then((v) => __cb(__rapidonSer(v, {depth}, new Set(), {dom}, {shadow})),\n\
                           (e) => __cb(__rapidonException(e))); }}\n\
                     catch (e) {{ __cb(__rapidonException(e)); }}"
                )
            } else {
                format!(
                    "{SERIALIZER_JS}\ntry {{ return __rapidonSer((0, eval)({expression_js}), {depth}, new Set(), {dom}, {shadow}); }}\n\
                     catch (e) {{ return __rapidonException(e); }}"
                )
            };
            let raw = conn.command(Op::BiDiEvaluate {
                context: context.clone(),
                script,
                args: json!([]),
                await_promise,
            })?;
            evaluation_result_realm(
                raw,
                &context,
                ownership,
                Some(conn.realm_for(&context)),
            )
        }
        "script.callFunction" => {
            let context = target_context(conn, params)?;
            let declaration = str_param(params, "functionDeclaration")?;
            let await_promise = params
                .get("awaitPromise")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let ser = serialization_options(params)?;
            let (depth, dom, shadow) =
                (ser.depth, ser.dom_js(), ser.shadow_js());
            let ownership = params
                .get("resultOwnership")
                .and_then(|v| v.as_str())
                == Some("root");
            probe_handles(conn, &context, params)?;
            let mut args: Vec<Value> = Vec::new();
            if let Some(arguments) = params.get("arguments").and_then(|v| v.as_array()) {
                for argument in arguments {
                    args.push(encode_local_value(argument)?);
                }
            }
            let this_arg = match params.get("this") {
                Some(value) => encode_local_value(value)?,
                None => json!({"__bidi": {"type": "null"}}),
            };
            // arguments[0] = this, arguments[1..] = call arguments
            // (execute_async appends the callback last).
            let mut script_args = vec![this_arg];
            script_args.extend(args);
            // B4: parse the declaration through eval inside the
            // try, so an invalid declaration is an exception
            // result instead of a parse-time SyntaxError escaping
            // as unknown error (WPT call_function exception_details).
            let declaration_js = serde_json::to_string(
                &format!("({declaration})"),
            )
            .unwrap();
            let script = if await_promise {
                format!(
                    "{SERIALIZER_JS}\n{REVIVER_JS}\n\
                     const __cb = arguments[arguments.length - 1];\n\
                     const __this = __rapidonRev(arguments[0]);\n\
                     const __args = Array.prototype.slice.call(arguments, 1, -1).map(__rapidonRev);\n\
                     Promise.resolve().then(() => {{\n\
                       const __fn = (0, eval)({declaration_js});\n\
                       if (typeof __fn !== 'function') throw new TypeError('functionDeclaration is not a function');\n\
                       return __fn.apply(__this, __args);\n\
                     }}).then((v) => __cb(__rapidonSer(v, {depth}, new Set(), {dom}, {shadow})))\n\
                     .catch((e) => __cb(__rapidonException(e)));"
                )
            } else {
                format!(
                    "{SERIALIZER_JS}\n{REVIVER_JS}\n\
                     try {{\n\
                       const __fn = (0, eval)({declaration_js});\n\
                       if (typeof __fn !== 'function') throw new TypeError('functionDeclaration is not a function');\n\
                       const __this = __rapidonRev(arguments[0]);\n\
                       const __args = Array.prototype.slice.call(arguments, 1).map(__rapidonRev);\n\
                       return __rapidonSer(__fn.apply(__this, __args), {depth}, new Set(), {dom}, {shadow});\n\
                     }} catch (e) {{ return __rapidonException(e); }}"
                )
            };
            let raw = conn.command(Op::BiDiEvaluate {
                context: context.clone(),
                script,
                args: Value::Array(script_args),
                await_promise,
            })?;
            evaluation_result_realm(
                raw,
                &context,
                ownership,
                Some(conn.realm_for(&context)),
            )
        }
        "script.addPreloadScript" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let declaration = str_param(params, "functionDeclaration")?.to_string();
            if params.get("sandbox").map(|v| !v.is_null()).unwrap_or(false) {
                return Err(BiDiError::unsupported(
                    "sandboxed preload scripts need isolated-world support in the engine (single-realm: one JS realm per context)",
                ));
            }
            let mut args: Vec<Value> = Vec::new();
            if let Some(arguments) = params.get("arguments").and_then(|v| v.as_array()) {
                for argument in arguments {
                    args.push(encode_local_value(argument)?);
                }
            }
            let contexts: Vec<String> = params
                .get("contexts")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let id = {
                let mut shared = conn.shared.lock().unwrap();
                shared.next_subscription += 1;
                format!("preload-{}", shared.next_subscription)
            };
            conn.command(Op::BiDiAddPreload {
                id: id.clone(),
                declaration,
                args: Value::Array(args),
                contexts,
            })?;
            json!({"script": id})
        }
        "script.removePreloadScript" => {
            let id = str_param(params, "script")?.to_string();
            let removed = conn.command(Op::BiDiRemovePreload { id: id.clone() })?;
            if removed.as_bool() != Some(true) {
                return Err(BiDiError::new(
                    "no such script",
                    format!("no preload script with id {id:?}"),
                ));
            }
            json!({})
        }
        "script.getRealms" => {
            conn.require_session()?;
            let mut contexts = conn.contexts()?;
            if let Some(context) =
                params.get("context").and_then(|v| v.as_str())
            {
                contexts.retain(|c| {
                    c.get("context").and_then(|v| v.as_str())
                        == Some(context)
                });
                if contexts.is_empty() {
                    return Err(BiDiError::no_such_frame(context));
                }
            }
            let kind_filter =
                params.get("type").and_then(|v| v.as_str());
            let mut realms: Vec<Value> = contexts
                .iter()
                .filter(|c| {
                    c.get("hasRealm").and_then(|v| v.as_bool())
                        != Some(false)
                })
                .map(|c| {
                    let context = c
                        .get("context")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let url =
                        c.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    // No "sandbox" key: the WPT client rejects
                    // sandbox:null (present must be a string).
                    json!({
                        "realm": conn.realm_for(context),
                        "origin": c
                            .get("origin")
                            .and_then(|v| v.as_str())
                            .map(|origin| origin.to_string())
                            .unwrap_or_else(|| origin_of(url)),
                        "type": "window",
                        "context": context,
                        "userContext": c
                            .get("userContext")
                            .cloned()
                            .unwrap_or(json!("default")),
                    })
                })
                .collect();
            if kind_filter != Some("window") {
                if kind_filter.is_none() {
                    // Window realms first, then workers.
                } else {
                    realms.clear();
                }
                if let Ok(Value::Array(workers)) =
                    conn.command(Op::BiDiWorkerRealms)
                {
                    for mut worker in workers {
                        let worker_context = worker
                            .get("context")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        if let Some(context) = params
                            .get("context")
                            .and_then(|v| v.as_str())
                        {
                            if worker_context != context {
                                continue;
                            }
                        }
                        if let Some(kind) = kind_filter {
                            if worker
                                .get("type")
                                .and_then(|v| v.as_str())
                                != Some(kind)
                            {
                                continue;
                            }
                        }
                        if let Value::Object(map) = &mut worker {
                            map.remove("_localId");
                            let owner =
                                conn.realm_for(&worker_context);
                            map.insert(
                                "owners".to_string(),
                                json!([owner]),
                            );
                        }
                        realms.push(worker);
                    }
                }
            }
            json!({"realms": realms})
        }
        "script.disown" => {
            let context = target_context(conn, params)?;
            let handles: Vec<String> = params
                .get("handles")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| {
                            v.as_str().map(|s| s.to_string())
                        })
                        .collect()
                })
                .unwrap_or_default();
            // Release retained objects (and node sharedIds
            // used as handles); an unknown handle is the spec
            // "no such handle" error and releases nothing.
            let missing = eval_in(
                conn,
                &context,
                "const store = window.__rapidon_bidi_handles || {}; \
                 const nodes = window.__rapidon_elements || {}; \
                 for (const id of arguments[0]) { \
                   if (!(id in store) && !(id in nodes)) \
                     return id; } \
                 for (const id of arguments[0]) { \
                   delete store[id]; delete nodes[id]; } \
                 return null;",
                json!([handles]),
            )?;
            if let Some(id) = missing.as_str() {
                return Err(BiDiError::new(
                    "no such handle",
                    format!("no such handle {id:?}"),
                ));
            }
            json!({})
        }

        // ---- input ----
        "input.performActions" => {
            let context = conn.resolve_context(params)?;
            let actions = params
                .get("actions")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    BiDiError::invalid_argument("performActions requires \"actions\" array")
                })?;
            let payload = convert_actions(actions)?;
            conn.command(Op::BiDiActions { context, payload })?;
            json!({})
        }
        "input.releaseActions" => {
            let context = conn.resolve_context(params)?;
            conn.command(Op::BiDiReleaseActions { context })?;
            json!({})
        }
        "input.setFiles" => {
            let context = conn.resolve_context(params)?;
            let element = params.get("element").ok_or_else(|| {
                BiDiError::invalid_argument(
                    "setFiles requires \"element\"",
                )
            })?;
            let shared = element
                .get("sharedId")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    element.get("handle").and_then(|v| v.as_str())
                })
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "setFiles element requires \"sharedId\"",
                    )
                })?;
            // Element existence/type first (WPT order): unknown
            // sharedId is "no such node", a non-element node is
            // "no such element", a non-file/disabled element is
            // "unable to set file input". Probe the node
            // registry directly so detached nodes (attribute,
            // fragment, …) classify by nodeType, not stale.
            let probe = eval_in(
                conn,
                &context,
                "const el = (window.__rapidon_elements || {})\
                   [arguments[0]]; \
                 if (!el) return 'missing'; \
                 if (el.nodeType !== 1) return 'not-element'; \
                 if (el.tagName !== 'INPUT' || \
                     (el.type || '').toLowerCase() !== 'file') \
                   return 'not-file-input'; \
                 if (el.disabled) return 'disabled'; \
                 let p = el.parentElement; \
                 while (p) { \
                   if (p.tagName === 'FIELDSET' && p.disabled) \
                     return 'disabled'; \
                   p = p.parentElement; } \
                 return 'ok';",
                json!([shared]),
            )?;
            match probe.as_str() {
                Some("ok") => {}
                Some("missing") => {
                    return Err(BiDiError::new(
                        "no such node",
                        format!(
                            "setFiles target {shared:?} does not exist"
                        ),
                    ));
                }
                Some("not-element") => {
                    return Err(BiDiError::new(
                        "no such element",
                        format!(
                            "setFiles target {shared:?} is not \
                             an element"
                        ),
                    ));
                }
                Some(other) => {
                    return Err(BiDiError::new(
                        "unable to set file input",
                        format!(
                            "setFiles target {shared:?}: {other}"
                        ),
                    ));
                }
                None => {}
            }
            let files = params
                .get("files")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "setFiles requires \"files\" array",
                    )
                })?;
            let mut paths: Vec<String> = Vec::new();
            for file in files {
                paths.push(
                    file.as_str()
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "\"files\" entries must be strings",
                            )
                        })?
                        .to_string(),
                );
            }
            // An empty files array clears the input (valid).
            conn.command(Op::ElementValue {
                id: shared.to_string(),
                text: paths.join("\n"),
            })
            .map_err(|error| {
                let message = error.message.to_lowercase();
                if message.contains("stale")
                    || message.contains("no such")
                {
                    BiDiError::new("no such node", error.message)
                } else {
                    BiDiError::new(
                        "unable to set file input",
                        error.message,
                    )
                }
            })?;
            json!({})
        }

        // ---- storage ----
        // Round 100% (C1): partitions are real — context and
        // storageKey descriptors address the owning user
        // context's jar in the driver (Op::BiDiStorage); the
        // declared sourceOrigin limit is documented there.
        "storage.getCookies" => {
            conn.require_session()?;
            let result = conn.command(Op::BiDiStorage {
                action: "get".to_string(),
                partition: params
                    .get("partition")
                    .cloned()
                    .unwrap_or(Value::Null),
                cookie: Value::Null,
            })?;
            let filter = params.get("filter").cloned().unwrap_or(json!({}));
            let mut out = Vec::new();
            for cookie in result
                .get("cookies")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
            {
                if cookie_matches(&cookie, &filter) {
                    out.push(bidi_cookie(&cookie));
                }
            }
            json!({
                "cookies": out,
                "partitionKey": result
                    .get("partitionKey")
                    .cloned()
                    .unwrap_or(json!({"userContext": "default"})),
            })
        }
        "storage.setCookie" => {
            conn.require_session()?;
            let cookie = params
                .get("cookie")
                .ok_or_else(|| BiDiError::invalid_argument("setCookie requires \"cookie\""))?;
            let name = str_param(cookie, "name")?;
            let raw_value = cookie
                .get("value")
                .and_then(|v| v.get("value"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "setCookie cookie.value must be {type:\"string\", value}",
                    )
                })?;
            // BytesValue base64 decodes to the cookie value.
            let value = if cookie
                .get("value")
                .and_then(|v| v.get("type"))
                .and_then(|v| v.as_str())
                == Some("base64")
            {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw_value)
                    .map_err(|e| {
                        BiDiError::invalid_argument(format!(
                            "cookie base64 value: {e}"
                        ))
                    })?;
                String::from_utf8_lossy(&bytes).into_owned()
            } else {
                raw_value.to_string()
            };
            let mut classic = json!({"name": name, "value": value});
            for key in ["domain", "path", "httpOnly", "secure", "expiry"] {
                if let Some(item) = cookie.get(key) {
                    classic[key] = item.clone();
                }
            }
            if let Some(same_site) = cookie.get("sameSite").and_then(|v| v.as_str()) {
                // "default" means no SameSite attribute.
                match same_site {
                    "lax" => classic["sameSite"] = json!("Lax"),
                    "strict" => classic["sameSite"] = json!("Strict"),
                    "none" => classic["sameSite"] = json!("None"),
                    "default" => {}
                    other => {
                        return Err(BiDiError::invalid_argument(format!(
                            "sameSite must be lax/strict/none/default, got {other:?}"
                        )))
                    }
                }
            }
            let result = conn.command(Op::BiDiStorage {
                action: "set".to_string(),
                partition: params
                    .get("partition")
                    .cloned()
                    .unwrap_or(Value::Null),
                cookie: classic,
            })?;
            json!({
                "partitionKey": result
                    .get("partitionKey")
                    .cloned()
                    .unwrap_or(json!({"userContext": "default"})),
            })
        }
        "storage.deleteCookies" => {
            conn.require_session()?;
            let partition = params
                .get("partition")
                .cloned()
                .unwrap_or(Value::Null);
            let filter = params.get("filter").cloned().unwrap_or(json!({}));
            let partition_key = if filter
                .as_object()
                .map(|o| o.is_empty())
                .unwrap_or(true)
            {
                let result = conn.command(Op::BiDiStorage {
                    action: "deleteAll".to_string(),
                    partition: partition.clone(),
                    cookie: Value::Null,
                })?;
                result.get("partitionKey").cloned()
            } else {
                let result = conn.command(Op::BiDiStorage {
                    action: "get".to_string(),
                    partition: partition.clone(),
                    cookie: Value::Null,
                })?;
                let key = result.get("partitionKey").cloned();
                for cookie in result
                    .get("cookies")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default()
                {
                    if cookie_matches(&cookie, &filter) {
                        conn.command(Op::BiDiStorage {
                            action: "deleteOne".to_string(),
                            partition: partition.clone(),
                            cookie: json!({
                                "name": cookie.get("name").cloned().unwrap_or(Value::Null),
                                "domain": cookie.get("domain").cloned().unwrap_or(Value::Null),
                            }),
                        })?;
                    }
                }
                key
            };
            json!({
                "partitionKey": partition_key
                    .unwrap_or(json!({"userContext": "default"})),
            })
        }

        // ---- emulation ----
        "emulation.setGeolocationOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // Round 100% (C1): error override is layered per
            // context/userContext/global like the other
            // emulation overrides; coordinates stay session-wide
            // (declared). Setting coordinates clears the error
            // layer at the same scope, and vice versa the error
            // wins in-page while set.
            let contexts = string_list_param(params, "contexts");
            let user_contexts = string_list_param(params, "userContexts");
            match params.get("error") {
                Some(Value::Null) => {
                    conn.command(Op::BiDiEmulationOverride {
                        kind: "geolocationError".to_string(),
                        value: Value::Null,
                        contexts: contexts.clone(),
                        user_contexts: user_contexts.clone(),
                    })?;
                }
                Some(error) => {
                    let kind = error
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if kind != "positionUnavailable" {
                        return Err(BiDiError::invalid_argument(format!(
                            "geolocation error type must be \
                             positionUnavailable, got {kind:?}"
                        )));
                    }
                    conn.command(Op::BiDiEmulationOverride {
                        kind: "geolocationError".to_string(),
                        value: json!({
                            "code": 2,
                            "message": "Position unavailable",
                        }),
                        contexts: contexts.clone(),
                        user_contexts: user_contexts.clone(),
                    })?;
                    return Ok((json!({}), false));
                }
                None => {}
            }
            match params.get("coordinates") {
                Some(Value::Null) | None => {
                    if params.get("error").is_none() {
                        conn.command(Op::ClearGeolocation)?;
                        conn.command(Op::BiDiEmulationOverride {
                            kind: "geolocationError".to_string(),
                            value: Value::Null,
                            contexts,
                            user_contexts,
                        })?;
                    }
                }
                Some(coordinates) => {
                    conn.command(Op::SetGeolocation(coordinates.clone()))?;
                    conn.command(Op::BiDiEmulationOverride {
                        kind: "geolocationError".to_string(),
                        value: Value::Null,
                        contexts,
                        user_contexts,
                    })?;
                }
            }
            json!({})
        }
        "emulation.setTimezoneOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // Offset form ±HH:MM: whole-hour offsets map to
            // the equivalent Etc/GMT zone (sign inverted) the
            // engine accepts; sub-hour offsets have no Etc
            // zone and stay an explicit engine-surface error.
            let timezone = match params
                .get("timezone")
                .and_then(|v| v.as_str())
            {
                Some(text)
                    if text.starts_with(['+', '-'])
                        && text.len() == 6 =>
                {
                    let sign = if text.starts_with('+') {
                        "-"
                    } else {
                        "+"
                    };
                    let hours: i64 =
                        text[1..3].parse().unwrap_or(0);
                    let minutes: i64 =
                        text[4..6].parse().unwrap_or(0);
                    if minutes != 0 {
                        return Err(BiDiError::unsupported(
                            format!(
                                "timezone offset {text:?} with \
                                 sub-hour minutes has no Etc/GMT \
                                 equivalent in the engine"
                            ),
                        ));
                    }
                    if hours == 0 {
                        json!("Etc/UTC")
                    } else {
                        json!(format!("Etc/GMT{sign}{hours}"))
                    }
                }
                _ => params
                    .get("timezone")
                    .cloned()
                    .unwrap_or(Value::Null),
            };
            conn.command(Op::SetTimezone(json!({
                "timezone": timezone,
            })))?;
            json!({})
        }
        "emulation.setLocaleOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            conn.command(Op::SetLocale(json!({
                "locale": params.get("locale").cloned().unwrap_or(Value::Null),
            })))?;
            json!({})
        }
        "emulation.setNetworkConditions" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // Shape is {type:"offline"} or null (validated);
            // the old "offline" boolean read never fired.
            let offline = params
                .get("networkConditions")
                .and_then(|c| c.get("type"))
                .and_then(|v| v.as_str())
                == Some("offline");
            conn.command(Op::SetNetworkConditions(json!({"offline": offline})))?;
            json!({})
        }
        "emulation.setMediaFeaturesOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            match params.get("features") {
                Some(Value::Null) | None => {
                    conn.command(Op::SetMedia(json!({
                        "colorScheme": "light",
                        "reducedMotion": "no-preference",
                    })))?;
                }
                Some(features) => {
                    // features is a name->value dict; the engine
                    // surface (Op::SetMedia) takes
                    // [{name, value}] and emulates
                    // prefers-color-scheme /
                    // prefers-reduced-motion. Anything else is
                    // unsupported naming the feature — never a
                    // silent success (B3: 40 assert-False).
                    let features = features
                        .as_object()
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "\"features\" must be an object \
                                 or null",
                            )
                        })?;
                    let mut list = Vec::new();
                    for (name, value) in features {
                        if !matches!(
                            name.as_str(),
                            "prefers-color-scheme"
                                | "prefers-reduced-motion"
                        ) {
                            return Err(BiDiError::unsupported(
                                format!(
                                    "media feature {name:?} has no \
                                     emulation surface in the \
                                     engine (only \
                                     prefers-color-scheme and \
                                     prefers-reduced-motion are \
                                     emulated)"
                                ),
                            ));
                        }
                        list.push(json!({
                            "name": name,
                            "value": value,
                        }));
                    }
                    conn.command(Op::SetMedia(
                        json!({"features": list}),
                    ))?;
                }
            }
            json!({})
        }
        "emulation.setScreenOrientationOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let orientation = params
                .get("screenOrientation")
                .and_then(|o| o.get("type"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    BiDiError::invalid_argument(
                        "setScreenOrientationOverride requires screenOrientation.type",
                    )
                })?;
            conn.command(Op::SetOrientation(json!({
                "orientation": orientation,
            })))?;
            json!({})
        }
        "emulation.setUserAgentOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // Round 100% (C1): layered override — wire UA via
            // the page HTTP client, navigator.userAgent via the
            // preload getter, re-applied after navigations.
            conn.command(Op::BiDiEmulationOverride {
                kind: "userAgent".to_string(),
                value: params
                    .get("userAgent")
                    .cloned()
                    .unwrap_or(Value::Null),
                contexts: string_list_param(params, "contexts"),
                user_contexts: string_list_param(params, "userContexts"),
            })?;
            json!({})
        }
        "userAgentClientHints.setClientHintsOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // Round 100% (C1): navigator.userAgentData via the
            // preload getter + Sec-CH-UA* wire headers merged
            // over network.setExtraHeaders.
            conn.command(Op::BiDiEmulationOverride {
                kind: "clientHints".to_string(),
                value: params
                    .get("clientHints")
                    .cloned()
                    .unwrap_or(Value::Null),
                contexts: string_list_param(params, "contexts"),
                user_contexts: string_list_param(params, "userContexts"),
            })?;
            json!({})
        }
        "emulation.setScreenSettingsOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // Round 100% (C1): engine screen-size override per
            // page (screen.width/height/avail*), layered.
            conn.command(Op::BiDiEmulationOverride {
                kind: "screen".to_string(),
                value: params
                    .get("screenArea")
                    .cloned()
                    .unwrap_or(Value::Null),
                contexts: string_list_param(params, "contexts"),
                user_contexts: string_list_param(params, "userContexts"),
            })?;
            json!({})
        }
        "emulation.setScriptingEnabled" => {
            return Err(BiDiError::unsupported(
                "disabling scripting needs a scripting toggle in the \
                 engine (page JS always runs; there is no \
                 script-execution gate to flip)",
            ))
        }
        "emulation.setTouchOverride" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            // maxTouchPoints: number sets navigator.maxTouchPoints
            // through the engine touch surface (same one CDP
            // Emulation.setTouchEmulationEnabled uses); null
            // clears back to the engine default.
            let points = match params.get("maxTouchPoints") {
                Some(Value::Null) | None => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .ok_or_else(|| {
                            BiDiError::invalid_argument(
                                "maxTouchPoints must be a number or null",
                            )
                        })?
                        .min(u32::MAX as u64) as u32,
                ),
            };
            conn.command(Op::BiDiSetTouchOverride {
                max_touch_points: points,
                contexts: string_list_param(params, "contexts"),
                user_contexts: string_list_param(params, "userContexts"),
            })?;
            json!({})
        }
        "emulation.setViewportMetaOverride" => {
            return Err(BiDiError::unsupported(
                "viewport-meta override needs a meta-viewport surface \
                 in the engine (layout viewport comes from \
                 setViewport, not the page meta tag)",
            ))
        }
        "emulation.setForcedColorsModeThemeOverride"
        | "emulation.setScrollbarTypeOverride"
        | "emulation.setTextLayoutModeOverride" => {
            let surface = match method {
                "emulation.setForcedColorsModeThemeOverride" =>
                    "a forced-colors media feature in the CSS engine",
                "emulation.setScrollbarTypeOverride" =>
                    "a scrollbar-type surface in the rasterizer",
                _ => "a text-layout-mode surface in the layout engine",
            };
            return Err(BiDiError::unsupported(format!(
                "{method} needs {surface}"
            )))
        }

        // ---- permissions ----
        "permissions.setPermission" => {
            conn.require_session()?;
            if let Some(user) =
                params.get("userContext").and_then(|v| v.as_str())
            {
                if !conn.user_context_ids()?.contains(user) {
                    return Err(BiDiError::new(
                        "no such user context",
                        format!("no such user context: {user}"),
                    ));
                }
            }
            let descriptor = params
                .get("descriptor")
                .ok_or_else(|| {
                    BiDiError::invalid_argument("setPermission requires \"descriptor\"")
                })?;
            let name = str_param(descriptor, "name")?.to_string();
            let state = str_param(params, "state")?.to_string();
            // Round 100% (C1): origin (and userContext) are real
            // dimensions in the engine permission map now.
            conn.command(Op::SetPermission(json!({
                "descriptor": {"name": name},
                "state": state,
                "origin": params.get("origin").cloned().unwrap_or(Value::Null),
                "userContext": params.get("userContext").cloned().unwrap_or(Value::Null),
            })))?;
            json!({})
        }

        // ---- browser ----
        "browser.close" => {
            if let Some(id) = conn.session_id.take() {
                let _ = conn.server.delete_session(&id);
            }
            return Ok((json!({}), true));
        }
        "browser.getClientWindows" => {
            conn.require_session()?;
            let contexts = conn.contexts()?;
            let shared = conn.shared.lock().unwrap();
            let windows: Vec<Value> = contexts
                .iter()
                .map(|c| {
                    let id = c
                        .get("context")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let width = c
                        .get("width")
                        .and_then(|v| v.as_f64())
                        .map(|v| v.round() as i64)
                        .unwrap_or(0);
                    let height = c
                        .get("height")
                        .and_then(|v| v.as_f64())
                        .map(|v| v.round() as i64)
                        .unwrap_or(0);
                    let (state, x, y, w, h) =
                        match shared.client_windows.get(id) {
                            Some((state, x, y, w, h, _)) => {
                                (state.clone(), *x, *y, *w, *h)
                            }
                            None => {
                                ("normal".to_string(), 0, 0, width, height)
                            }
                        };
                    json!({
                        "clientWindow": id,
                        "state": state,
                        "width": w,
                        "height": h,
                        "x": x,
                        "y": y,
                        "active": c.get("current").cloned().unwrap_or(json!(false)),
                    })
                })
                .collect();
            json!({"clientWindows": windows})
        }
        "browser.setClientWindowState" => {
            conn.require_session()?;
            let window = str_param(params, "clientWindow")?.to_string();
            let contexts = conn.contexts()?;
            let found = contexts
                .iter()
                .find(|c| {
                    c.get("context").and_then(|v| v.as_str())
                        == Some(&window)
                })
                .ok_or_else(|| {
                    BiDiError::new(
                        "unknown error",
                        format!("no client window {window:?}"),
                    )
                })?;
            let cur_w = found
                .get("width")
                .and_then(|v| v.as_f64())
                .map(|v| v.round() as i64)
                .unwrap_or(1280);
            let cur_h = found
                .get("height")
                .and_then(|v| v.as_f64())
                .map(|v| v.round() as i64)
                .unwrap_or(800);
            let active = found
                .get("current")
                .cloned()
                .unwrap_or(json!(false));
            let state = params
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("normal")
                .to_string();
            // Headless window model (B3): the viewport really
            // resizes for maximized/fullscreen (screen size)
            // and for an explicit normal rect; normal without
            // a rect restores the pre-maximized rect.
            const SCREEN_W: i64 = 1920;
            const SCREEN_H: i64 = 1080;
            let (x, y, width, height) = {
                let mut shared = conn.shared.lock().unwrap();
                let entry = shared
                    .client_windows
                    .entry(window.clone())
                    .or_insert_with(|| {
                        (
                            "normal".to_string(),
                            0,
                            0,
                            cur_w,
                            cur_h,
                            (0, 0, cur_w, cur_h),
                        )
                    });
                if entry.0 == "normal" {
                    entry.5 = (entry.1, entry.2, entry.3, entry.4);
                }
                let rect = match state.as_str() {
                    "maximized" | "fullscreen" => {
                        (0, 0, SCREEN_W, SCREEN_H)
                    }
                    "minimized" => {
                        (entry.1, entry.2, entry.3, entry.4)
                    }
                    _ => {
                        let has_rect = ["x", "y", "width", "height"]
                            .iter()
                            .any(|k| params.get(k).is_some());
                        if has_rect {
                            (
                                params
                                    .get("x")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(entry.5.0),
                                params
                                    .get("y")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(entry.5.1),
                                params
                                    .get("width")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(entry.5.2),
                                params
                                    .get("height")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(entry.5.3),
                            )
                        } else if entry.0 == "normal" {
                            (entry.1, entry.2, entry.3, entry.4)
                        } else {
                            entry.5
                        }
                    }
                };
                *entry = (state.clone(), rect.0, rect.1, rect.2, rect.3, entry.5);
                rect
            };
            if width != cur_w || height != cur_h {
                conn.command(Op::BiDiSetViewport {
                    context: window.clone(),
                    width: width as f64,
                    height: height as f64,
                })?;
            }
            json!({
                "clientWindow": window,
                "state": state,
                "width": width,
                "height": height,
                "x": x,
                "y": y,
                "active": active,
            })
        }
        "browser.getUserContexts" => {
            conn.require_session()?;
            conn.command(Op::BiDiGetUserContexts)?
        }
        "browser.createUserContext" => {
            conn.require_session()?;
            conn.command(Op::BiDiCreateUserContext {
                params: params.clone(),
            })?
        }
        "browser.removeUserContext" => {
            conn.require_session()?;
            let user = str_param(params, "userContext")?.to_string();
            conn.command(Op::BiDiRemoveUserContext { id: user })?;
            json!({})
        }
        "browser.setDownloadBehavior" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            match params.get("downloadBehavior") {
                Some(Value::Null) | None => {
                    conn.command(Op::SetDownloadBehavior {
                        denied: false,
                        folder: None,
                    })?;
                }
                Some(behavior) => {
                    let kind = behavior
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or("allowed");
                    match kind {
                        "allowed" => {
                            let folder = behavior
                                .get("destinationFolder")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            if let Some(folder) = &folder {
                                if !std::path::Path::new(folder)
                                    .is_dir()
                                {
                                    return Err(
                                        BiDiError::invalid_argument(
                                            format!(
                                                "destinationFolder \
                                                 {folder:?} is not \
                                                 an existing directory"
                                            ),
                                        ),
                                    );
                                }
                            }
                            conn.command(Op::SetDownloadBehavior {
                                denied: false,
                                folder,
                            })?;
                        }
                        "denied" => {
                            conn.command(Op::SetDownloadBehavior {
                                denied: true,
                                folder: None,
                            })?;
                        }
                        other => {
                            return Err(BiDiError::invalid_argument(format!(
                                "downloadBehavior.type must be allowed/denied, got {other:?}"
                            )))
                        }
                    }
                }
            }
            json!({})
        }

        // ---- network (round 5h: intercept/collectors/headers) ----
        "network.addIntercept" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let phases: Vec<String> = params
                .get("phases")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if phases.is_empty() {
                return Err(BiDiError::invalid_argument(
                    "network.addIntercept requires phases",
                ));
            }
            for phase in &phases {
                if !matches!(
                    phase.as_str(),
                    "beforeRequestSent"
                        | "responseStarted"
                        | "authRequired"
                ) {
                    return Err(BiDiError::invalid_argument(format!(
                        "unknown intercept phase {phase:?}"
                    )));
                }
            }
            let mut patterns = Vec::new();
            if let Some(items) =
                params.get("urlPatterns").and_then(|v| v.as_array())
            {
                for item in items {
                    match item.get("type").and_then(|v| v.as_str()) {
                        Some("string") => patterns.push(
                            rapidon_engine::BidiUrlPattern::Text(
                                item.get("pattern")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                            ),
                        ),
                        Some("pattern") => patterns.push(
                            rapidon_engine::BidiUrlPattern::Components {
                                protocol: item
                                    .get("protocol")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string()),
                                hostname: item
                                    .get("hostname")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string()),
                                port: item
                                    .get("port")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string()),
                                pathname: item
                                    .get("pathname")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string()),
                                search: item
                                    .get("search")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string()),
                            },
                        ),
                        other => {
                            return Err(BiDiError::invalid_argument(
                                format!(
                                    "urlPattern type must be string/pattern, got {other:?}"
                                ),
                            ))
                        }
                    }
                }
            }
            let string_list = |key: &str| -> Vec<String> {
                params
                    .get(key)
                    .and_then(|v| v.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|v| {
                                v.as_str().map(|s| s.to_string())
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            conn.command(Op::BiDiAddIntercept {
                phases,
                patterns,
                contexts: string_list("contexts"),
                user_contexts: string_list("userContexts"),
            })?
        }
        "network.removeIntercept" => {
            conn.require_session()?;
            let intercept = str_param(params, "intercept")?.to_string();
            conn.command(Op::BiDiRemoveIntercept { id: intercept })?;
            json!({})
        }
        "network.continueRequest" => {
            conn.require_session()?;
            check_request_phase(conn, params, &["beforeRequestSent"])?;
            conn.command(Op::BiDiContinueRequest {
                params: params.clone(),
            })?;
            json!({})
        }
        "network.failRequest" => {
            conn.require_session()?;
            check_request_phase(
                conn,
                params,
                &["beforeRequestSent", "responseStarted"],
            )?;
            conn.command(Op::BiDiFailRequest {
                params: params.clone(),
            })?;
            json!({})
        }
        "network.provideResponse" => {
            conn.require_session()?;
            // Spec/WPT: provideResponse is valid in every
            // blocked phase (beforeRequestSent replaces the
            // request, responseStarted replaces the received
            // response, authRequired answers the challenge).
            // Restricting it to beforeRequestSent broke the
            // responseStarted flow (round5_k/round6_b).
            check_request_phase(
                conn,
                params,
                &[
                    "beforeRequestSent",
                    "responseStarted",
                    "authRequired",
                ],
            )?;
            conn.command(Op::BiDiProvideResponse {
                params: params.clone(),
            })?;
            json!({})
        }
        "network.continueResponse" => {
            conn.require_session()?;
            // responseStarted continues the response;
            // authRequired continues with the supplied
            // credentials (WPT continue_response/credentials).
            check_request_phase(
                conn,
                params,
                &["responseStarted", "authRequired"],
            )?;
            conn.command(Op::BiDiContinueResponse {
                params: params.clone(),
            })?;
            json!({})
        }
        "network.continueWithAuth" => {
            conn.require_session()?;
            check_request_phase(conn, params, &["authRequired"])?;
            match params.get("action").and_then(|v| v.as_str()) {
                Some("provideCredentials") => {
                    let credentials = params.get("credentials");
                    let kind = credentials
                        .and_then(|c| c.get("type"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("password");
                    if kind != "password" {
                        return Err(BiDiError::unsupported(format!(
                            "auth credentials type {kind:?} is not                              supported (password only)"
                        )));
                    }
                }
                Some("cancel") | Some("default") => {}
                other => {
                    return Err(BiDiError::invalid_argument(format!(
                        "continueWithAuth action must be                          provideCredentials/cancel/default, got {other:?}"
                    )))
                }
            }
            conn.command(Op::BiDiContinueWithAuth {
                params: params.clone(),
            })?;
            json!({})
        }
        "network.addDataCollector" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let data_types = params
                .get("dataTypes")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if data_types.is_empty() {
                return Err(BiDiError::invalid_argument(
                    "network.addDataCollector requires dataTypes",
                ));
            }
            conn.command(Op::BiDiAddDataCollector {
                params: params.clone(),
            })?
        }
        "network.getData" => {
            conn.require_session()?;
            conn.command(Op::BiDiGetData {
                params: params.clone(),
            })
            .map_err(|e| remap_network_data_error(method, params, e))?
        }
        "network.disownData" => {
            conn.require_session()?;
            conn.command(Op::BiDiDisownData {
                params: params.clone(),
            })
            .map_err(|e| remap_network_data_error(method, params, e))?;
            json!({})
        }
        "network.removeDataCollector" => {
            conn.require_session()?;
            let collector = str_param(params, "collector")?.to_string();
            conn.command(Op::BiDiRemoveDataCollector { id: collector })?;
            json!({})
        }
        "network.setExtraHeaders" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let mut headers = Vec::new();
            if let Some(items) =
                params.get("headers").and_then(|v| v.as_array())
            {
                for item in items {
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let raw = item
                        .get("value")
                        .and_then(|v| v.get("value"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let kind = item
                        .get("value")
                        .and_then(|v| v.get("type"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("string");
                    let value = if kind == "base64" {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(raw)
                            .map_err(|e| {
                                BiDiError::invalid_argument(format!(
                                    "header {name:?} base64 value: {e}"
                                ))
                            })?;
                        String::from_utf8_lossy(&bytes).into_owned()
                    } else {
                        raw.to_string()
                    };
                    if !name.is_empty() {
                        headers.push((name, value));
                    }
                }
            }
            let contexts: Vec<String> = params
                .get("contexts")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            conn.command(Op::BiDiSetExtraHeaders { headers, contexts })?;
            json!({})
        }
        "network.setCacheBehavior" => {
            conn.require_session()?;
            conn.validate_contexts_param(params)?;
            let bypass = match params
                .get("cacheBehavior")
                .and_then(|v| v.as_str())
            {
                Some("bypass") => true,
                Some("default") => false,
                other => {
                    return Err(BiDiError::invalid_argument(format!(
                        "cacheBehavior must be default/bypass,                          got {other:?}"
                    )))
                }
            };
            let contexts: Vec<String> = params
                .get("contexts")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            conn.command(Op::BiDiSetCacheBehavior {
                bypass,
                contexts,
                user_contexts: string_list_param(
                    params, "userContexts"),
            })?;
            json!({})
        }

        _ => {
            // Known BiDi modules we deliberately do not implement.
            let module = method.split('.').next().unwrap_or("");
            if matches!(
                module,
                "bluetooth"
                    | "webExtension"
                    | "speculation"
                    | "cdp"
            ) {
                return Err(BiDiError::unsupported(format!(
                    "{method}: {}", match module {
                        "bluetooth" => "the bluetooth module needs a \
                            Web Bluetooth surface in the engine \
                            (navigator.bluetooth does not exist)",
                        "webExtension" => "the webExtension module \
                            needs an extension install/runtime \
                            surface in the engine",
                        "speculation" => "the speculation module \
                            needs a prerender/prefetch surface in \
                            the engine",
                        _ => "the cdp module needs a bridge from \
                            this BiDi connection to the driver's \
                            CDP session machinery (CDP itself is \
                            available on its own endpoint)",
                    }
                )));
            }
            return Err(BiDiError::new(
                "unknown command",
                format!("unknown BiDi method {method:?}"),
            ));
        }
    };
    Ok((result, false))
}

fn cookie_matches(cookie: &Value, filter: &Value) -> bool {
    for key in ["name", "domain", "path"] {
        if let Some(wanted) = filter.get(key).and_then(|v| v.as_str()) {
            if cookie.get(key).and_then(|v| v.as_str()) != Some(wanted) {
                return false;
            }
        }
    }
    for key in ["secure", "httpOnly"] {
        if let Some(wanted) = filter.get(key).and_then(|v| v.as_bool()) {
            if cookie.get(key).and_then(|v| v.as_bool()) != Some(wanted) {
                return false;
            }
        }
    }
    if let Some(wanted) = filter.get("sameSite").and_then(|v| v.as_str()) {
        let actual = cookie
            .get("sameSite")
            .and_then(|v| v.as_str())
            .unwrap_or("none")
            .to_lowercase();
        if actual != wanted {
            return false;
        }
    }
    if let Some(wanted) = filter.get("size").and_then(|v| v.as_u64()) {
        let name = cookie.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let value = cookie.get("value").and_then(|v| v.as_str()).unwrap_or("");
        if (name.len() + value.len()) as u64 != wanted {
            return false;
        }
    }
    if let Some(wanted) = filter.get("value") {
        let raw = wanted.get("value").and_then(|v| v.as_str()).unwrap_or("");
        let decoded = if wanted.get("type").and_then(|v| v.as_str())
            == Some("base64")
        {
            base64::engine::general_purpose::STANDARD
                .decode(raw)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        } else {
            raw.to_string()
        };
        if cookie.get("value").and_then(|v| v.as_str())
            != Some(decoded.as_str())
        {
            return false;
        }
    }
    if let Some(wanted) = filter.get("expiry").and_then(|v| v.as_u64()) {
        if cookie.get("expiry").and_then(|v| v.as_u64()) != Some(wanted) {
            return false;
        }
    }
    true
}

fn bidi_cookie(cookie: &Value) -> Value {
    let value = cookie.get("value").and_then(|v| v.as_str()).unwrap_or("");
    let mut out = json!({
        "name": cookie.get("name").cloned().unwrap_or(json!("")),
        "value": {"type": "string", "value": value},
        "domain": cookie.get("domain").cloned().unwrap_or(json!("")),
        "path": cookie.get("path").cloned().unwrap_or(json!("/")),
        "size": cookie.get("name").and_then(|v| v.as_str()).unwrap_or("").len() + value.len(),
        "httpOnly": cookie.get("httpOnly").cloned().unwrap_or(json!(false)),
        "secure": cookie.get("secure").cloned().unwrap_or(json!(false)),
        "sameSite": cookie
            .get("sameSite")
            .and_then(|v| v.as_str())
            .unwrap_or("none")
            .to_lowercase(),
    });
    if let Some(expiry) = cookie.get("expiry") {
        out["expiry"] = expiry.clone();
    }
    out
}

/// Convert BiDi input actions to the W3C classic Actions payload the
/// engine already executes. Validation is strict (B1): every
/// malformed source/action is invalid argument, never a silent
/// default — a huge pause duration must not be accepted and hang
/// the session.
fn convert_actions(actions: &[Value]) -> Result<Value, BiDiError> {
    fn bad(message: impl Into<String>) -> BiDiError {
        BiDiError::invalid_argument(message)
    }
    fn req_int(item: &Value, key: &str) -> Result<i64, BiDiError> {
        let value = item
            .get(key)
            .ok_or_else(|| bad(format!("action requires \"{key}\"")))?;
        int_value(value, key).map_err(|e| bad(e.message))
    }
    fn opt_int(item: &Value, key: &str) -> Result<Option<i64>, BiDiError> {
        match item.get(key) {
            None => Ok(None),
            Some(value) => {
                Ok(Some(int_value(value, key).map_err(|e| bad(e.message))?))
            }
        }
    }
    fn req_num(item: &Value, key: &str) -> Result<f64, BiDiError> {
        item.get(key)
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .ok_or_else(|| {
                bad(format!("action requires numeric \"{key}\""))
            })
    }
    fn opt_num(item: &Value, key: &str) -> Result<Option<f64>, BiDiError> {
        match item.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_f64()
                .filter(|v| v.is_finite())
                .map(Some)
                .ok_or_else(|| {
                    bad(format!("\"{key}\" must be a number"))
                }),
        }
    }
    fn pause_duration(item: &Value) -> Result<i64, BiDiError> {
        match opt_int(item, "duration")? {
            None => Ok(0),
            Some(duration) if duration >= 0 => Ok(duration),
            Some(_) => Err(bad("\"duration\" must not be negative")),
        }
    }
    fn origin(item: &Value, wheel: bool) -> Result<Value, BiDiError> {
        let Some(origin) = item.get("origin") else {
            return Ok(json!("viewport"));
        };
        // Spec input.Origin: the strings "viewport"/"pointer"
        // or an element origin object {type:"element", …}.
        if let Some(text) = origin.as_str() {
            return match text {
                "viewport" => Ok(json!("viewport")),
                "pointer" if !wheel => Ok(json!("pointer")),
                "pointer" => Err(bad(
                    "\"pointer\" origin is not supported for \
                     wheel actions",
                )),
                other => Err(bad(format!(
                    "unknown origin {other:?}"
                ))),
            };
        }
        let origin = origin
            .as_object()
            .ok_or_else(|| {
                bad("\"origin\" must be \"viewport\", \"pointer\" \
                     or an element origin object")
            })?;
        let origin = Value::Object(origin.clone());
        match origin.get("type").and_then(|v| v.as_str()) {
            Some("viewport") | Some("context") => Ok(json!("viewport")),
            Some("pointer") if !wheel => Ok(json!("pointer")),
            Some("element") => {
                let element = origin
                    .get("element")
                    .ok_or_else(|| {
                        bad("element origin requires \"element\"")
                    })?;
                let element = element.as_object().ok_or_else(|| {
                    bad("element origin \"element\" must be an object")
                })?;
                let shared = element
                    .get("sharedId")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        element
                            .get("handle")
                            .and_then(|v| v.as_str())
                            .filter(|h| !h.starts_with("handle-"))
                    })
                    .ok_or_else(|| {
                        bad("element origin requires element.sharedId")
                    })?;
                Ok(json!({rapidon_engine::ELEMENT_KEY: shared}))
            }
            Some(other) => Err(bad(format!(
                "unknown origin type {other:?}"
            ))),
            None => Err(bad("origin requires string \"type\"")),
        }
    }
    fn pointer_common(
        item: &Value,
        out: &mut Value,
    ) -> Result<(), BiDiError> {
        for key in ["width", "height"] {
            if let Some(value) = opt_int(item, key)? {
                if value < 0 {
                    return Err(bad(format!(
                        "\"{key}\" must not be negative"
                    )));
                }
                out[key] = json!(value);
            }
        }
        for key in ["pressure", "tangentialPressure"] {
            if let Some(value) = opt_num(item, key)? {
                out[key] = json!(value);
            }
        }
        if let Some(twist) = opt_int(item, "twist")? {
            if !(0..=359).contains(&twist) {
                return Err(bad("\"twist\" must be within 0..=359"));
            }
            out["twist"] = json!(twist);
        }
        for key in ["altitudeAngle", "azimuthAngle"] {
            if let Some(value) = opt_num(item, key)? {
                out[key] = json!(value);
            }
        }
        Ok(())
    }

    let mut sources = Vec::new();
    for source in actions {
        let source = source
            .as_object()
            .ok_or_else(|| bad("input source must be an object"))?;
        let source = Value::Object(source.clone());
        let kind = source
            .get("type")
            .and_then(|v| v.as_str())
            .ok_or_else(|| bad("input source requires string \"type\""))?;
        if !matches!(kind, "key" | "pointer" | "wheel" | "none") {
            return Err(bad(format!(
                "unknown input source type {kind:?}"
            )));
        }
        let id = source
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| bad("input source requires string \"id\""))?
            .to_string();
        let items = source
            .get("actions")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                bad("input source requires \"actions\" array")
            })?;
        let mut converted = Vec::new();
        for item in items {
            let item = item
                .as_object()
                .ok_or_else(|| bad("input action must be an object"))?;
            let item = Value::Object(item.clone());
            let action_type = item
                .get("type")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    bad("input action requires string \"type\"")
                })?;
            let mut out = json!({"type": action_type});
            match (kind, action_type) {
                (_, "pause") => {
                    out["duration"] = json!(pause_duration(&item)?);
                }
                ("key", "keyDown") | ("key", "keyUp") => {
                    let value = item
                        .get("value")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            bad("key action requires string \"value\"")
                        })?;
                    // One grapheme cluster (UAX #29 subset):
                    // combining marks, variation selectors,
                    // emoji modifiers, ZWJ sequences, Hangul
                    // jamo sequences and Indic/Thai vowel signs
                    // ride along with their base.
                    fn extends_cluster(c: char, prev: Option<char>) -> bool {
                        let cp = c as u32;
                        if prev == Some('\u{200d}') || c == '\u{200d}' {
                            return true;
                        }
                        matches!(cp,
                            0x0300..=0x036f | 0x0483..=0x0489
                            | 0x0591..=0x05bd | 0x05bf | 0x05c1..=0x05c2
                            | 0x05c4..=0x05c7 | 0x0610..=0x061a
                            | 0x064b..=0x065f | 0x0670 | 0x06d6..=0x06dc
                            | 0x06df..=0x06e4 | 0x06e7..=0x06e8
                            | 0x06ea..=0x06ed | 0x0711 | 0x0730..=0x074a
                            | 0x07a6..=0x07b0 | 0x07eb..=0x07f3
                            | 0x0816..=0x0819 | 0x081b..=0x0823
                            | 0x0825..=0x0827 | 0x0829..=0x082d
                            | 0x0859..=0x085b | 0x08e3..=0x0902
                            | 0x093a | 0x093c | 0x0941..=0x0948
                            | 0x094d | 0x0951..=0x0957
                            | 0x0962..=0x0963 | 0x0981 | 0x09bc
                            | 0x09c1..=0x09c4 | 0x09cd | 0x09e2..=0x09e3
                            | 0x0a01..=0x0a02 | 0x0a3c | 0x0a41..=0x0a42
                            | 0x0a47..=0x0a48 | 0x0a4b..=0x0a4d
                            | 0x0a51 | 0x0a70..=0x0a71 | 0x0a75
                            | 0x0a81..=0x0a82 | 0x0abc | 0x0ac1..=0x0ac5
                            | 0x0ac7..=0x0ac8 | 0x0acd | 0x0ae2..=0x0ae3
                            | 0x0b01 | 0x0b3c | 0x0b3f | 0x0b41..=0x0b44
                            | 0x0b4d | 0x0b56 | 0x0b62..=0x0b63
                            | 0x0903 | 0x093b | 0x093e..=0x0940
                            | 0x0949..=0x094c | 0x094e..=0x094f
                            | 0x0982..=0x0983 | 0x09be..=0x09c0
                            | 0x09c7..=0x09c8 | 0x09cb..=0x09cc
                            | 0x0a03 | 0x0a3e..=0x0a40 | 0x0a83
                            | 0x0abe..=0x0ac0 | 0x0ac9 | 0x0b02..=0x0b03
                            | 0x0b3e | 0x0b40 | 0x0b47..=0x0b48
                            | 0x0b4b..=0x0b4c
                            | 0x0b82 | 0x0bbe..=0x0bc2 | 0x0bc6..=0x0bc8
                            | 0x0bca..=0x0bcc | 0x0bcd | 0x0bd7
                            | 0x0c00 | 0x0c3e..=0x0c40 | 0x0c46..=0x0c48
                            | 0x0c4a..=0x0c4d | 0x0c55..=0x0c56
                            | 0x0c62..=0x0c63 | 0x0c81 | 0x0cbc | 0x0cbf
                            | 0x0cc6 | 0x0ccc..=0x0ccd | 0x0ce2..=0x0ce3
                            | 0x0d01 | 0x0d41..=0x0d44 | 0x0d4d
                            | 0x0d62..=0x0d63 | 0x0dca | 0x0dd2..=0x0dd4
                            | 0x0dd6 | 0x0e31 | 0x0e33..=0x0e3a
                            | 0x0e47..=0x0e4e | 0x0eb1 | 0x0eb3..=0x0eb9
                            | 0x0ebb..=0x0ebc | 0x0ec8..=0x0ecd
                            | 0x0f18..=0x0f19 | 0x0f35 | 0x0f37 | 0x0f39
                            | 0x0f71..=0x0f7e | 0x0f80..=0x0f84
                            | 0x0f86..=0x0f87 | 0x0f8d..=0x0f97
                            | 0x0f99..=0x0fbc | 0x0fc6 | 0x102d..=0x1030
                            | 0x1032..=0x1037 | 0x1039..=0x103a
                            | 0x103d..=0x103e | 0x1058..=0x1059
                            | 0x105e..=0x1060 | 0x1071..=0x1074
                            | 0x1082 | 0x1085..=0x1086 | 0x108d | 0x109d
                            | 0x1160..=0x11ff
                            | 0x135d..=0x135f | 0x1712..=0x1714
                            | 0x1732..=0x1734 | 0x1752..=0x1753
                            | 0x1772..=0x1773 | 0x17b4..=0x17b5
                            | 0x17b7..=0x17bd | 0x17c6 | 0x17c9..=0x17d3
                            | 0x17dd | 0x180b..=0x180e | 0x18a9
                            | 0x1920..=0x1922 | 0x1927..=0x1928 | 0x1932
                            | 0x1939..=0x193b | 0x1a17..=0x1a18
                            | 0x1a1b | 0x1a56 | 0x1a58..=0x1a5e | 0x1a60
                            | 0x1a62 | 0x1a65..=0x1a6c | 0x1a73..=0x1a7c
                            | 0x1a7f | 0x1ab0..=0x1abe | 0x1b00..=0x1b03
                            | 0x1b34 | 0x1b36..=0x1b3a | 0x1b3c | 0x1b42
                            | 0x1b6b..=0x1b73 | 0x1b80..=0x1b81
                            | 0x1ba2..=0x1ba5 | 0x1ba8..=0x1ba9 | 0x1bab
                            | 0x1be6 | 0x1be8..=0x1be9 | 0x1bed
                            | 0x1bef..=0x1bf1 | 0x1c2c..=0x1c33
                            | 0x1c36..=0x1c37 | 0x1cd0..=0x1cd2
                            | 0x1cd4..=0x1ce0 | 0x1ce2..=0x1ce8
                            | 0x1ced | 0x1cf4 | 0x1cf8..=0x1cf9
                            | 0x1dc0..=0x1df5 | 0x1dfc..=0x1dff
                            | 0x200c | 0x20d0..=0x20f0 | 0x2cef..=0x2cf1
                            | 0x2d7f | 0x2de0..=0x2dff | 0x302a..=0x302d
                            | 0x3099..=0x309a | 0xa66f..=0xa672
                            | 0xa674..=0xa67d | 0xa69e..=0xa69f
                            | 0xa6f0..=0xa6f1 | 0xa802 | 0xa806 | 0xa80b
                            | 0xa825..=0xa826 | 0xa8c4 | 0xa8e0..=0xa8f1
                            | 0xa926..=0xa92d | 0xa947..=0xa951
                            | 0xa980..=0xa982 | 0xa9b3 | 0xa9b6..=0xa9b9
                            | 0xa9bc | 0xa9e5 | 0xaa29..=0xaa2e | 0xaa31..=0xaa32
                            | 0xaa35..=0xaa36 | 0xaa43 | 0xaa4c | 0xaa7c
                            | 0xaab0 | 0xaab2..=0xaab4 | 0xaab7..=0xaab8
                            | 0xaabe..=0xaabf | 0xaac1 | 0xaaec..=0xaaed
                            | 0xaaf6 | 0xabe5 | 0xabe8 | 0xabed
                            | 0xfb1e | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f
                            | 0x101fd | 0x102e0 | 0x10376..=0x1037a
                            | 0x10a01..=0x10a03 | 0x10a05..=0x10a06
                            | 0x10a0c..=0x10a0f | 0x10a38..=0x10a3a
                            | 0x10a3f | 0x10ae5..=0x10ae6
                            | 0x11001 | 0x11038..=0x11046 | 0x1107f..=0x11081
                            | 0x110b3..=0x110b6 | 0x110b9..=0x110ba
                            | 0x11100..=0x11102 | 0x11127..=0x1112b
                            | 0x1112d..=0x11134 | 0x11173
                            | 0x11180..=0x11181 | 0x111b6..=0x111be
                            | 0x111ca..=0x111cc | 0x1122f..=0x11231
                            | 0x11234 | 0x11236..=0x11237 | 0x112df
                            | 0x112e3..=0x112ea | 0x11300..=0x11301
                            | 0x1133c | 0x11340 | 0x11366..=0x1136c
                            | 0x11370..=0x11374 | 0x11438..=0x1143f
                            | 0x11442..=0x11444 | 0x11446
                            | 0x114b3..=0x114b8 | 0x114ba | 0x114bf..=0x114c0
                            | 0x114c2..=0x114c3 | 0x115b2..=0x115b5
                            | 0x115bc..=0x115bd | 0x115bf..=0x115c0
                            | 0x115dc..=0x115dd | 0x11633..=0x1163a
                            | 0x1163d | 0x1163f..=0x11640 | 0x116ab
                            | 0x116ad | 0x116b0..=0x116b5 | 0x116b7
                            | 0x1171d..=0x1171f | 0x11722..=0x11725
                            | 0x11727..=0x1172b | 0x11c30..=0x11c36
                            | 0x11c38..=0x11c3d | 0x11c3f | 0x11c92..=0x11ca7
                            | 0x11caa..=0x11cb0 | 0x11cb2..=0x11cb3
                            | 0x11cb5..=0x11cb6 | 0x16af0..=0x16af4
                            | 0x16b30..=0x16b36 | 0x16f8f..=0x16f92
                            | 0x1bc9d..=0x1bc9e | 0x1d167..=0x1d169
                            | 0x1d173..=0x1d182 | 0x1d185..=0x1d18b
                            | 0x1d1aa..=0x1d1ad | 0x1d242..=0x1d244
                            | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f
                            | 0xe0100..=0xe01ef)
                    }
                    let mut graphemes = 0usize;
                    let mut prev: Option<char> = None;
                    for c in value.chars() {
                        if prev.is_none()
                            || !extends_cluster(c, prev)
                        {
                            graphemes += 1;
                        }
                        prev = Some(c);
                    }
                    if graphemes != 1 {
                        return Err(bad(
                            "key action value must be a single \
                             grapheme",
                        ));
                    }
                    out["value"] = json!(value);
                }
                ("pointer", "pointerDown")
                | ("pointer", "pointerUp") => {
                    let button = req_int(&item, "button")?;
                    if button < 0 {
                        return Err(bad(
                            "\"button\" must not be negative",
                        ));
                    }
                    out["button"] = json!(button);
                    pointer_common(&item, &mut out)?;
                }
                ("pointer", "pointerMove") => {
                    out["x"] = json!(req_num(&item, "x")?);
                    out["y"] = json!(req_num(&item, "y")?);
                    out["duration"] = json!(pause_duration(&item)?);
                    out["origin"] = origin(&item, false)?;
                    pointer_common(&item, &mut out)?;
                }
                ("pointer", "pointerCancel") => {
                    pointer_common(&item, &mut out)?;
                }
                ("wheel", "scroll") => {
                    for key in ["x", "y", "deltaX", "deltaY"] {
                        out[key] = json!(req_int(&item, key)?);
                    }
                    out["duration"] = json!(pause_duration(&item)?);
                    out["origin"] = origin(&item, true)?;
                }
                _ => {
                    return Err(bad(format!(
                        "action type {action_type:?} is not valid \
                         for a {kind:?} source"
                    )))
                }
            }
            converted.push(out);
        }
        let mut source_out = json!({
            "type": kind,
            "id": id,
            "actions": converted,
        });
        if kind == "pointer" {
            let pointer_type = match source.get("parameters") {
                None => "mouse",
                Some(parameters) => {
                    let parameters =
                        parameters.as_object().ok_or_else(|| {
                            bad("\"parameters\" must be an object")
                        })?;
                    match parameters.get("pointerType") {
                        None => "mouse",
                        Some(value) => {
                            let value =
                                value.as_str().ok_or_else(|| {
                                    bad(
                                        "\"pointerType\" must be a \
                                         string",
                                    )
                                })?;
                            if !matches!(
                                value,
                                "mouse" | "pen" | "touch"
                            ) {
                                return Err(bad(format!(
                                    "unknown pointerType {value:?}"
                                )));
                            }
                            // Leak-free: map back to a static.
                            match value {
                                "pen" => "pen",
                                "touch" => "touch",
                                _ => "mouse",
                            }
                        }
                    }
                }
            };
            source_out["parameters"] =
                json!({"pointerType": pointer_type});
        }
        sources.push(source_out);
    }
    Ok(json!({"actions": sources}))
}

/// Script applied after navigation for one preload script.
pub fn preload_apply_script(id: &str, declaration: &str, args: &Value) -> String {
    // B4: eval-parse inside the try (see script.callFunction).
    // The per-document guard keeps one application per
    // document when both the engine preload (before page
    // scripts) and the driver's first-document injection
    // for a new window reach the same document (round 9
    // verification: identical user contexts ran twice).
    let declaration_js =
        serde_json::to_string(&format!("({declaration})")).unwrap();
    let id_js = serde_json::to_string(id).unwrap();
    format!(
        "{SERIALIZER_JS}\n{REVIVER_JS}\ntry {{\n  \
         const __applied = window.__rapidon_preload_applied || \
         (window.__rapidon_preload_applied = {{}});\n  \
         if (!__applied[{id_js}]) {{\n    \
         __applied[{id_js}] = true;\n    \
         const __fn = (0, eval)({declaration_js});\n    \
         if (typeof __fn === 'function') {{\n      \
         __fn.apply(null, {args}.map(__rapidonRev));\n    }}\n  \
         }}\n}} catch (e) {{}}"
    )
}

/// Per-window emulation override values (round 100%, C1):
/// layered user-agent / client-hints / geolocation-error for
/// one browsing context, read by the engine preload getters.
/// `None` clears back to the native identity.
pub fn emulation_override_script(
    user_agent: Option<&str>,
    client_hints: Option<&Value>,
    geo_error: Option<&Value>,
) -> String {
    format!(
        "window.__rapidon_ua_override = {}; \
         window.__rapidon_client_hints = {}; \
         window.__rapidon_geo_error = {}; return null;",
        serde_json::to_string(&user_agent).unwrap(),
        serde_json::to_string(&client_hints).unwrap(),
        serde_json::to_string(&geo_error).unwrap(),
    )
}

/// Console/error capture hook (BiDi log.entryAdded + classic
/// get_log). Defined in the engine and installed by its
/// preload before any page script runs (round 9), so
/// load-time console calls are captured too.
pub const LOG_HOOK_JS: &str = rapidon_engine::LOG_HOOK_JS;

// ---------------------------------------------------------------------
// PNG crop/resize/compose (round 7: screenshot clip, document
// origin stitching, screencast resize). The engine rasterizer
// emits PNG only and has no clip surface on the BiDi path, so
// the driver decodes its own screenshot (8-bit gray/RGB/RGBA/
// gray+alpha/palette, non-interlaced — what the rasterizer
// produces), transforms real pixels, and re-encodes. Anything
// outside that set is an explicit error, never a silent
// full-frame substitute.
// ---------------------------------------------------------------------

struct PngImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn decode_png(bytes: &[u8]) -> Result<PngImage, String> {
    use std::io::Read as _;
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("screenshot is not a PNG".to_string());
    }
    let (mut width, mut height) = (0u32, 0u32);
    let (mut bit_depth, mut color_type, mut interlace) = (0u8, 0u8, 0u8);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(
            bytes[pos..pos + 4].try_into().unwrap(),
        ) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data = bytes
            .get(pos + 8..pos + 8 + len)
            .ok_or("truncated PNG chunk")?;
        match kind {
            b"IHDR" if len >= 13 => {
                width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                bit_depth = data[8];
                color_type = data[9];
                interlace = data[12];
            }
            b"PLTE" => {
                palette = data
                    .chunks_exact(3)
                    .map(|c| [c[0], c[1], c[2]])
                    .collect();
            }
            b"tRNS" => trns = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    if width == 0 || height == 0 || idat.is_empty() {
        return Err("PNG has no image data".to_string());
    }
    if bit_depth != 8 || interlace != 0 {
        return Err(format!(
            "PNG bit depth {bit_depth} / interlace {interlace} is not \
             decodable by the driver clip path"
        ));
    }
    let channels = match color_type {
        0 => 1usize, // gray
        2 => 3,      // RGB
        3 => 1,      // palette
        4 => 2,      // gray + alpha
        6 => 4,      // RGBA
        other => {
            return Err(format!(
                "PNG color type {other} is not decodable by the \
                 driver clip path"
            ))
        }
    };
    let stride = width as usize * channels;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    flate2::read::ZlibDecoder::new(&idat[..])
        .read_to_end(&mut raw)
        .map_err(|e| format!("PNG inflate failed: {e}"))?;
    if raw.len() < (stride + 1) * height as usize {
        return Err("PNG pixel data is short".to_string());
    }
    // Unfilter (PNG filters 0-4, bpp = channels at bit depth 8).
    let mut pixels = vec![0u8; stride * height as usize];
    for y in 0..height as usize {
        let filter = raw[y * (stride + 1)];
        let row = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (done, rest) = pixels.split_at_mut(y * stride);
        let out = &mut rest[..stride];
        let prev: &[u8] = if y == 0 {
            &[]
        } else {
            &done[(y - 1) * stride..y * stride]
        };
        for x in 0..stride {
            let left = if x >= channels { out[x - channels] } else { 0 };
            let up = if y == 0 { 0 } else { prev[x] };
            let up_left = if y == 0 || x < channels {
                0
            } else {
                prev[x - channels]
            };
            let predictor = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                4 => {
                    let p = left as i32 + up as i32 - up_left as i32;
                    let (pa, pb, pc) = (
                        (p - left as i32).abs(),
                        (p - up as i32).abs(),
                        (p - up_left as i32).abs(),
                    );
                    if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        up_left
                    }
                }
                other => return Err(format!("PNG filter {other} unknown")),
            };
            out[x] = row[x].wrapping_add(predictor);
        }
    }
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for i in 0..(width as usize * height as usize) {
        let src = &pixels[i * channels..(i + 1) * channels];
        let dst = &mut rgba[i * 4..(i + 1) * 4];
        match color_type {
            0 => dst.copy_from_slice(&[src[0], src[0], src[0], 255]),
            2 => dst.copy_from_slice(&[src[0], src[1], src[2], 255]),
            3 => {
                let entry = palette
                    .get(src[0] as usize)
                    .copied()
                    .unwrap_or([0, 0, 0]);
                let alpha = trns.get(src[0] as usize).copied().unwrap_or(255);
                dst.copy_from_slice(&[entry[0], entry[1], entry[2], alpha]);
            }
            4 => dst.copy_from_slice(&[src[0], src[0], src[0], src[1]]),
            _ => dst.copy_from_slice(src),
        }
    }
    Ok(PngImage {
        width,
        height,
        rgba,
    })
}

fn encode_png(image: &PngImage) -> Vec<u8> {
    use std::io::Write as _;
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_data = kind.to_vec();
        crc_data.extend_from_slice(data);
        out.extend_from_slice(&png_crc32(&crc_data).to_be_bytes());
    }
    let mut raw = Vec::with_capacity(
        (image.width as usize * 4 + 1) * image.height as usize,
    );
    for y in 0..image.height as usize {
        raw.push(0);
        let start = y * image.width as usize * 4;
        raw.extend_from_slice(
            &image.rgba[start..start + image.width as usize * 4],
        );
    }
    let mut compressed = Vec::new();
    let mut encoder = flate2::write::ZlibEncoder::new(
        &mut compressed,
        flate2::Compression::fast(),
    );
    let _ = encoder.write_all(&raw);
    let _ = encoder.finish();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width.to_be_bytes());
    ihdr.extend_from_slice(&image.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &compressed);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn png_from_b64(data: &str) -> Result<PngImage, BiDiError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| BiDiError::new("unknown error", format!("screenshot base64: {e}")))?;
    decode_png(&bytes).map_err(|e| BiDiError::new("unknown error", e))
}

fn png_to_b64(image: &PngImage) -> String {
    base64::engine::general_purpose::STANDARD.encode(encode_png(image))
}

// ---------------------------------------------------------------------
// Baseline JPEG encoder (round 100%, C1): captureScreenshot
// format "image/jpeg" (+quality) and screencast jpeg frames.
// Hand-rolled over the decoded raster — standard Annex K
// quantization/Huffman tables, 4:4:4 (no chroma subsampling, so
// text stays sharp), quality 1..=100 scaled the libjpeg way.
// Alpha is composited on white, like a browser screenshot.
// ---------------------------------------------------------------------

const JPEG_ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26,
    33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56,
    57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45,
    38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
const JPEG_Q_LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55,
    14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62,
    18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100,
    103, 99,
];
const JPEG_Q_CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];
// Standard Huffman code-length counts + symbols (Annex K).
const JPEG_DC_LUMA_BITS: [u8; 16] =
    [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const JPEG_DC_LUMA_VALS: [u8; 12] =
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const JPEG_DC_CHROMA_BITS: [u8; 16] =
    [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const JPEG_DC_CHROMA_VALS: [u8; 12] =
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const JPEG_AC_LUMA_BITS: [u8; 16] =
    [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const JPEG_AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41,
    0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91,
    0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24,
    0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a,
    0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38,
    0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53,
    0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66,
    0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79,
    0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93,
    0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7,
    0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9,
    0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2,
    0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
const JPEG_AC_CHROMA_BITS: [u8; 16] =
    [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const JPEG_AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12,
    0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14,
    0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15,
    0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17,
    0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37,
    0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a,
    0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78,
    0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a,
    0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3,
    0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5,
    0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
    0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9,
    0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2,
    0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

struct JpegHuff {
    codes: [(u32, u8); 256],
}

impl JpegHuff {
    fn new(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut codes = [(0u32, 0u8); 256];
        let (mut code, mut idx) = (0u32, 0usize);
        for (len, &count) in bits.iter().enumerate() {
            for _ in 0..count {
                codes[vals[idx] as usize] = (code, (len + 1) as u8);
                idx += 1;
                code += 1;
            }
            code <<= 1;
        }
        Self { codes }
    }
}

struct JpegBitWriter {
    out: Vec<u8>,
    acc: u32,
    nbits: u32,
}

impl JpegBitWriter {
    fn push(&mut self, code: u32, len: u8) {
        self.acc = (self.acc << len) | code;
        self.nbits += len as u32;
        while self.nbits >= 8 {
            let byte = (self.acc >> (self.nbits - 8)) as u8;
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
            self.nbits -= 8;
            self.acc &= (1u32 << self.nbits) - 1;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.nbits > 0 {
            let pad = 8 - self.nbits;
            self.push((1u32 << pad) - 1, pad as u8);
        }
        self.out
    }
}

fn jpeg_scaled_quant(base: &[u16; 64], quality: u32) -> [u16; 64] {
    let quality = quality.clamp(1, 100);
    let scale = if quality < 50 {
        5000 / quality
    } else {
        200 - quality * 2
    };
    let mut out = [0u16; 64];
    for (dst, &src) in out.iter_mut().zip(base.iter()) {
        *dst = (((src as u32 * scale) + 50) / 100).clamp(1, 255) as u16;
    }
    out
}

fn encode_jpeg(image: &PngImage, quality: u32) -> Vec<u8> {
    let (w, h) = (image.width.max(1), image.height.max(1));
    let q_luma = jpeg_scaled_quant(&JPEG_Q_LUMA, quality);
    let q_chroma = jpeg_scaled_quant(&JPEG_Q_CHROMA, quality);
    let dc_luma = JpegHuff::new(&JPEG_DC_LUMA_BITS, &JPEG_DC_LUMA_VALS);
    let ac_luma = JpegHuff::new(&JPEG_AC_LUMA_BITS, &JPEG_AC_LUMA_VALS);
    let dc_chroma =
        JpegHuff::new(&JPEG_DC_CHROMA_BITS, &JPEG_DC_CHROMA_VALS);
    let ac_chroma =
        JpegHuff::new(&JPEG_AC_CHROMA_BITS, &JPEG_AC_CHROMA_VALS);

    let mut out: Vec<u8> = Vec::new();
    let marker = |out: &mut Vec<u8>, m: u8, data: &[u8]| {
        out.extend_from_slice(&[0xff, m]);
        out.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(data);
    };
    out.extend_from_slice(&[0xff, 0xd8]); // SOI
    for (id, table) in [(0u8, &q_luma), (1u8, &q_chroma)] {
        let mut data = vec![id];
        for &i in JPEG_ZIGZAG.iter() {
            data.push(table[i] as u8);
        }
        marker(&mut out, 0xdb, &data); // DQT
    }
    // SOF0: 8-bit, 3 components, 1x1 sampling (4:4:4).
    let mut sof = vec![8u8];
    sof.extend_from_slice(&(h as u16).to_be_bytes());
    sof.extend_from_slice(&(w as u16).to_be_bytes());
    sof.push(3);
    sof.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    marker(&mut out, 0xc0, &sof);
    for (class_id, bits, vals) in [
        (0x00u8, &JPEG_DC_LUMA_BITS, &JPEG_DC_LUMA_VALS[..]),
        (0x10, &JPEG_AC_LUMA_BITS, &JPEG_AC_LUMA_VALS[..]),
        (0x01, &JPEG_DC_CHROMA_BITS, &JPEG_DC_CHROMA_VALS[..]),
        (0x11, &JPEG_AC_CHROMA_BITS, &JPEG_AC_CHROMA_VALS[..]),
    ] {
        let mut data = vec![class_id];
        data.extend_from_slice(bits);
        data.extend_from_slice(vals);
        marker(&mut out, 0xc4, &data); // DHT
    }
    marker(
        &mut out,
        0xda, // SOS
        &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0],
    );

    // Pixel -> YCbCr (JFIF), alpha over white, edge-clamped.
    let sample = |x: u32, y: u32| -> (f64, f64, f64) {
        let x = x.min(w - 1) as usize;
        let y = y.min(h - 1) as usize;
        let px = &image.rgba[(y * w as usize + x) * 4..][..4];
        let a = px[3] as f64 / 255.0;
        let r = px[0] as f64 * a + 255.0 * (1.0 - a);
        let g = px[1] as f64 * a + 255.0 * (1.0 - a);
        let b = px[2] as f64 * a + 255.0 * (1.0 - a);
        (
            0.299 * r + 0.587 * g + 0.114 * b,
            -0.16873589 * r - 0.33126411 * g + 0.5 * b + 128.0,
            0.5 * r - 0.41868759 * g - 0.08131241 * b + 128.0,
        )
    };
    // Precompute DCT cosines.
    let mut cos = [[0f64; 8]; 8];
    for (u, row) in cos.iter_mut().enumerate() {
        for (x, cell) in row.iter_mut().enumerate() {
            *cell = ((2 * x + 1) as f64 * u as f64
                * std::f64::consts::PI
                / 16.0)
                .cos();
        }
    }
    let mut writer =
        JpegBitWriter { out: Vec::new(), acc: 0, nbits: 0 };
    let mut prev_dc = [0i32; 3];
    for by in (0..h).step_by(8) {
        for bx in (0..w).step_by(8) {
            for comp in 0..3 {
                let mut block = [0f64; 64];
                for dy in 0..8u32 {
                    for dx in 0..8u32 {
                        let (yy, cb, cr) = sample(bx + dx, by + dy);
                        block[(dy * 8 + dx) as usize] =
                            [yy, cb, cr][comp] - 128.0;
                    }
                }
                // Forward DCT + quantize (direct form; screenshots
                // are small and this runs per capture, not per frame
                // of page JS).
                let quant = if comp == 0 { &q_luma } else { &q_chroma };
                let mut coef = [0i32; 64];
                for v in 0..8 {
                    for u in 0..8 {
                        let mut sum = 0.0;
                        for y in 0..8 {
                            for x in 0..8 {
                                sum += block[y * 8 + x]
                                    * cos[u][x]
                                    * cos[v][y];
                            }
                        }
                        let cu = if u == 0 {
                            std::f64::consts::FRAC_1_SQRT_2
                        } else {
                            1.0
                        };
                        let cv = if v == 0 {
                            std::f64::consts::FRAC_1_SQRT_2
                        } else {
                            1.0
                        };
                        let value = 0.25 * cu * cv * sum;
                        coef[v * 8 + u] =
                            (value / quant[v * 8 + u] as f64).round()
                                as i32;
                    }
                }
                let zig: Vec<i32> =
                    JPEG_ZIGZAG.iter().map(|&i| coef[i]).collect();
                let (dc_table, ac_table) = if comp == 0 {
                    (&dc_luma, &ac_luma)
                } else {
                    (&dc_chroma, &ac_chroma)
                };
                let diff = zig[0] - prev_dc[comp];
                prev_dc[comp] = zig[0];
                let category = if diff == 0 {
                    0
                } else {
                    32 - diff.unsigned_abs().leading_zeros()
                };
                let (code, len) = dc_table.codes[category as usize];
                writer.push(code, len);
                if category > 0 {
                    let bits = if diff < 0 {
                        diff - 1
                    } else {
                        diff
                    };
                    writer.push(
                        (bits & ((1i32 << category) - 1)) as u32,
                        category as u8,
                    );
                }
                let mut run = 0usize;
                for &value in &zig[1..] {
                    if value == 0 {
                        run += 1;
                        continue;
                    }
                    while run > 15 {
                        let (code, len) = ac_table.codes[0xf0];
                        writer.push(code, len);
                        run -= 16;
                    }
                    let size =
                        32 - value.unsigned_abs().leading_zeros();
                    let symbol = ((run as u8) << 4) | size as u8;
                    let (code, len) = ac_table.codes[symbol as usize];
                    writer.push(code, len);
                    let bits = if value < 0 { value - 1 } else { value };
                    writer.push(
                        (bits & ((1i32 << size) - 1)) as u32,
                        size as u8,
                    );
                    run = 0;
                }
                if run > 0 {
                    let (code, len) = ac_table.codes[0x00];
                    writer.push(code, len);
                }
            }
        }
    }
    out.extend_from_slice(&writer.finish());
    out.extend_from_slice(&[0xff, 0xd9]); // EOI
    out
}

fn jpeg_to_b64(image: &PngImage, quality: u32) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(encode_jpeg(image, quality))
}

/// One active screencast (round 100%, C1). Frames are also
/// recorded to a Motion-JPEG AVI file at `path` (the BiDi
/// result's `path`); WebM/MP4 containers are not produced and
/// an explicit video/* mimeType stays unsupported naming that.
struct ScreencastState {
    context: String,
    hash: u64,
    resize: Option<(u32, u32)>,
    jpeg: bool,
    quality: u32,
    path: String,
    width: u32,
    height: u32,
    fps: u32,
    /// JPEG frame bytes, capped so a forgotten screencast
    /// cannot grow without bound.
    frames: Vec<Vec<u8>>,
}

const MAX_SCREENCAST_FRAMES: usize = 3600;

/// Write buffered JPEG frames as a Motion-JPEG AVI (RIFF,
/// avih/strh/strf MJPG, movi 00dc chunks, idx1).
fn write_mjpeg_avi(state: &ScreencastState) -> std::io::Result<()> {
    use std::io::Write as _;
    let (w, h, fps) = (
        state.width.max(1),
        state.height.max(1),
        state.fps.max(1),
    );
    let frames = &state.frames;
    let mut movi: Vec<u8> = Vec::new();
    let mut index: Vec<(u32, u32)> = Vec::new();
    for frame in frames {
        index.push(((movi.len() + 4) as u32, frame.len() as u32));
        movi.extend_from_slice(b"00dc");
        movi.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        movi.extend_from_slice(frame);
        if frame.len() % 2 == 1 {
            movi.push(0);
        }
    }
    let mut hdrl: Vec<u8> = Vec::new();
    // avih (56 bytes)
    let mut avih: Vec<u8> = Vec::new();
    avih.extend_from_slice(&(1_000_000 / fps).to_le_bytes());
    avih.extend_from_slice(&0u32.to_le_bytes()); // max bytes/sec
    avih.extend_from_slice(&0u32.to_le_bytes()); // padding
    avih.extend_from_slice(&0x10u32.to_le_bytes()); // AVIF_HASINDEX
    avih.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    avih.extend_from_slice(&0u32.to_le_bytes()); // initial frames
    avih.extend_from_slice(&1u32.to_le_bytes()); // streams
    avih.extend_from_slice(&0u32.to_le_bytes()); // suggested buffer
    avih.extend_from_slice(&w.to_le_bytes());
    avih.extend_from_slice(&h.to_le_bytes());
    avih.extend_from_slice(&[0u8; 16]);
    hdrl.extend_from_slice(b"avih");
    hdrl.extend_from_slice(&(avih.len() as u32).to_le_bytes());
    hdrl.extend_from_slice(&avih);
    // strl > strh (56) + strf (40)
    let mut strh: Vec<u8> = Vec::new();
    strh.extend_from_slice(b"vids");
    strh.extend_from_slice(b"MJPG");
    strh.extend_from_slice(&0u32.to_le_bytes()); // flags
    strh.extend_from_slice(&0u16.to_le_bytes()); // priority
    strh.extend_from_slice(&0u16.to_le_bytes()); // language
    strh.extend_from_slice(&0u32.to_le_bytes()); // initial frames
    strh.extend_from_slice(&1u32.to_le_bytes()); // scale
    strh.extend_from_slice(&fps.to_le_bytes()); // rate
    strh.extend_from_slice(&0u32.to_le_bytes()); // start
    strh.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    strh.extend_from_slice(&0u32.to_le_bytes()); // suggested buffer
    strh.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // quality
    strh.extend_from_slice(&0u32.to_le_bytes()); // sample size
    strh.extend_from_slice(&0i16.to_le_bytes());
    strh.extend_from_slice(&0i16.to_le_bytes());
    strh.extend_from_slice(&(w as i16).to_le_bytes());
    strh.extend_from_slice(&(h as i16).to_le_bytes());
    let mut strf: Vec<u8> = Vec::new();
    strf.extend_from_slice(&40u32.to_le_bytes());
    strf.extend_from_slice(&(w as i32).to_le_bytes());
    strf.extend_from_slice(&(h as i32).to_le_bytes());
    strf.extend_from_slice(&1u16.to_le_bytes()); // planes
    strf.extend_from_slice(&24u16.to_le_bytes()); // bit count
    strf.extend_from_slice(b"MJPG");
    strf.extend_from_slice(&(w * h * 3).to_le_bytes());
    strf.extend_from_slice(&[0u8; 16]);
    let mut strl: Vec<u8> = Vec::new();
    strl.extend_from_slice(b"strh");
    strl.extend_from_slice(&(strh.len() as u32).to_le_bytes());
    strl.extend_from_slice(&strh);
    strl.extend_from_slice(b"strf");
    strl.extend_from_slice(&(strf.len() as u32).to_le_bytes());
    strl.extend_from_slice(&strf);
    hdrl.extend_from_slice(b"LIST");
    hdrl.extend_from_slice(&((strl.len() + 4) as u32).to_le_bytes());
    hdrl.extend_from_slice(b"strl");
    hdrl.extend_from_slice(&strl);

    let mut idx1: Vec<u8> = Vec::new();
    for (offset, size) in &index {
        idx1.extend_from_slice(b"00dc");
        idx1.extend_from_slice(&0x10u32.to_le_bytes()); // keyframe
        idx1.extend_from_slice(&offset.to_le_bytes());
        idx1.extend_from_slice(&size.to_le_bytes());
    }
    let riff_size = 4
        + (8 + 4 + hdrl.len())
        + (8 + 4 + movi.len())
        + (8 + idx1.len());
    let mut out: Vec<u8> = Vec::with_capacity(riff_size + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(riff_size as u32).to_le_bytes());
    out.extend_from_slice(b"AVI ");
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&((hdrl.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"hdrl");
    out.extend_from_slice(&hdrl);
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&((movi.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"movi");
    out.extend_from_slice(&movi);
    out.extend_from_slice(b"idx1");
    out.extend_from_slice(&(idx1.len() as u32).to_le_bytes());
    out.extend_from_slice(&idx1);
    let mut file = std::fs::File::create(&state.path)?;
    file.write_all(&out)
}

/// Crop `image` to the intersection with (x, y, w, h); the rect
/// may extend past the frame (clamped, like a real clip), but a
/// rect with no overlap is an explicit invalid argument.
fn crop_image(
    image: &PngImage,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<PngImage, BiDiError> {
    let x0 = x.floor().max(0.0) as i64;
    let y0 = y.floor().max(0.0) as i64;
    let x1 = (x + width).ceil().min(image.width as f64) as i64;
    let y1 = (y + height).ceil().min(image.height as f64) as i64;
    if x1 <= x0 || y1 <= y0 {
        return Err(BiDiError::new(
            "unable to capture screen",
            format!(
            "screenshot clip ({x},{y},{width}x{height}) does not \
             intersect the {}x{} frame",
            image.width, image.height
            ),
        ));
    }
    let (cw, ch) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let mut rgba = vec![0u8; cw as usize * ch as usize * 4];
    for row in 0..ch as usize {
        let src = ((y0 as usize + row) * image.width as usize
            + x0 as usize)
            * 4;
        let dst = row * cw as usize * 4;
        rgba[dst..dst + cw as usize * 4]
            .copy_from_slice(&image.rgba[src..src + cw as usize * 4]);
    }
    Ok(PngImage {
        width: cw,
        height: ch,
        rgba,
    })
}

/// Nearest-neighbour resize (screencast frames are previews;
/// the resize is real pixels, declared as nearest in docs).
fn resize_image(image: &PngImage, width: u32, height: u32) -> PngImage {
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        let src_y = y * image.height as usize / height.max(1) as usize;
        for x in 0..width as usize {
            let src_x = x * image.width as usize / width.max(1) as usize;
            let src = (src_y * image.width as usize + src_x) * 4;
            let dst = (y * width as usize + x) * 4;
            rgba[dst..dst + 4].copy_from_slice(&image.rgba[src..src + 4]);
        }
    }
    PngImage {
        width,
        height,
        rgba,
    }
}

// ---------------------------------------------------------------------
// WebSocket serve loop (one thread per connection)
// ---------------------------------------------------------------------

pub fn serve(
    server: Arc<Server>,
    mut stream: TcpStream,
    initial: Vec<u8>,
    session_id: Option<String>,
    host: Option<String>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_nonblocking(true);
    // Writes are shared with dispatch threads for commands that
    // can block on a paused intercept/dialog (round 5h): the
    // connection loop must keep reading (provideResponse) and
    // pushing events while a navigate is in flight.
    let writer = Arc::new(std::sync::Mutex::new(
        stream.try_clone().expect("clone websocket stream"),
    ));
    let mut conn = Connection {
        server,
        session_id,
        shared: Arc::new(std::sync::Mutex::new(SharedConn::default())),
        host,
        screencasts: Arc::new(std::sync::Mutex::new(HashMap::new())),
        next_screencast: 0,
        pending_screencast_frames: Vec::new(),
        channel_draining: Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        ),
        event_drain: Arc::new(std::sync::Mutex::new(())),
    };
    // Baseline at connect (round 9): the classic session's
    // recorded-event log outlives BiDi connections, so a
    // fresh connection must not replay history into the
    // event buffer. Events after connect are buffered
    // until a matching subscription arrives.
    if let Some(session_id) = &conn.session_id {
        if let Ok(poll) = conn.server.session_command(
            session_id,
            Op::BiDiPoll { after: u64::MAX },
        ) {
            if let Some(seq) = poll.get("seq").and_then(|v| v.as_u64()) {
                conn.shared.lock().unwrap().event_cursor = seq;
            }
        }
    }
    let mut buffer = initial;
    let mut fragment = String::new();
    let mut last_poll = Instant::now();
    let mut read_chunk = [0u8; 16384];
    loop {
        // Parse every complete frame already buffered.
        loop {
            match parse_frame(&buffer) {
                Ok(Some((frame, consumed))) => {
                    buffer.drain(..consumed);
                    match frame {
                        Frame::Ping(payload) => {
                            if write_frame(
                                &mut writer.lock().unwrap(),
                                0xA,
                                &payload,
                            )
                            .is_err()
                            {
                                return;
                            }
                        }
                        Frame::Pong => {}
                        Frame::Close => {
                            let _ =
                                write_frame(&mut writer.lock().unwrap(), 0x8, &[]);
                            return;
                        }
                        Frame::Text(text) => {
                            let message = if let Some(rest) =
                                text.strip_prefix("\u{1}fragment\u{1}")
                            {
                                fragment.push_str(rest);
                                continue;
                            } else if !fragment.is_empty() {
                                let full = format!("{fragment}{text}");
                                fragment.clear();
                                full
                            } else {
                                text
                            };
                            if handle_message(&mut conn, &writer, &message) {
                                return;
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    let _ = write_frame(&mut stream, 0x8, &[]);
                    return;
                }
            }
        }
        // Read more (non-blocking).
        use std::io::Read as _;
        match stream.read(&mut read_chunk) {
            Ok(0) => return,
            Ok(n) => buffer.extend_from_slice(&read_chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return,
        }
        // Drain events into the buffer and push subscribed
        // ones. Draining runs even without a subscription so
        // events are buffered (and context/realm bookkeeping
        // stays current) for a later subscribe (round 9).
        if conn.session_id.is_some()
            && last_poll.elapsed() >= POLL_INTERVAL
        {
            last_poll = Instant::now();
            if push_events(&mut conn, &writer).is_err() {
                return;
            }
            if push_screencast_frames(&mut conn, &writer).is_err() {
                return;
            }
            if conn.is_subscribed("script.message")
                && !conn
                    .channel_draining
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let mut drain_conn = conn.clone();
                let drain_writer = writer.clone();
                let flag = conn.channel_draining.clone();
                std::thread::spawn(move || {
                    let _ = push_channel_messages(
                        &mut drain_conn,
                        &drain_writer,
                    );
                    flag.store(false, std::sync::atomic::Ordering::SeqCst);
                });
            }
        }
    }
}

/// Returns true when the connection should close.
fn handle_message(
    conn: &mut Connection,
    writer: &Arc<std::sync::Mutex<TcpStream>>,
    text: &str,
) -> bool {
    let parsed: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(e) => {
            let _ = write_json(
                &mut writer.lock().unwrap(),
                &json!({
                    "type": "error",
                    "id": Value::Null,
                    "error": "invalid argument",
                    "message": format!("BiDi message is not valid JSON: {e}"),
                }),
            );
            return false;
        }
    };
    let id = parsed.get("id").cloned().unwrap_or(Value::Null);
    let method = parsed.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = parsed.get("params").cloned().unwrap_or(json!({}));
    // Commands that can block inside page JS / a paused network
    // intercept run on their own thread; the connection loop
    // stays free to read continue/fail/provide and push the
    // beforeRequestSent event. They never mutate connection
    // state (subscriptions/session), so a clone is exact.
    const BLOCKING: &[&str] = &[
        "browsingContext.navigate",
        // promptUnload=true can block on a beforeunload prompt
        // until handleUserPrompt arrives on this connection.
        "browsingContext.close",
        "browsingContext.reload",
        "browsingContext.traverseHistory",
        "script.evaluate",
        "script.callFunction",
        "input.performActions",
    ];
    if BLOCKING.contains(&method) {
        let mut thread_conn = conn.clone();
        let thread_writer = writer.clone();
        let method = method.to_string();
        std::thread::spawn(move || {
            let outcome = dispatch(&mut thread_conn, &method, &params);
            // Events the command produced (realmCreated,
            // log.entryAdded, navigation events) go out before
            // the response, so wait_for_event after the command
            // cannot race the poll loop (B2).
            let _ = push_events(&mut thread_conn, &thread_writer);
            if thread_conn.is_subscribed("script.message") {
                let _ =
                    push_channel_messages(&mut thread_conn, &thread_writer);
            }
            let response = match outcome {
                Ok((result, _close)) => {
                    json!({"type": "success", "id": id, "result": result})
                }
                Err(error) => json!({
                    "type": "error",
                    "id": id,
                    "error": error.error,
                    "message": error.message,
                }),
            };
            let _ = write_json(&mut thread_writer.lock().unwrap(), &response);
        });
        return false;
    }
    let outcome = dispatch(conn, method, &params);
    if conn.session_id.is_some() {
        let _ = push_events(conn, writer);
        if matches!(
            method,
            "browsingContext.create"
                | "browsingContext.close"
                | "browsingContext.handleUserPrompt"
                | "input.setFiles"
                | "network.continueRequest"
                | "network.failRequest"
                | "network.provideResponse"
                | "network.continueResponse"
                | "network.continueWithAuth"
        ) && conn.is_subscribed("script.message")
        {
            let _ = push_channel_messages(conn, writer);
        }
    }
    match outcome {
        Ok((result, close)) => {
            let _ = write_json(
                &mut writer.lock().unwrap(),
                &json!({"type": "success", "id": id, "result": result}),
            );
            close
        }
        Err(error) => {
            let _ = write_json(
                &mut writer.lock().unwrap(),
                &json!({
                    "type": "error",
                    "id": id,
                    "error": error.error,
                    "message": error.message,
                }),
            );
            false
        }
    }
}


/// Screencast frames (round 5k): capture each active screencast
/// context at poll cadence and emit
/// browsingContext.screencastFrame when the raster changed.
/// Frame capture goes through the session like captureScreenshot,
/// so a busy session delays frames rather than wedging them.
fn push_screencast_frames(
    conn: &mut Connection,
    writer: &Arc<std::sync::Mutex<TcpStream>>,
) -> std::io::Result<()> {
    // Round 100% (C1): frames are recorded to the screencast
    // file whether or not anyone subscribed to frame events.
    let subscribed = conn.is_subscribed("browsingContext.screencastFrame");
    if subscribed {
        for (context, screencast, frame) in
            std::mem::take(&mut conn.pending_screencast_frames)
        {
            write_json(
                &mut writer.lock().unwrap(),
                &json!({
                    "type": "event",
                    "method": "browsingContext.screencastFrame",
                    "params": {
                        "context": context,
                        "screencast": screencast,
                        "frame": frame,
                    },
                }),
            )?;
        }
    } else {
        conn.pending_screencast_frames.clear();
    }
    let active: Vec<(
        String,
        String,
        u64,
        Option<(u32, u32)>,
        bool,
        u32,
    )> = conn
        .screencasts
        .lock()
        .unwrap()
        .iter()
        .map(|(id, state)| {
            (
                id.clone(),
                state.context.clone(),
                state.hash,
                state.resize,
                state.jpeg,
                state.quality,
            )
        })
        .collect();
    for (id, context, last_hash, resize, jpeg, quality) in active {
        let Ok(frame) = conn.command(Op::BiDiScreenshot {
            context: context.clone(),
        }) else {
            continue;
        };
        let Some(raw_frame) =
            frame.get("data").and_then(|v| v.as_str())
        else {
            continue;
        };
        let Ok(image) = png_from_b64(raw_frame) else {
            continue;
        };
        let image = match resize {
            Some((w, h)) => resize_image(&image, w, h),
            None => image,
        };
        let frame_text = if jpeg {
            jpeg_to_b64(&image, quality)
        } else {
            png_to_b64(&image)
        };
        let hash = frame_hash(&frame_text);
        if hash == last_hash {
            continue;
        }
        if let Some(entry) = conn.screencasts.lock().unwrap().get_mut(&id) {
            entry.hash = hash;
            if entry.frames.len() < MAX_SCREENCAST_FRAMES {
                entry.frames.push(encode_jpeg(&image, quality));
            }
        }
        if !subscribed {
            continue;
        }
        write_json(
            &mut writer.lock().unwrap(),
            &json!({
                "type": "event",
                "method": "browsingContext.screencastFrame",
                "params": {
                    "context": context,
                    "screencast": id,
                    "frame": frame_text,
                },
            }),
        )?;
    }
    Ok(())
}

/// Drain script-channel queues (round 7) into `script.message`
/// events. Only runs while subscribed; each context is drained
/// with one evaluate, and a busy/dialog-blocked context simply
/// keeps its queue for the next poll.
fn push_channel_messages(
    conn: &mut Connection,
    writer: &Arc<std::sync::Mutex<TcpStream>>,
) -> std::io::Result<()> {
    if !conn.is_subscribed("script.message") {
        return Ok(());
    }
    let Ok(contexts) = conn.contexts() else {
        return Ok(());
    };
    for entry in contexts {
        let Some(context) = entry.get("context").and_then(|v| v.as_str())
        else {
            continue;
        };
        let context = context.to_string();
        if !subscription_matches(
            conn,
            "script.message",
            &json!({"source": {"context": context}}),
        ) {
            continue;
        }
        let drained = conn.command(Op::BiDiEvaluate {
            context: context.clone(),
            script: "const __q = window.__rapidonChannelQueue || []; \
                     window.__rapidonChannelQueue = []; return __q;"
                .to_string(),
            args: json!([]),
            await_promise: false,
        });
        let Ok(Value::Array(messages)) = drained else {
            continue;
        };
        for mut message in messages {
            let channel = message
                .get("channel")
                .cloned()
                .unwrap_or(Value::Null);
            let mut data = message
                .get_mut("data")
                .map(|d| std::mem::take(d))
                .unwrap_or_else(|| json!({"type": "undefined"}));
            finish_remote_value(&mut data, &context, true);
            let mut source = json!({
                "realm": conn.realm_for(&context),
                "context": context,
            });
            if let Some(user) = conn
                .shared
                .lock()
                .unwrap()
                .context_user
                .get(&context)
                .cloned()
            {
                source["userContext"] = json!(user);
            }
            write_json(
                &mut writer.lock().unwrap(),
                &json!({
                    "type": "event",
                    "method": "script.message",
                    "params": {
                        "channel": channel,
                        "data": data,
                        "source": source,
                    },
                }),
            )?;
        }
    }
    Ok(())
}

/// The browsing context an event belongs to, wherever the
/// producer put it (top-level, log/script source, network
/// request). `None` for session-wide events.
fn event_context(params: &Value) -> Option<String> {
    if let Some(context) = params.get("context").and_then(|v| v.as_str()) {
        return Some(context.to_string());
    }
    if let Some(context) = params
        .get("source")
        .and_then(|s| s.get("context"))
        .and_then(|v| v.as_str())
    {
        return Some(context.to_string());
    }
    None
}

/// Bring a driver-recorded event up to the spec shape (B2/B3):
/// contextCreated/Destroyed carry the full BrowsingContextInfo
/// (`children` included), realm events omit a null `sandbox`
/// and use the generation realm id, userPromptOpened carries
/// its `handler`, log levels use the spec vocabulary, and
/// network cookie/header shapes are completed. Also updates
/// the shared context/realm bookkeeping from *every* event,
/// subscribed or not, so getRealms and user-context scoping
/// stay correct.
fn enrich_event(
    conn: &Connection,
    method: &str,
    params: &mut Value,
) {
    let context = event_context(params);
    match method {
        "browsingContext.contextCreated"
        | "browsingContext.contextDestroyed" => {
            if let Some(object) = params.as_object_mut() {
                // contextCreated carries children:null;
                // contextDestroyed carries the destroyed
                // subtree as a children list (WPT shape).
                object.entry("children").or_insert_with(|| {
                    if method.ends_with("contextDestroyed") {
                        json!([])
                    } else {
                        Value::Null
                    }
                });
                object.entry("parent").or_insert(Value::Null);
                object.entry("originalOpener").or_insert(Value::Null);
                object
                    .entry("hasPlannedNavigation")
                    .or_insert(json!(false));
                if let Some(context) = &context {
                    object
                        .entry("clientWindow")
                        .or_insert_with(|| json!(context));
                }
            }
            if let Some(object) = params.as_object_mut() {
                object.remove("__rapidonSynthetic");
            }
            if let Some(context) = &context {
                let user = params
                    .get("userContext")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let parent = params
                    .get("parent")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let mut shared = conn.shared.lock().unwrap();
                if let Some(parent) = parent {
                    shared
                        .context_parent
                        .insert(context.clone(), parent);
                }
                if method.ends_with("contextCreated") {
                    if let Some(user) = user {
                        // The producer hardcodes "default"; a
                        // context we already know keeps its real
                        // user context.
                        shared
                            .context_user
                            .entry(context.clone())
                            .or_insert(user);
                    }
                    if let Some(known) =
                        shared.context_user.get(context).cloned()
                    {
                        drop(shared);
                        if let Some(object) = params.as_object_mut() {
                            object.insert(
                                "userContext".to_string(),
                                json!(known),
                            );
                        }
                    }
                } else {
                    shared.context_user.remove(context);
                    // realm_gen survives: the realmDestroyed
                    // for this context is enriched after the
                    // contextDestroyed and must keep the
                    // destroyed realm's generation (context
                    // ids are never reused).
                }
            }
        }
        "script.realmCreated" | "script.realmDestroyed" => {
            let synthetic = params
                .get("__rapidonSynthetic")
                .and_then(|v| v.as_bool())
                == Some(true);
            let worker_realm = params
                .get("__rapidonWorkerRealm")
                .and_then(|v| v.as_bool())
                == Some(true);
            if worker_realm {
                // Worker realm: keep its own realm id (no
                // generation rewrite, no window generation
                // bump); owners point at the current window
                // realm so they agree with script.getRealms.
                if let Some(object) = params.as_object_mut() {
                    object.remove("__rapidonWorkerRealm");
                    if let Some(context) = &context {
                        let owner = conn.realm_for(context);
                        if object.contains_key("owners") {
                            object.insert(
                                "owners".to_string(),
                                json!([owner]),
                            );
                        }
                    }
                }
            } else
            if let Some(object) = params.as_object_mut() {
                object.remove("__rapidonSynthetic");
                if object.get("sandbox").map(|v| v.is_null()).unwrap_or(false) {
                    object.remove("sandbox");
                }
            }
            if let Some(context) = &context {
                if let Some(user) = conn
                    .shared
                    .lock()
                    .unwrap()
                    .context_user
                    .get(context)
                    .cloned()
                {
                    if let Some(object) = params.as_object_mut() {
                        object
                            .entry("userContext".to_string())
                            .or_insert_with(|| json!(user));
                    }
                }
            }
            if synthetic {
                // Subscribe-step report of an existing realm:
                // keep the current generation so the event
                // agrees with script.getRealms. Seed the
                // generation so the next document's
                // realmCreated advances it (round 9: without
                // the seed the first navigation re-used
                // generation 0 for a different realm).
                if let Some(context) = &context {
                    conn.shared
                        .lock()
                        .unwrap()
                        .realm_gen
                        .entry(context.clone())
                        .or_insert(0);
                    let realm = conn.realm_for(context);
                    if let Some(object) = params.as_object_mut() {
                        object.insert(
                            "realm".to_string(),
                            json!(realm),
                        );
                    }
                }
            } else
            if let Some(context) = &context {
                let generation = {
                    let mut shared = conn.shared.lock().unwrap();
                    match shared.realm_gen.get_mut(context) {
                        Some(entry) => {
                            if method == "script.realmCreated" {
                                *entry += 1;
                            }
                            *entry
                        }
                        None => {
                            shared
                                .realm_gen
                                .insert(context.clone(), 0);
                            0
                        }
                    }
                };
                if let Some(object) = params.as_object_mut() {
                    object.insert(
                        "realm".to_string(),
                        json!(format!("realm:{context}:{generation}")),
                    );
                }
            }
        }
        "browsingContext.navigationStarted"
        | "browsingContext.navigationCommitted"
        | "browsingContext.navigationFailed"
        | "browsingContext.navigationAborted"
        | "browsingContext.domContentLoaded"
        | "browsingContext.load"
        | "browsingContext.fragmentNavigated"
        | "browsingContext.historyUpdated" => {
            // Navigation/history events carry the context's
            // user context when known. historyUpdated is a
            // same-document update: no new realm.
            if let Some(context) = &context {
                if let Some(user) = conn
                    .shared
                    .lock()
                    .unwrap()
                    .context_user
                    .get(context)
                    .cloned()
                {
                    if let Some(object) = params.as_object_mut() {
                        object
                            .entry("userContext".to_string())
                            .or_insert_with(|| json!(user));
                    }
                }
            }
        }
        "browsingContext.userPromptOpened" => {
            if let Some(object) = params.as_object_mut() {
                if object.get("handler").map(|v| v.is_null()).unwrap_or(true)
                {
                    object.insert(
                        "handler".to_string(),
                        json!("dismiss"),
                    );
                }
                if object.get("type").and_then(|v| v.as_str())
                    == Some("prompt")
                    && object
                        .get("defaultValue")
                        .map(|v| v.is_null())
                        .unwrap_or(true)
                {
                    object.insert(
                        "defaultValue".to_string(),
                        json!(""),
                    );
                }
                if let Some(context) = &context {
                    let user = conn
                        .shared
                        .lock()
                        .unwrap()
                        .context_user
                        .get(context)
                        .cloned()
                        .unwrap_or_else(|| "default".to_string());
                    object
                        .entry("userContext")
                        .or_insert_with(|| json!(user));
                }
            }
        }
        "browsingContext.userPromptClosed" => {
            if let Some(context) = &context {
                let top = context
                    .split("/frame-")
                    .next()
                    .unwrap_or(context)
                    .to_string();
                let user = {
                    let shared = conn.shared.lock().unwrap();
                    shared
                        .context_user
                        .get(context)
                        .or_else(|| shared.context_user.get(&top))
                        .cloned()
                        .unwrap_or_else(|| "default".to_string())
                };
                if let Some(object) = params.as_object_mut() {
                    object
                        .entry("userContext")
                        .or_insert_with(|| json!(user));
                }
            }
        }
        "log.entryAdded" => {
            if let Some(object) = params.as_object_mut() {
                if let Some(level) =
                    object.get("level").and_then(|v| v.as_str())
                {
                    let mapped = match level {
                        "log" => "info",
                        "warning" => "warn",
                        other => other,
                    };
                    if mapped != level {
                        object.insert(
                            "level".to_string(),
                            json!(mapped),
                        );
                    }
                }
                if let Some(context) = &context {
                    let realm = conn.realm_for(context);
                    if let Some(source) = object
                        .get_mut("source")
                        .and_then(|s| s.as_object_mut())
                    {
                        source.insert("realm".to_string(), json!(realm));
                        if let Some(user) = conn
                            .shared
                            .lock()
                            .unwrap()
                            .context_user
                            .get(context)
                            .cloned()
                        {
                            source.insert(
                                "userContext".to_string(),
                                json!(user),
                            );
                        }
                    }
                }
            }
        }
        "browsingContext.downloadWillBegin"
        | "browsingContext.downloadEnd" => {
            if let Some(object) = params.as_object_mut() {
                // The producer records both events from one
                // download record (same context/url/timestamp)
                // without an id; derive the correlating id
                // deterministically from those fields so
                // willBegin and end agree.
                if !object.contains_key("download") {
                    let material = format!(
                        "{}|{}|{}",
                        object
                            .get("context")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default(),
                        object
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default(),
                        object
                            .get("timestamp")
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                    );
                    let mut hash: u64 = 0xcbf29ce484222325;
                    for byte in material.bytes() {
                        hash ^= byte as u64;
                        hash = hash.wrapping_mul(0x100000001b3);
                    }
                    object.insert(
                        "download".to_string(),
                        json!(format!("download-{hash:016x}")),
                    );
                }
                object.entry("navigation").or_insert(Value::Null);
            }
        }
        _ if method.starts_with("network.") => {
            if let Some(object) = params.as_object_mut() {
                // Base network event shape: isBlocked is
                // always present (paused events carry true +
                // intercepts; completed exchanges are false
                // and must not carry intercepts).
                let blocked = object
                    .get("isBlocked")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if let Some(request_id) = object
                    .get("request")
                    .and_then(|r| r.get("request"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                {
                    let phase = method
                        .strip_prefix("network.")
                        .unwrap_or(method);
                    let mut shared = conn.shared.lock().unwrap();
                    if blocked
                        && matches!(
                            phase,
                            "beforeRequestSent"
                                | "responseStarted"
                                | "authRequired"
                        )
                    {
                        shared
                            .request_phases
                            .insert(request_id, phase.to_string());
                    } else if matches!(
                        phase,
                        "responseCompleted" | "fetchError"
                    ) {
                        shared.request_phases.remove(&request_id);
                    }
                }
                object.insert("isBlocked".to_string(), json!(blocked));
                if !blocked {
                    object.remove("intercepts");
                }
                object.entry("navigation").or_insert(Value::Null);
                object.entry("redirectCount").or_insert(json!(0));
                object.entry("context").or_insert(Value::Null);
                if method == "network.authRequired" {
                    object
                        .entry("authChallenges")
                        .or_insert_with(|| json!([]));
                }
                if let Some(request) = object
                    .get_mut("request")
                    .and_then(|v| v.as_object_mut())
                {
                    // initiatorType is part of RequestData;
                    // the capture store does not classify the
                    // initiator, so it is null (unknown), never
                    // invented.
                    request
                        .entry("initiatorType")
                        .or_insert(Value::Null);
                    request.entry("destination").or_insert(json!(""));
                    request.entry("cookies").or_insert_with(|| json!([]));
                    request.entry("headers").or_insert_with(|| json!([]));
                    request.entry("headersSize").or_insert(json!(0));
                    request.entry("bodySize").or_insert(Value::Null);
                }
                if let Some(response) = object
                    .get_mut("response")
                    .and_then(|v| v.as_object_mut())
                {
                    response.entry("protocol").or_insert(json!(""));
                    response.entry("statusText").or_insert(json!(""));
                    response.entry("fromCache").or_insert(json!(false));
                    response.entry("headers").or_insert_with(|| json!([]));
                    response.entry("mimeType").or_insert(json!(""));
                    response.entry("bytesReceived").or_insert(json!(0));
                    response.entry("headersSize").or_insert(json!(0));
                    response.entry("bodySize").or_insert(Value::Null);
                    response
                        .entry("content")
                        .or_insert_with(|| json!({"size": 0}));
                    if method == "network.authRequired" {
                        response
                            .entry("authChallenges")
                            .or_insert_with(|| json!([]));
                    }
                }
            }
        }
        _ => {}
    }
    // Network events: complete cookie/header value shapes.
    enrich_network_value(params);
}

fn enrich_network_value(value: &mut Value) {
    match value {
        Value::Object(object) => {
            // A cookie object (name + value{type,value}):
            // size counts name+value, sameSite defaults to
            // "none" for secure cookies without one.
            let is_cookie = object.contains_key("name")
                && object
                    .get("value")
                    .and_then(|v| v.get("type"))
                    .is_some();
            if is_cookie {
                let name_len = object
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.len())
                    .unwrap_or(0);
                let value_len = object
                    .get("value")
                    .and_then(|v| v.get("value"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.len())
                    .unwrap_or(0);
                object.insert(
                    "size".to_string(),
                    json!(name_len + value_len),
                );
                object
                    .entry("sameSite")
                    .or_insert_with(|| json!("none"));
                object
                    .entry("httpOnly")
                    .or_insert_with(|| json!(false));
                object.entry("secure").or_insert_with(|| json!(false));
                object.entry("path").or_insert_with(|| json!("/"));
                object.entry("domain").or_insert_with(|| json!(""));
            }
            for child in object.values_mut() {
                enrich_network_value(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                enrich_network_value(item);
            }
        }
        _ => {}
    }
}

fn subscription_matches(
    conn: &Connection,
    method: &str,
    params: &Value,
) -> bool {
    let context = event_context(params);
    let shared = conn.shared.lock().unwrap();
    shared.subscriptions.iter().any(|sub| {
        if !sub.events.contains(method) {
            return false;
        }
        if let Some(contexts) = &sub.contexts {
            match &context {
                Some(context) => {
                    // A scope includes descendant frames. A
                    // subscription naming a child context
                    // applies to its top-level context, so
                    // sibling-frame events are reported too.
                    let root_of = |id: &str| {
                        id.split("/frame-").next().unwrap_or(id).to_string()
                    };
                    if contexts.iter().any(|scope| {
                        scope.contains("/frame-")
                            && root_of(scope) == root_of(context)
                    }) {
                        true
                    } else {
                        let mut current = context.as_str();
                        loop {
                            if contexts.contains(current) {
                                break true;
                            }
                            match shared.context_parent.get(current) {
                                Some(parent) => current = parent,
                                None => break false,
                            }
                        }
                    }
                }
                // Session-wide events go to every scope.
                None => true,
            }
        } else if let Some(users) = &sub.user_contexts {
            let user = params
                .get("userContext")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    context
                        .as_ref()
                        .and_then(|c| shared.context_user.get(c).cloned())
                });
            match user {
                Some(user) => users.contains(&user),
                None => context.is_none(),
            }
        } else {
            true
        }
    })
}

fn push_events(
    conn: &mut Connection,
    writer: &Arc<std::sync::Mutex<TcpStream>>,
) -> std::io::Result<()> {
    let _drain = conn.event_drain.lock().unwrap();
    let Some(session_id) = conn.session_id.clone() else {
        return Ok(());
    };
    let after = conn.shared.lock().unwrap().event_cursor;
    let debug_events = std::env::var_os("RAPIDON_DEBUG_EVENTS").is_some();
    let poll = match conn
        .server
        .session_command(&session_id, Op::BiDiPoll { after })
    {
        Ok(poll) => poll,
        Err(_) => return Ok(()), // session gone; commands will say so
    };
    if let Some(seq) = poll.get("seq").and_then(|v| v.as_u64()) {
        let mut shared = conn.shared.lock().unwrap();
        if seq > shared.event_cursor {
            shared.event_cursor = seq;
        }
    }
    if debug_events {
        eprintln!(
            "push_events after={after} seq={:?} events={}",
            poll.get("seq"),
            poll.get("events")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        );
    }
    let events = poll
        .get("events")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    // Enrich fresh events once, in drain order: enrichment
    // is stateful (realm generations, request phases), so a
    // buffered event must never be enriched twice.
    let mut fresh: Vec<(String, Value)> = Vec::new();
    for event in events {
        let method = event
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut params = event.get("params").cloned().unwrap_or(json!({}));
        enrich_event(conn, &method, &mut params);
        fresh.push((method, params));
    }
    // Synthetic subscribe-step reports carry the context's
    // *current* state (url/realm after navigation); a
    // buffered real contextCreated/realmCreated for the
    // same context is stale by comparison (about:blank at
    // creation, an old realm generation) and must not
    // replace or precede it. The synthetic wins: drop
    // buffered/fresh duplicates of the same method+context
    // (round 9 verification: context_created/realm_created
    // subscribe_steps regressed when the buffer retained
    // the real event and the synthetic was skipped).
    let pending: Vec<(String, Value)> = std::mem::take(
        &mut conn.shared.lock().unwrap().pending_events,
    );
    let mut synthetic: Vec<(String, Value)> = Vec::new();
    for (method, mut params) in pending {
        let context = event_context(&params);
        {
            // The subscribe-step report supersedes the whole
            // buffered history of that method: contexts/realms
            // that still exist are reported with current
            // state, and a buffered event for a superseded
            // incarnation (e.g. a frame context replaced by
            // traverseHistory) must not be delivered as an
            // extra existing realm/context.
            let mut shared = conn.shared.lock().unwrap();
            shared
                .buffered_events
                .retain(|(m, _)| m != &method);
        }
        fresh.retain(|(m, p)| {
            !(m == &method && event_context(p) == context)
        });
        enrich_event(conn, &method, &mut params);
        synthetic.push((method, params));
    }
    // One ordered queue: previously buffered, then the
    // subscribe-step reports, then fresh. Deliver what a
    // subscription matches; retain the rest in the buffer
    // for a later, broader subscription (round 9) instead
    // of dropping it at drain time.
    let mut queue: std::collections::VecDeque<(String, Value)> =
        std::mem::take(
            &mut conn.shared.lock().unwrap().buffered_events,
        );
    queue.extend(synthetic);
    queue.extend(fresh);
    let mut retained: std::collections::VecDeque<(String, Value)> =
        std::collections::VecDeque::new();
    for (method, params) in queue {
        let matched = subscription_matches(conn, &method, &params);
        if debug_events && method.starts_with("network.") {
            eprintln!(
                "event {method} matched={matched} conn={:p} context={:?} subs={}",
                Arc::as_ptr(&conn.shared),
                params.get("context"),
                conn.shared.lock().unwrap().subscriptions.len()
            );
        }
        if matched {
            write_json(
                &mut writer.lock().unwrap(),
                &json!({"type": "event", "method": method, "params": params}),
            )?;
        } else {
            retained.push_back((method, params));
        }
    }
    // Cap the buffer oldest-first so a long unsubscribed
    // session cannot grow it without bound.
    while retained.len() > 1000 {
        retained.pop_front();
    }
    conn.shared.lock().unwrap().buffered_events = retained;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_accept_key_rfc6455() {
        // RFC 6455 section 1.3 example.
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        let digest = sha1(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn frame_parsing_masked_and_lengths() {
        // Masked text "Hi" with mask 01 02 03 04.
        let frame = [0x81, 0x82, 1, 2, 3, 4, b'H' ^ 1, b'i' ^ 2];
        let (parsed, consumed) = parse_frame(&frame).unwrap().unwrap();
        assert_eq!(parsed, Frame::Text("Hi".to_string()));
        assert_eq!(consumed, frame.len());
        // Incomplete frame needs more bytes.
        assert!(parse_frame(&frame[..5]).unwrap().is_none());
        // 126-length form.
        let mut frame = vec![0x81, 126, 0, 3];
        frame.extend_from_slice(b"abc");
        let (parsed, _) = parse_frame(&frame).unwrap().unwrap();
        assert_eq!(parsed, Frame::Text("abc".to_string()));
        // Ping / close.
        assert_eq!(
            parse_frame(&[0x89, 0x00]).unwrap().unwrap().0,
            Frame::Ping(vec![])
        );
        assert_eq!(
            parse_frame(&[0x88, 0x00]).unwrap().unwrap().0,
            Frame::Close
        );
    }

    #[test]
    fn local_value_encoding() {
        let encoded = encode_local_value(&json!({
            "type": "array",
            "value": [
                {"type": "string", "value": "x"},
                {"type": "node", "sharedId": "el-1"},
            ],
        }))
        .unwrap();
        assert_eq!(
            encoded["__bidi"]["value"][1]["__node"][rapidon_engine::ELEMENT_KEY],
            json!("el-1")
        );
        // Channel without value.channel is invalid; with one it
        // encodes for the reviver (round 7).
        assert!(encode_local_value(&json!({"type": "channel"})).is_err());
        let channel = encode_local_value(&json!({
            "type": "channel",
            "value": {"channel": "c1"},
        }))
        .unwrap();
        assert_eq!(
            channel["__bidi"]["value"]["channel"],
            json!("c1")
        );
        assert!(encode_local_value(&json!({"type": "nope"})).is_err());
    }

    #[test]
    fn png_roundtrip_crop_resize() {
        // 4x2 RGBA with distinct pixels.
        let mut rgba = Vec::new();
        for i in 0..8u8 {
            rgba.extend_from_slice(&[i * 10, i * 20, i * 30, 255]);
        }
        let image = PngImage {
            width: 4,
            height: 2,
            rgba,
        };
        let decoded = decode_png(&encode_png(&image)).unwrap();
        assert_eq!((decoded.width, decoded.height), (4, 2));
        assert_eq!(decoded.rgba, image.rgba);
        let cropped = crop_image(&decoded, 1.0, 0.0, 2.0, 1.0).unwrap();
        assert_eq!((cropped.width, cropped.height), (2, 1));
        assert_eq!(&cropped.rgba[..4], &[10, 20, 30, 255]);
        // No overlap is an explicit error, not a full frame.
        assert!(crop_image(&decoded, 100.0, 0.0, 2.0, 1.0).is_err());
        let resized = resize_image(&decoded, 2, 1);
        assert_eq!((resized.width, resized.height), (2, 1));
        assert_eq!(&resized.rgba[..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn actions_conversion() {
        let payload = convert_actions(&[json!({
            "type": "pointer", "id": "mouse",
            "parameters": {"pointerType": "mouse"},
            "actions": [
                {"type": "pointerMove", "x": 1, "y": 2,
                 "origin": {"type": "element",
                            "element": {"sharedId": "el-9"}}},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerUp", "button": 0},
            ],
        })])
        .unwrap();
        assert_eq!(
            payload["actions"][0]["actions"][0]["origin"]
                [rapidon_engine::ELEMENT_KEY],
            json!("el-9")
        );
    }
}

// Round 5f: shared WebSocket framing for the CDP endpoint.
pub(crate) enum FramePub {
    Text(String),
    Ping(Vec<u8>),
    Pong,
    Close,
}

pub(crate) fn parse_frame_pub(
    buffer: &[u8],
) -> Result<Option<(FramePub, usize)>, String> {
    Ok(parse_frame(buffer)?.map(|(frame, consumed)| {
        let frame = match frame {
            Frame::Text(text) => FramePub::Text(text),
            Frame::Ping(payload) => FramePub::Ping(payload),
            Frame::Pong => FramePub::Pong,
            Frame::Close => FramePub::Close,
        };
        (frame, consumed)
    }))
}

pub(crate) fn write_frame_pub(
    stream: &mut TcpStream,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    write_frame(stream, opcode, payload)
}

pub(crate) fn write_json_pub(
    stream: &mut TcpStream,
    value: &Value,
) -> std::io::Result<()> {
    write_json(stream, value)
}

#[cfg(test)]
mod b1_b3_tests {
    use super::*;

    #[test]
    fn wd_error_names_map_from_message_prefix() {
        let cases = [
            ("no such paused request \"fetch-1\"", "no such request"),
            ("no such data collector \"c1\"", "no such network collector"),
            ("no such intercept \"i1\"", "no such intercept"),
            ("no such user context \"u1\"", "no such user context"),
            ("no such screencast \"s1\"", "no such screencast"),
            ("no such script \"p1\"", "no such script"),
        ];
        for (message, expected) in cases {
            let err: BiDiError = WdError {
                status: 400,
                error: "invalid argument",
                message: message.to_string(),
                data: None,
            }
            .into();
            assert_eq!(err.error, expected, "{message}");
        }
        let err: BiDiError = WdError {
            status: 400,
            error: "invalid argument",
            message: "something else".to_string(),
            data: None,
        }
        .into();
        assert_eq!(err.error, "invalid argument");
    }

    #[test]
    fn network_data_errors_remap() {
        for method in ["network.getData", "network.disownData"] {
            let err = remap_network_data_error(
                method,
                &json!({}),
                BiDiError::new(
                    "invalid argument",
                    "no collected response data for request \"x\"",
                ),
            );
            assert_eq!(err.error, "no such network data");
            let err = remap_network_data_error(
                method,
                &json!({"collector": "x"}),
                BiDiError::new(
                    "no such network collector",
                    "no such data collector \"x\"",
                ),
            );
            assert_eq!(err.error, "no such network collector");
        }
        let err = remap_network_data_error(
            "network.removeDataCollector",
            &json!({"collector": "x"}),
            BiDiError::new("no such network collector", "x"),
        );
        assert_eq!(err.error, "no such network collector");
    }

    #[test]
    fn input_origins() {
        let viewport = json!([{
            "type": "pointer", "id": "p",
            "actions": [{"type": "pointerMove", "x": 1, "y": 2,
                         "origin": "viewport"}]
        }]);
        assert!(convert_actions(viewport.as_array().unwrap()).is_ok());
        let pointer = json!([{
            "type": "pointer", "id": "p",
            "actions": [{"type": "pointerMove", "x": 1, "y": 2,
                         "origin": "pointer"}]
        }]);
        assert!(convert_actions(pointer.as_array().unwrap()).is_ok());
        let wheel_pointer = json!([{
            "type": "wheel", "id": "w",
            "actions": [{"type": "scroll", "x": 0, "y": 0,
                         "deltaX": 0, "deltaY": 1,
                         "origin": "pointer"}]
        }]);
        assert!(convert_actions(wheel_pointer.as_array().unwrap()).is_err());
        let bad = json!([{
            "type": "pointer", "id": "p",
            "actions": [{"type": "pointerMove", "x": 1, "y": 2,
                         "origin": {}}]
        }]);
        assert!(convert_actions(bad.as_array().unwrap()).is_err());
    }

    #[test]
    fn key_grapheme_clusters() {
        let key = |value: &str| {
            json!([{
                "type": "key", "id": "k",
                "actions": [{"type": "keyDown", "value": value}]
            }])
        };
        for good in [
            "\u{0ba8}\u{0bbf}",
            "\u{1100}\u{1161}\u{11a8}",
            "\u{2764}\u{fe0f}",
            "\u{0e01}\u{0e33}",
            "\u{1f937}\u{1f3fd}\u{200d}\u{2640}\u{fe0f}",
            "a",
        ] {
            assert!(convert_actions(key(good).as_array().unwrap()).is_ok(), "{good:?}");
        }
        for bad in ["fa", "\u{1f600}a", "a\u{1f600}", "\u{1f600}\u{1f600}"] {
            assert!(convert_actions(key(bad).as_array().unwrap()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn date_time_string_validation() {
        for good in [
            "2024-01-01T00:00:00.000Z",
            "+275760-09-13T00:00:00.001Z",
            "-271821-04-19T23:59:59.999Z",
            "2024-02-29",
            "2024-01-01T24:00",
            "2024-01-01T00:00:00+01:00",
            "2024-01-01T00:00:00-01:00",
        ] {
            assert!(valid_date_time_string(good), "{good}");
        }
        for bad in [
            "January 1, 2024",
            "2024-13-01",
            "2024-01-32",
            "2024-02-30",
            "2024-01-01T25:00",
            "2024-01-01T00:60",
            "2024-01-01T00:00:60",
            "2024-01-01T00:00:00+25:00",
            "2024-01-01T00:00:00+24:00",
            "-000000-01-01",
            "2024-01-01T24:30",
        ] {
            assert!(!valid_date_time_string(bad), "{bad}");
        }
    }

    #[test]
    fn navigate_url_validation() {
        for good in [
            "other.html",
            "http://localhost:8080/x",
            "https://localhost:0",
            "thisprotocoldoesnotexist://",
            "data:text/html,hi",
            "about:blank",
        ] {
            assert!(validate_navigate_url(good).is_ok(), "{good}");
        }
        for bad in [
            "/foo",
            "1foo://",
            "http://foo bar",
            "http://localhost:-1",
            "http://:80",
            "http://#foo",
            "",
        ] {
            assert!(validate_navigate_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cookie_expiry_shapes() {
        let network = json!({
            "name": "a", "value": {"type": "string", "value": "b"},
            "expiry": 42
        });
        assert!(validate_cookie_object(&network, true).is_err());
        let network_ok = json!({
            "name": "a", "value": {"type": "string", "value": "b"},
            "expiry": "Wed, 21 Oct 2015 07:28:00 GMT"
        });
        assert!(validate_cookie_object(&network_ok, true).is_ok());
        let storage = json!({
            "name": "a", "value": {"type": "string", "value": "b"},
            "domain": "example.com", "expiry": "soon"
        });
        assert!(validate_cookie_object(&storage, false).is_err());
    }

    #[test]
    fn local_value_handle_and_shared_id_types() {
        assert!(validate_local_value(&json!({"handle": "h1"})).is_ok());
        assert!(validate_local_value(&json!({"handle": 42})).is_err());
        assert!(validate_local_value(&json!({"sharedId": "s1"})).is_ok());
        assert!(validate_local_value(&json!({"sharedId": 42})).is_err());
        assert!(validate_local_value(&json!({"type": 42})).is_err());
    }

    #[test]
    fn unsubscribe_both_params_valid() {
        let params = json!({
            "events": ["browsingContext.load"],
            "subscriptions": ["sub-1"]
        });
        assert!(validate_params("session.unsubscribe", &params).is_ok());
        assert!(validate_params("session.unsubscribe", &json!({})).is_err());
    }
}
