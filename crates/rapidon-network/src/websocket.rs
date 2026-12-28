//! WebSocket client (RFC 6455) over direct TCP, TLS (`wss://`), an
//! HTTP CONNECT proxy, or a SOCKS5/SOCKS5H proxy (spec §5 "Proxy
//! applies to WebSockets", §2 WebSocket support at the network
//! layer).
//!
//! Implemented directly on the byte stream — handshake validation
//! (`Sec-WebSocket-Accept` checked), client masking, fragmentation
//! reassembly, ping/pong, close handshake, message-size bound — so
//! the proxy path is the same tunnel code the health checks use and
//! there is never a silent direct fallback when a proxy is set: if
//! the tunnel fails, `connect` fails and the origin is never dialled.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use bytes::Bytes;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::cancel::CancellationToken;
use crate::client::ProxyConfig;
use crate::dns::CachingDnsResolver;
use crate::error::{NetworkError, Result};
use crate::proxy::{authority, connect_tcp, tunnel_via_proxy, BoxedStream};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Bytes),
    /// A ping was received; a pong with the same payload has already
    /// been sent automatically.
    Ping(Bytes),
    Pong(Bytes),
    Close {
        code: Option<u16>,
        reason: String,
    },
}

#[derive(Clone, Default)]
pub struct WsConnectOptions {
    /// Tunnel through this proxy (HTTP CONNECT / SOCKS5). `None` =
    /// direct. A configured proxy that fails is an error, never a
    /// direct-connection fallback.
    pub proxy: Option<ProxyConfig>,
    /// Extra handshake headers (e.g. `Authorization`, `Origin`).
    /// Reserved WebSocket headers are rejected.
    pub headers: Vec<(String, String)>,
    /// Offered subprotocols (`Sec-WebSocket-Protocol`).
    pub subprotocols: Vec<String>,
    /// Whole connect+handshake budget. Default: 30s.
    pub connect_timeout: Option<Duration>,
    /// Per-`recv` budget. On expiry the connection is closed (a
    /// half-read frame cannot be resumed) and an error returned.
    pub read_timeout: Option<Duration>,
    /// Largest reassembled message accepted. Default: 16 MiB.
    pub max_message_size: Option<usize>,
    /// Extra TLS roots (PEM) for `wss://` / HTTPS proxies, e.g. a
    /// private CA. Verification is never disabled.
    pub root_certificates_pem: Vec<Vec<u8>>,
    /// DNS cache used for the target/proxy host lookups.
    pub dns: Option<std::sync::Arc<CachingDnsResolver>>,
    /// Cancels the connect handshake and later `recv` calls.
    pub cancel_token: Option<CancellationToken>,
}

impl WsConnectOptions {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn proxy(mut self, proxy: ProxyConfig) -> Self {
        self.proxy = Some(proxy);
        self
    }
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// A connected WebSocket. Not `Sync`: one task owns the conversation
/// (split send/recv halves are deliberately not offered; use a task
/// per direction with channels if needed).
pub struct WebSocketConnection {
    stream: BoxedStream,
    pending: Vec<u8>,
    max_message_size: usize,
    read_timeout: Option<Duration>,
    cancel_token: Option<CancellationToken>,
    closed: bool,
    close_sent: bool,
    subprotocol: Option<String>,
    url: String,
}

impl std::fmt::Debug for WebSocketConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocketConnection")
            .field("url", &self.url)
            .field("closed", &self.closed)
            .field("subprotocol", &self.subprotocol)
            .finish_non_exhaustive()
    }
}

impl WebSocketConnection {
    /// Connect to a `ws://` or `wss://` URL.
    pub async fn connect(url: &str, options: WsConnectOptions) -> Result<Self> {
        let timeout = options.connect_timeout.unwrap_or(Duration::from_secs(30));
        let cancel = options.cancel_token.clone();
        let fut = tokio::time::timeout(timeout, Self::connect_inner(url, options));
        let result = match cancel {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(NetworkError::Cancelled),
                    result = fut => result,
                }
            }
            None => fut.await,
        };
        result.map_err(|_| {
            NetworkError::WebSocket(format!(
                "WebSocket connect to {url} timed out after {timeout:?}"
            ))
        })?
    }

    async fn connect_inner(url: &str, options: WsConnectOptions) -> Result<Self> {
        let parsed = crate::Url::parse(url)
            .map_err(|e| NetworkError::InvalidUrl(format!("{url:?}: {e}")))?;
        let secure = match parsed.scheme() {
            "ws" => false,
            "wss" => true,
            other => {
                return Err(NetworkError::InvalidUrl(format!(
                    "WebSocket URL scheme must be ws or wss, got {other:?}"
                )))
            }
        };
        let host = parsed
            .host_str()
            .ok_or_else(|| NetworkError::InvalidUrl(format!("{url:?} has no host")))?
            .to_string();
        let port = parsed.port().unwrap_or(if secure { 443 } else { 80 });
        let mut path = if parsed.path().is_empty() {
            "/".to_string()
        } else {
            parsed.path().to_string()
        };
        if let Some(query) = parsed.query() {
            path.push('?');
            path.push_str(query);
        }
        for (name, _) in &options.headers {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host"
                    | "upgrade"
                    | "connection"
                    | "sec-websocket-key"
                    | "sec-websocket-version"
                    | "sec-websocket-protocol"
                    | "sec-websocket-extensions"
            ) {
                return Err(NetworkError::InvalidHeader {
                    name: name.clone(),
                    reason: "reserved WebSocket handshake header".into(),
                });
            }
        }

        if let Some(token) = &options.cancel_token {
            if token.is_cancelled() {
                return Err(NetworkError::Cancelled);
            }
        }

        let connect_timeout = options.connect_timeout.unwrap_or(Duration::from_secs(30));
        let dns = options.dns.as_deref();
        // Transport: proxy tunnel or direct — never both, never a
        // fallback from one to the other.
        let mut stream: BoxedStream = match &options.proxy {
            Some(proxy) => {
                tunnel_via_proxy(
                    proxy,
                    &host,
                    port,
                    dns,
                    &options.root_certificates_pem,
                    connect_timeout,
                )
                .await?
            }
            None => Box::pin(connect_tcp(&host, port, dns, connect_timeout).await?),
        };
        if secure {
            let tls = crate::tls::connect(
                stream,
                &host,
                &options.root_certificates_pem,
                &[b"http/1.1"],
            )
            .await?;
            stream = Box::pin(tls);
        }

        // Opening handshake (RFC 6455 §4.1).
        let key = base64::engine::general_purpose::STANDARD.encode(random_bytes::<16>());
        let mut request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
            authority(&host, port)
        );
        if !options.subprotocols.is_empty() {
            request.push_str(&format!(
                "Sec-WebSocket-Protocol: {}\r\n",
                options.subprotocols.join(", ")
            ));
        }
        for (name, value) in &options.headers {
            if value.contains(['\r', '\n']) || name.contains(['\r', '\n', ':']) {
                return Err(NetworkError::InvalidHeader {
                    name: name.clone(),
                    reason: "header contains CR/LF".into(),
                });
            }
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| NetworkError::WebSocket(format!("sending handshake failed: {e}")))?;
        stream.flush().await.ok();

        let (status, headers, leftover) = read_handshake_response(&mut stream).await?;
        if status != 101 {
            return Err(NetworkError::WebSocket(format!(
                "WebSocket handshake refused: HTTP {status} (expected 101 Switching Protocols)"
            )));
        }
        let header = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        if !header("upgrade")
            .map(|v| v.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false)
        {
            return Err(NetworkError::WebSocket(
                "handshake response lacks 'Upgrade: websocket'".into(),
            ));
        }
        if !header("connection")
            .map(|v| {
                v.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
            })
            .unwrap_or(false)
        {
            return Err(NetworkError::WebSocket(
                "handshake response lacks 'Connection: Upgrade'".into(),
            ));
        }
        let expected_accept = accept_key(&key);
        match header("sec-websocket-accept") {
            Some(actual) if actual.trim() == expected_accept => {}
            Some(actual) => {
                return Err(NetworkError::WebSocket(format!(
                    "Sec-WebSocket-Accept mismatch: got {actual:?}, expected {expected_accept:?}"
                )))
            }
            None => {
                return Err(NetworkError::WebSocket(
                    "handshake response lacks Sec-WebSocket-Accept".into(),
                ))
            }
        }
        let subprotocol = header("sec-websocket-protocol").map(|s| s.trim().to_string());
        if let Some(chosen) = &subprotocol {
            if !options.subprotocols.iter().any(|p| p == chosen) {
                return Err(NetworkError::WebSocket(format!(
                    "server chose unoffered subprotocol {chosen:?}"
                )));
            }
        }

        Ok(Self {
            stream,
            pending: leftover,
            max_message_size: options.max_message_size.unwrap_or(16 * 1024 * 1024),
            read_timeout: options.read_timeout,
            cancel_token: options.cancel_token.clone(),
            closed: false,
            close_sent: false,
            subprotocol,
            url: url.to_string(),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Subprotocol the server selected, if any.
    pub fn subprotocol(&self) -> Option<&str> {
        self.subprotocol.as_deref()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub async fn send_text(&mut self, text: impl Into<String>) -> Result<()> {
        self.send_frame(0x1, text.into().as_bytes()).await
    }

    pub async fn send_binary(&mut self, data: impl Into<Bytes>) -> Result<()> {
        let data = data.into();
        self.send_frame(0x2, &data).await
    }

    pub async fn ping(&mut self, payload: &[u8]) -> Result<()> {
        if payload.len() > 125 {
            return Err(NetworkError::WebSocket(
                "ping payload exceeds 125 bytes".into(),
            ));
        }
        self.send_frame(0x9, payload).await
    }

    /// Send a close frame and shut the stream down. A close reply
    /// already in flight is not awaited; use `recv` first if the
    /// peer's close code matters.
    pub async fn close(&mut self) -> Result<()> {
        self.close_with(1000, "").await
    }

    pub async fn close_with(&mut self, code: u16, reason: &str) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let mut payload = code.to_be_bytes().to_vec();
        payload.extend_from_slice(reason.as_bytes());
        if payload.len() > 125 {
            payload.truncate(125);
        }
        let result = self.send_frame(0x8, &payload).await;
        self.close_sent = true;
        self.closed = true;
        let _ = self.stream.shutdown().await;
        result
    }

    /// Receive the next message. Fragmented messages are reassembled;
    /// pings are answered with pongs automatically and also returned.
    /// After a `Close` message the connection is closed and further
    /// calls error.
    pub async fn recv(&mut self) -> Result<WsMessage> {
        if self.closed {
            return Err(NetworkError::WebSocket(
                "WebSocket connection is closed".into(),
            ));
        }
        if let Some(token) = &self.cancel_token {
            if token.is_cancelled() {
                self.closed = true;
                return Err(NetworkError::Cancelled);
            }
        }
        let result = match self.read_timeout {
            Some(timeout) => match tokio::time::timeout(timeout, self.recv_inner()).await {
                Ok(r) => r,
                Err(_) => {
                    // A half-read frame cannot be resumed safely.
                    self.closed = true;
                    Err(NetworkError::WebSocket(format!(
                        "WebSocket recv timed out after {timeout:?}; connection closed"
                    )))
                }
            },
            None => self.recv_inner().await,
        };
        if let Some(token) = &self.cancel_token {
            if token.is_cancelled() && result.is_ok() {
                self.closed = true;
                return Err(NetworkError::Cancelled);
            }
        }
        result
    }

    async fn recv_inner(&mut self) -> Result<WsMessage> {
        // Fragmentation state for the message being reassembled.
        let mut fragment_opcode: Option<u8> = None;
        let mut fragment_data: Vec<u8> = Vec::new();
        loop {
            let frame = self.read_frame().await?;
            match frame.opcode {
                0x0 => {
                    // Continuation.
                    let opcode = fragment_opcode.ok_or_else(|| {
                        NetworkError::WebSocket(
                            "continuation frame without a fragmented message".into(),
                        )
                    })?;
                    fragment_data.extend_from_slice(&frame.payload);
                    if fragment_data.len() > self.max_message_size {
                        self.closed = true;
                        return Err(NetworkError::WebSocket(format!(
                            "WebSocket message exceeds {} byte limit",
                            self.max_message_size
                        )));
                    }
                    if frame.fin {
                        let data = std::mem::take(&mut fragment_data);
                        return self.message_from(opcode, data);
                    }
                }
                0x1 | 0x2 => {
                    if fragment_opcode.is_some() {
                        self.closed = true;
                        return Err(NetworkError::WebSocket(
                            "new data frame inside a fragmented message".into(),
                        ));
                    }
                    if frame.payload.len() > self.max_message_size {
                        self.closed = true;
                        return Err(NetworkError::WebSocket(format!(
                            "WebSocket message exceeds {} byte limit",
                            self.max_message_size
                        )));
                    }
                    if frame.fin {
                        return self.message_from(frame.opcode, frame.payload);
                    }
                    fragment_opcode = Some(frame.opcode);
                    fragment_data = frame.payload;
                }
                0x8 => {
                    // Close: echo once, then report.
                    let (code, reason) = if frame.payload.len() >= 2 {
                        (
                            Some(u16::from_be_bytes([frame.payload[0], frame.payload[1]])),
                            String::from_utf8_lossy(&frame.payload[2..]).into_owned(),
                        )
                    } else {
                        (None, String::new())
                    };
                    if !self.close_sent {
                        let _ = self.send_frame(0x8, &frame.payload).await;
                        self.close_sent = true;
                    }
                    self.closed = true;
                    let _ = self.stream.shutdown().await;
                    return Ok(WsMessage::Close { code, reason });
                }
                0x9 => {
                    let payload = frame.payload;
                    self.send_frame(0xA, &payload).await?;
                    return Ok(WsMessage::Ping(Bytes::from(payload)));
                }
                0xA => return Ok(WsMessage::Pong(Bytes::from(frame.payload))),
                other => {
                    self.closed = true;
                    return Err(NetworkError::WebSocket(format!(
                        "unknown WebSocket opcode {other:#x}"
                    )));
                }
            }
        }
    }

    fn message_from(&mut self, opcode: u8, data: Vec<u8>) -> Result<WsMessage> {
        match opcode {
            0x1 => String::from_utf8(data).map(WsMessage::Text).map_err(|e| {
                self.closed = true;
                NetworkError::WebSocket(format!("text message is not valid UTF-8: {e}"))
            }),
            _ => Ok(WsMessage::Binary(Bytes::from(data))),
        }
    }

    async fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        if self.closed && opcode != 0x8 {
            return Err(NetworkError::WebSocket(
                "WebSocket connection is closed".into(),
            ));
        }
        let mask = random_bytes::<4>();
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream
            .write_all(&frame)
            .await
            .map_err(|e| NetworkError::WebSocket(format!("sending frame failed: {e}")))?;
        self.stream
            .flush()
            .await
            .map_err(|e| NetworkError::WebSocket(format!("flushing frame failed: {e}")))?;
        Ok(())
    }

    async fn read_frame(&mut self) -> Result<Frame> {
        let head = self.read_exact_vec(2).await?;
        let fin = head[0] & 0x80 != 0;
        let rsv = head[0] & 0x70;
        let opcode = head[0] & 0x0F;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7F) as u64;
        if rsv != 0 {
            self.closed = true;
            return Err(NetworkError::WebSocket(format!(
                "server frame has RSV bits set ({rsv:#04x}); no extensions negotiated"
            )));
        }
        if masked {
            // RFC 6455 §5.1: a server MUST NOT mask its frames.
            self.closed = true;
            return Err(NetworkError::WebSocket(
                "server sent a masked frame (protocol violation)".into(),
            ));
        }
        if len == 126 {
            let ext = self.read_exact_vec(2).await?;
            len = u16::from_be_bytes([ext[0], ext[1]]) as u64;
        } else if len == 127 {
            let ext = self.read_exact_vec(8).await?;
            len = u64::from_be_bytes(ext.try_into().unwrap());
        }
        let is_control = opcode >= 0x8;
        if is_control && (!fin || len > 125) {
            self.closed = true;
            return Err(NetworkError::WebSocket(
                "fragmented or oversized control frame".into(),
            ));
        }
        if len > self.max_message_size as u64 && !is_control {
            self.closed = true;
            return Err(NetworkError::WebSocket(format!(
                "WebSocket frame of {len} bytes exceeds {} byte limit",
                self.max_message_size
            )));
        }
        let payload = self.read_exact_vec(len as usize).await?;
        Ok(Frame {
            fin,
            opcode,
            payload,
        })
    }

    async fn read_exact_vec(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.pending.len() < n {
            let mut chunk = vec![0u8; 8192];
            let read = self
                .stream
                .read(&mut chunk)
                .await
                .map_err(|e| NetworkError::WebSocket(format!("reading frame failed: {e}")))?;
            if read == 0 {
                self.closed = true;
                return Err(NetworkError::WebSocket(
                    "WebSocket connection closed by peer without a close frame".into(),
                ));
            }
            chunk.truncate(read);
            self.pending.extend_from_slice(&chunk);
        }
        Ok(self.pending.drain(..n).collect())
    }
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

/// `Sec-WebSocket-Accept` value for a client key (RFC 6455 §1.3).
pub(crate) fn accept_key(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(WS_GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

async fn read_handshake_response(
    stream: &mut BoxedStream,
) -> Result<(u16, Vec<(String, String)>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let leftover = buf[pos + 4..].to_vec();
            let mut lines = head.lines();
            let status_line = lines.next().unwrap_or("");
            let status = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or_else(|| {
                    NetworkError::WebSocket(format!(
                        "bad handshake status line: {status_line:?}"
                    ))
                })?;
            let headers = lines
                .filter_map(|line| {
                    line.split_once(':')
                        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                })
                .collect();
            return Ok((status, headers, leftover));
        }
        if buf.len() > 64 * 1024 {
            return Err(NetworkError::WebSocket(
                "handshake response head exceeds 64 KiB".into(),
            ));
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| NetworkError::WebSocket(format!("reading handshake failed: {e}")))?;
        if n == 0 {
            return Err(NetworkError::WebSocket(
                "peer closed the connection during the handshake".into(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Random bytes for handshake keys and frame masks: OS randomness
/// where available (`/dev/urandom`), xorshift fallback seeded from
/// time/pid/counter elsewhere. Masking keys only need unpredictability
/// against cache-poisoning intermediaries, not cryptographic secrecy,
/// but we take the real thing when it is there.
fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    #[cfg(unix)]
    {
        use std::io::Read as _;
        if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
            if file.read_exact(&mut out).is_ok() {
                return out;
            }
        }
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
        | 1;
    for byte in out.iter_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = (state >> 32) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_rfc6455_example() {
        // RFC 6455 §1.3 worked example.
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
