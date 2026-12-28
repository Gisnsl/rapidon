//! Proxy tunnelling and health checks (spec §5).
//!
//! HTTP(S) requests tunnel through reqwest's own proxy support; this
//! module implements the same CONNECT / SOCKS5 handshakes for the raw
//! stream paths (WebSocket client) and for
//! [`ProxyConfig::health_check`], which proves a proxy actually works
//! — TCP connect, protocol greeting/auth, and optionally a full
//! tunnel to a target — instead of assuming it from configuration.
//!
//! The no-silent-fallback rule holds everywhere here: if a proxy is
//! configured and any step fails, the operation fails. Nothing in
//! this module ever dials the target directly as a substitute.

use std::io::Cursor;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::Engine as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

use crate::client::ProxyConfig;
use crate::dns::CachingDnsResolver;
use crate::error::{NetworkError, Result};

/// A connected byte stream: plain TCP, TLS, or either through a proxy
/// tunnel, with any bytes read past a handshake header preserved.
pub(crate) trait IoStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> IoStream for T {}
pub(crate) type BoxedStream = Pin<Box<dyn IoStream>>;

/// Stream that replays `prefix` bytes (read past the CONNECT response
/// headers) before reading from the inner stream.
struct PrefixedStream {
    prefix: Cursor<Vec<u8>>,
    inner: BoxedStream,
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.prefix.position() < self.prefix.get_ref().len() as u64 {
            let start = self.prefix.position() as usize;
            let available = &self.prefix.get_ref()[start..];
            let n = available.len().min(buf.remaining());
            buf.put_slice(&available[..n]);
            self.prefix.set_position((start + n) as u64);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedProxy {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl ParsedProxy {
    pub fn parse(proxy: &ProxyConfig) -> Result<Self> {
        let url = crate::Url::parse(proxy.url())
            .map_err(|e| NetworkError::InvalidProxy(e.to_string()))?;
        let host = url
            .host_str()
            .ok_or_else(|| NetworkError::InvalidProxy("proxy URL has no host".into()))?
            .to_string();
        let port = url.port().unwrap_or(match url.scheme() {
            "socks5" | "socks5h" => 1080,
            "https" => 443,
            _ => 80,
        });
        let username = if url.username().is_empty() {
            None
        } else {
            Some(percent_decode(url.username()))
        };
        let password = url.password().map(percent_decode);
        Ok(Self {
            scheme: url.scheme().to_string(),
            host,
            port,
            username,
            password,
        })
    }

    fn authority(&self) -> String {
        authority(&self.host, self.port)
    }

    fn basic_auth(&self) -> Option<String> {
        self.username.as_ref().map(|user| {
            let pass = self.password.as_deref().unwrap_or("");
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        })
    }
}

pub(crate) fn authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Dial `host:port` directly (DNS through `dns` cache when given).
/// Tries each resolved address in order.
pub(crate) async fn connect_tcp(
    host: &str,
    port: u16,
    dns: Option<&CachingDnsResolver>,
    timeout: Duration,
) -> Result<TcpStream> {
    let addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else if let Some(cache) = dns {
        cache
            .resolve_host(host)
            .await
            .map_err(NetworkError::Dns)?
            .into_iter()
            .map(|mut a| {
                a.set_port(port);
                a
            })
            .collect()
    } else {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| NetworkError::Dns(format!("DNS lookup for {host:?} failed: {e}")))?
            .collect()
    };
    if addrs.is_empty() {
        return Err(NetworkError::Dns(format!(
            "DNS lookup for {host:?} returned no addresses"
        )));
    }
    let mut last_err = None;
    for addr in addrs {
        match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(e)) => last_err = Some(e.to_string()),
            Err(_) => last_err = Some(format!("connect to {addr} timed out")),
        }
    }
    Err(NetworkError::Proxy(format!(
        "TCP connect to {} failed: {}",
        authority(host, port),
        last_err.unwrap_or_else(|| "no addresses".into())
    )))
}

/// Establish a tunnel through `proxy` to `target_host:target_port`.
/// On any failure this errors — it never falls back to a direct dial.
pub(crate) async fn tunnel_via_proxy(
    proxy: &ProxyConfig,
    target_host: &str,
    target_port: u16,
    dns: Option<&CachingDnsResolver>,
    extra_roots_pem: &[Vec<u8>],
    timeout: Duration,
) -> Result<BoxedStream> {
    let parsed = ParsedProxy::parse(proxy)?;
    let fut = async {
        match parsed.scheme.as_str() {
            "http" => {
                let stream = connect_tcp(&parsed.host, parsed.port, dns, timeout).await?;
                http_connect(Box::pin(stream), &parsed, target_host, target_port).await
            }
            "https" => {
                let stream = connect_tcp(&parsed.host, parsed.port, dns, timeout).await?;
                let tls = crate::tls::connect(stream, &parsed.host, extra_roots_pem, &[]).await?;
                http_connect(Box::pin(tls), &parsed, target_host, target_port).await
            }
            "socks5" | "socks5h" => {
                let stream = connect_tcp(&parsed.host, parsed.port, dns, timeout).await?;
                socks5_connect(stream, &parsed, target_host, target_port, dns).await
            }
            other => Err(NetworkError::InvalidProxy(format!(
                "unsupported proxy scheme {other:?}"
            ))),
        }
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| {
            NetworkError::Proxy(format!(
                "proxy {} tunnel to {} timed out after {timeout:?}",
                parsed.authority(),
                authority(target_host, target_port)
            ))
        })?
}

async fn http_connect(
    mut stream: BoxedStream,
    proxy: &ParsedProxy,
    target_host: &str,
    target_port: u16,
) -> Result<BoxedStream> {
    let target = authority(target_host, target_port);
    let mut request = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some(auth) = proxy.basic_auth() {
        request.push_str(&format!("Proxy-Authorization: Basic {auth}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| NetworkError::Proxy(format!("sending CONNECT to proxy failed: {e}")))?;
    stream.flush().await.ok();

    let (status, leftover) = read_http_response_head(&mut stream).await?;
    if status != 200 {
        let hint = if status == 407 {
            " (proxy authentication required/rejected)"
        } else {
            ""
        };
        return Err(NetworkError::Proxy(format!(
            "proxy CONNECT to {target} refused with HTTP {status}{hint}"
        )));
    }
    if leftover.is_empty() {
        Ok(stream)
    } else {
        Ok(Box::pin(PrefixedStream {
            prefix: Cursor::new(leftover),
            inner: stream,
        }))
    }
}

/// Read an HTTP response head; returns (status, bytes past the head).
pub(crate) async fn read_http_response_head(
    stream: &mut BoxedStream,
) -> Result<(u16, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let status = parse_status_line(&head)?;
            return Ok((status, buf[pos + 4..].to_vec()));
        }
        if buf.len() > 64 * 1024 {
            return Err(NetworkError::Proxy(
                "proxy response head exceeds 64 KiB".into(),
            ));
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| NetworkError::Proxy(format!("reading proxy response failed: {e}")))?;
        if n == 0 {
            return Err(NetworkError::Proxy(
                "proxy closed the connection during CONNECT".into(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn parse_status_line(head: &str) -> Result<u16> {
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(NetworkError::Proxy(format!(
            "proxy sent a non-HTTP response: {line:?}"
        )));
    }
    parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| NetworkError::Proxy(format!("proxy sent a bad status line: {line:?}")))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn socks5_connect(
    mut stream: TcpStream,
    proxy: &ParsedProxy,
    target_host: &str,
    target_port: u16,
    dns: Option<&CachingDnsResolver>,
) -> Result<BoxedStream> {
    let has_auth = proxy.username.is_some();
    // Greeting: VER=5, methods [no-auth] or [no-auth, user/pass].
    let greeting: &[u8] = if has_auth {
        &[5, 2, 0x00, 0x02]
    } else {
        &[5, 1, 0x00]
    };
    stream
        .write_all(greeting)
        .await
        .map_err(|e| NetworkError::Proxy(format!("SOCKS5 greeting failed: {e}")))?;
    let mut reply = [0u8; 2];
    stream
        .read_exact(&mut reply)
        .await
        .map_err(|e| NetworkError::Proxy(format!("SOCKS5 greeting reply failed: {e}")))?;
    if reply[0] != 5 {
        return Err(NetworkError::Proxy(format!(
            "SOCKS5 proxy replied with version {}",
            reply[0]
        )));
    }
    match reply[1] {
        0x00 => {}
        0x02 => {
            let user = proxy.username.as_deref().unwrap_or("");
            let pass = proxy.password.as_deref().unwrap_or("");
            if user.len() > 255 || pass.len() > 255 {
                return Err(NetworkError::InvalidProxy(
                    "SOCKS5 credentials exceed 255 bytes".into(),
                ));
            }
            let mut auth = vec![1u8, user.len() as u8];
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            stream
                .write_all(&auth)
                .await
                .map_err(|e| NetworkError::Proxy(format!("SOCKS5 auth failed: {e}")))?;
            let mut auth_reply = [0u8; 2];
            stream.read_exact(&mut auth_reply).await.map_err(|e| {
                NetworkError::Proxy(format!("SOCKS5 auth reply failed: {e}"))
            })?;
            if auth_reply[1] != 0 {
                return Err(NetworkError::Proxy(
                    "SOCKS5 proxy rejected the credentials".into(),
                ));
            }
        }
        0xFF => {
            return Err(NetworkError::Proxy(
                "SOCKS5 proxy accepted none of the offered auth methods".into(),
            ))
        }
        other => {
            return Err(NetworkError::Proxy(format!(
                "SOCKS5 proxy chose unknown auth method {other:#04x}"
            )))
        }
    }

    // CONNECT request. socks5h sends the domain (remote DNS);
    // socks5 resolves locally (through the DNS cache when present).
    let mut request = vec![5u8, 1, 0];
    if proxy.scheme == "socks5h" && target_host.parse::<std::net::IpAddr>().is_err() {
        if target_host.len() > 255 {
            return Err(NetworkError::Proxy("target hostname exceeds 255 bytes".into()));
        }
        request.push(3);
        request.push(target_host.len() as u8);
        request.extend_from_slice(target_host.as_bytes());
    } else {
        let ip = if let Ok(ip) = target_host.parse::<std::net::IpAddr>() {
            ip
        } else if let Some(cache) = dns {
            cache
                .resolve_host(target_host)
                .await
                .map_err(NetworkError::Dns)?
                .first()
                .map(|a| a.ip())
                .ok_or_else(|| NetworkError::Dns(format!("no address for {target_host:?}")))?
        } else {
            tokio::net::lookup_host((target_host, target_port))
                .await
                .map_err(|e| NetworkError::Dns(format!("DNS lookup failed: {e}")))?
                .next()
                .map(|a| a.ip())
                .ok_or_else(|| NetworkError::Dns(format!("no address for {target_host:?}")))?
        };
        match ip {
            std::net::IpAddr::V4(v4) => {
                request.push(1);
                request.extend_from_slice(&v4.octets());
            }
            std::net::IpAddr::V6(v6) => {
                request.push(4);
                request.extend_from_slice(&v6.octets());
            }
        }
    }
    request.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&request)
        .await
        .map_err(|e| NetworkError::Proxy(format!("SOCKS5 CONNECT failed: {e}")))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| NetworkError::Proxy(format!("SOCKS5 CONNECT reply failed: {e}")))?;
    if head[0] != 5 {
        return Err(NetworkError::Proxy(format!(
            "SOCKS5 proxy replied with version {}",
            head[0]
        )));
    }
    if head[1] != 0 {
        return Err(NetworkError::Proxy(format!(
            "SOCKS5 CONNECT to {} refused: {}",
            authority(target_host, target_port),
            socks_reply_name(head[1])
        )));
    }
    // Consume the bound address.
    match head[3] {
        1 => {
            let mut buf = [0u8; 4 + 2];
            stream.read_exact(&mut buf).await.map_err(socks_read_err)?;
        }
        3 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.map_err(socks_read_err)?;
            let mut buf = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut buf).await.map_err(socks_read_err)?;
        }
        4 => {
            let mut buf = [0u8; 16 + 2];
            stream.read_exact(&mut buf).await.map_err(socks_read_err)?;
        }
        other => {
            return Err(NetworkError::Proxy(format!(
                "SOCKS5 proxy sent unknown address type {other}"
            )))
        }
    }
    Ok(Box::pin(stream))
}

fn socks_read_err(e: std::io::Error) -> NetworkError {
    NetworkError::Proxy(format!("SOCKS5 CONNECT reply truncated: {e}"))
}

fn socks_reply_name(code: u8) -> &'static str {
    match code {
        1 => "general SOCKS server failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown reply code",
    }
}

// ---------------------------------------------------------------------
// Health checks
// ---------------------------------------------------------------------

/// How far a proxy health check got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyHealthStage {
    /// TCP connect to the proxy itself failed.
    TcpConnect,
    /// Connected, but the proxy protocol greeting/probe failed
    /// (including rejected credentials).
    Protocol,
    /// Protocol OK, but tunnelling to the requested target failed.
    Tunnel,
    /// Everything asked for succeeded.
    Complete,
}

/// Result of [`ProxyConfig::health_check`]. `healthy` is true only
/// when every stage that was asked for actually succeeded on the
/// wire; `detail` says what happened in plain language.
#[derive(Debug, Clone)]
pub struct ProxyHealth {
    pub healthy: bool,
    /// Wall time of the whole check.
    pub latency: Duration,
    pub stage: ProxyHealthStage,
    pub detail: String,
    /// HTTP status when the proxy answered with one (CONNECT result
    /// or probe response), `None` for SOCKS5/transport failures.
    pub status_code: Option<u16>,
}

impl ProxyConfig {
    /// Check this proxy on the wire.
    ///
    /// With `target = Some("host:port")` the check opens a real
    /// tunnel to that target (HTTP CONNECT or SOCKS5 CONNECT, with
    /// credentials when configured) and is healthy only if the
    /// tunnel is established. With `target = None` it performs a
    /// protocol probe only: SOCKS5 greeting+auth, or an HTTP proxy
    /// request expecting an HTTP response from the proxy itself.
    /// The tunnel/probe connection is closed immediately; no target
    /// traffic is sent beyond the handshake.
    pub async fn health_check(&self, target: Option<&str>, timeout: Duration) -> ProxyHealth {
        check_proxy_health(self, target, timeout).await
    }
}

/// Free-function form of [`ProxyConfig::health_check`].
pub async fn check_proxy_health(
    proxy: &ProxyConfig,
    target: Option<&str>,
    timeout: Duration,
) -> ProxyHealth {
    let started = Instant::now();
    let parsed = match ParsedProxy::parse(proxy) {
        Ok(p) => p,
        Err(e) => {
            return ProxyHealth {
                healthy: false,
                latency: started.elapsed(),
                stage: ProxyHealthStage::Protocol,
                detail: e.to_string(),
                status_code: None,
            }
        }
    };

    if let Some(target) = target {
        let (host, port) = match parse_target(target) {
            Ok(v) => v,
            Err(e) => {
                return ProxyHealth {
                    healthy: false,
                    latency: started.elapsed(),
                    stage: ProxyHealthStage::Tunnel,
                    detail: e,
                    status_code: None,
                }
            }
        };
        return match tunnel_via_proxy(proxy, &host, port, None, &[], timeout).await {
            Ok(_stream) => ProxyHealth {
                healthy: true,
                latency: started.elapsed(),
                stage: ProxyHealthStage::Complete,
                detail: format!(
                    "tunnel through {} to {} established",
                    parsed.authority(),
                    authority(&host, port)
                ),
                status_code: if parsed.scheme.starts_with("http") {
                    Some(200)
                } else {
                    None
                },
            },
            Err(e) => {
                let detail = e.to_string();
                // A connect failure to the proxy itself vs a refusal
                // further along: tunnel errors that mention the
                // proxy address at TCP level are stage TcpConnect.
                let stage = if detail.contains("TCP connect to") {
                    ProxyHealthStage::TcpConnect
                } else {
                    ProxyHealthStage::Tunnel
                };
                ProxyHealth {
                    healthy: false,
                    latency: started.elapsed(),
                    stage,
                    status_code: extract_http_status(&detail),
                    detail,
                }
            }
        };
    }

    // Probe only.
    let probe = async {
        let stream = connect_tcp(&parsed.host, parsed.port, None, timeout).await?;
        match parsed.scheme.as_str() {
            "socks5" | "socks5h" => {
                // Greeting + auth, then close without CONNECT.
                let mut stream = stream;
                let has_auth = parsed.username.is_some();
                let greeting: &[u8] = if has_auth {
                    &[5, 2, 0x00, 0x02]
                } else {
                    &[5, 1, 0x00]
                };
                stream.write_all(greeting).await.map_err(|e| {
                    NetworkError::Proxy(format!("SOCKS5 greeting failed: {e}"))
                })?;
                let mut reply = [0u8; 2];
                stream.read_exact(&mut reply).await.map_err(|e| {
                    NetworkError::Proxy(format!("SOCKS5 greeting reply failed: {e}"))
                })?;
                if reply[0] != 5 || reply[1] == 0xFF {
                    return Err(NetworkError::Proxy(format!(
                        "SOCKS5 proxy rejected the greeting (version {}, method {:#04x})",
                        reply[0], reply[1]
                    )));
                }
                if reply[1] == 0x02 {
                    let user = parsed.username.as_deref().unwrap_or("");
                    let pass = parsed.password.as_deref().unwrap_or("");
                    let mut auth = vec![1u8, user.len() as u8];
                    auth.extend_from_slice(user.as_bytes());
                    auth.push(pass.len() as u8);
                    auth.extend_from_slice(pass.as_bytes());
                    stream.write_all(&auth).await.map_err(|e| {
                        NetworkError::Proxy(format!("SOCKS5 auth failed: {e}"))
                    })?;
                    let mut auth_reply = [0u8; 2];
                    stream.read_exact(&mut auth_reply).await.map_err(|e| {
                        NetworkError::Proxy(format!("SOCKS5 auth reply failed: {e}"))
                    })?;
                    if auth_reply[1] != 0 {
                        return Err(NetworkError::Proxy(
                            "SOCKS5 proxy rejected the credentials".into(),
                        ));
                    }
                }
                Ok::<Option<u16>, NetworkError>(None)
            }
            "http" | "https" => {
                let mut stream: BoxedStream = if parsed.scheme == "https" {
                    let tls = crate::tls::connect(stream, &parsed.host, &[], &[]).await?;
                    Box::pin(tls)
                } else {
                    Box::pin(stream)
                };
                // Absolute-form request for a loopback URL: a real
                // HTTP proxy answers (even 403/407/502 proves it is
                // speaking proxy HTTP); we never follow it anywhere.
                let mut request = String::from(
                    "GET http://127.0.0.1/ HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n",
                );
                if let Some(auth) = parsed.basic_auth() {
                    request.push_str(&format!("Proxy-Authorization: Basic {auth}\r\n"));
                }
                request.push_str("\r\n");
                stream.write_all(request.as_bytes()).await.map_err(|e| {
                    NetworkError::Proxy(format!("HTTP proxy probe failed: {e}"))
                })?;
                let (status, _) = read_http_response_head(&mut stream).await?;
                if status == 407 {
                    return Err(NetworkError::Proxy(
                        "HTTP proxy rejected the credentials (407)".into(),
                    ));
                }
                Ok(Some(status))
            }
            other => Err(NetworkError::InvalidProxy(format!(
                "unsupported proxy scheme {other:?}"
            ))),
        }
    };
    match tokio::time::timeout(timeout, probe).await {
        Ok(Ok(status_code)) => ProxyHealth {
            healthy: true,
            latency: started.elapsed(),
            stage: ProxyHealthStage::Complete,
            detail: format!("{} proxy probe succeeded", parsed.scheme),
            status_code,
        },
        Ok(Err(e)) => {
            let detail = e.to_string();
            let stage = if detail.contains("TCP connect to") {
                ProxyHealthStage::TcpConnect
            } else {
                ProxyHealthStage::Protocol
            };
            ProxyHealth {
                healthy: false,
                latency: started.elapsed(),
                stage,
                status_code: extract_http_status(&detail),
                detail,
            }
        }
        Err(_) => ProxyHealth {
            healthy: false,
            latency: started.elapsed(),
            stage: ProxyHealthStage::Protocol,
            detail: format!("proxy probe timed out after {timeout:?}"),
            status_code: None,
        },
    }
}

fn parse_target(target: &str) -> std::result::Result<(String, u16), String> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, rest) = rest
            .split_once(']')
            .ok_or_else(|| format!("invalid target {target:?}"))?;
        let port = rest
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .ok_or_else(|| format!("invalid target {target:?}: expected [host]:port"))?;
        return Ok((host.to_string(), port));
    }
    let (host, port) = target
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid target {target:?}: expected host:port"))?;
    if host.is_empty() {
        return Err(format!("invalid target {target:?}: empty host"));
    }
    let port = port
        .parse::<u16>()
        .map_err(|_| format!("invalid target {target:?}: bad port"))?;
    Ok((host.to_string(), port))
}

fn extract_http_status(detail: &str) -> Option<u16> {
    // Our own error strings carry "... HTTP 407 ..." / "(407)".
    for marker in ["HTTP ", "(", " "] {
        if let Some(pos) = detail.find(marker) {
            let rest = &detail[pos + marker.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.len() == 3 {
                if let Ok(code) = digits.parse::<u16>() {
                    if (100..600).contains(&code) {
                        return Some(code);
                    }
                }
            }
        }
    }
    None
}

