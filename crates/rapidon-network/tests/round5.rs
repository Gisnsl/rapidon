//! Round 5 (agent D) integration tests: multipart, cancellation,
//! DNS caching, TLS + session reuse, HTTPS CONNECT proxy, proxy
//! health checks, WebSocket client (direct / CONNECT / SOCKS5 /
//! wss), HTTP/3 feature gate. All servers are local; the TLS origin
//! uses the self-signed localhost fixture in `tests/fixtures/`
//! (SAN DNS:localhost, IP:127.0.0.1) and clients trust it explicitly
//! via `root_certificates_pem` — verification is never disabled.

mod common;

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::StreamExt;
use rapidon_network::{
    CancellationToken, ClientConfig, DnsCacheConfig, DnsResolver, ErrorKind, ExchangeRecord,
    MultipartForm, NetworkClient, ProxyConfig, ProxyHealthStage, StaticDnsResolver,
    WebSocketConnection, WsConnectOptions, WsMessage,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const CERT_PEM: &[u8] = include_bytes!("fixtures/localhost-cert.pem");
const CA_PEM: &[u8] = include_bytes!("fixtures/test-ca-cert.pem");
const KEY_PEM: &[u8] = include_bytes!("fixtures/localhost-key.pem");

// ---------------------------------------------------------------------
// TLS origin
// ---------------------------------------------------------------------

struct TlsOrigin {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    connections: Arc<AtomicUsize>,
    handshake_kinds: Arc<Mutex<Vec<String>>>,
    protocol_versions: Arc<Mutex<Vec<String>>>,
}

impl TlsOrigin {
    fn url(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.addr.port())
    }
}

fn pem_der(pem: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(pem);
    let b64: String = text
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .unwrap()
}

fn tls_server_config(
    versions: &[&'static rustls::SupportedProtocolVersion],
    alpn: &[&[u8]],
) -> Arc<rustls::ServerConfig> {
    let cert = rustls_pki_types::CertificateDer::from(pem_der(CERT_PEM));
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(
        rustls_pki_types::PrivatePkcs8KeyDer::from(pem_der(KEY_PEM)),
    );
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Arc::new(config)
}

/// HTTPS origin speaking HTTP/1.1. Records handshake kind
/// (Full/Resumed) and negotiated protocol version per connection.
async fn spawn_tls_origin(
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> TlsOrigin {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let handshake_kinds = Arc::new(Mutex::new(Vec::new()));
    let protocol_versions = Arc::new(Mutex::new(Vec::new()));
    let acceptor = tokio_rustls::TlsAcceptor::from(tls_server_config(versions, &[b"http/1.1"]));
    let (h, c, hk, pv) = (
        hits.clone(),
        connections.clone(),
        handshake_kinds.clone(),
        protocol_versions.clone(),
    );
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            c.fetch_add(1, Ordering::SeqCst);
            let (acceptor, h, hk, pv) = (acceptor.clone(), h.clone(), hk.clone(), pv.clone());
            tokio::spawn(async move {
                let mut tls = match acceptor.accept(stream).await {
                    Ok(t) => t,
                    Err(_) => return,
                };
                {
                    let (_, conn) = tls.get_ref();
                    hk.lock()
                        .unwrap()
                        .push(format!("{:?}", conn.handshake_kind()));
                    pv.lock()
                        .unwrap()
                        .push(format!("{:?}", conn.protocol_version()));
                }
                let mut reader = BufReader::new(&mut tls);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let mut content_length = 0usize;
                    loop {
                        let mut l = String::new();
                        if reader.read_line(&mut l).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let l = l.trim_end();
                        if l.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = l.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_length = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; content_length];
                    if content_length > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    h.fetch_add(1, Ordering::SeqCst);
                    let payload: &[u8] = if path.starts_with("/hello") {
                        br#"{"message":"hello tls","n":7}"#
                    } else {
                        b"tls origin"
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        payload.len()
                    );
                    let stream = reader.get_mut();
                    if stream.write_all(head.as_bytes()).await.is_err()
                        || stream.write_all(payload).await.is_err()
                        || stream.flush().await.is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    TlsOrigin {
        addr,
        hits,
        connections,
        handshake_kinds,
        protocol_versions,
    }
}

fn tls_client_config() -> ClientConfig {
    ClientConfig::default().add_root_certificate_pem(CA_PEM.to_vec())
}

// ---------------------------------------------------------------------
// CONNECT proxy
// ---------------------------------------------------------------------

struct ConnectProxy {
    addr: SocketAddr,
    lines: Arc<Mutex<Vec<String>>>,
    auths: Arc<Mutex<Vec<Option<String>>>>,
}

/// Forward proxy supporting CONNECT (tunnel) and absolute-form GET
/// (probe). When `required_auth` is set, wrong/missing credentials
/// get 407. When `refuse_connect` is set, CONNECT gets that status.
async fn spawn_connect_proxy(
    required_auth: Option<(&'static str, &'static str)>,
    refuse_connect: Option<u16>,
) -> ConnectProxy {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let auths = Arc::new(Mutex::new(Vec::new()));
    let (l, a) = (lines.clone(), auths.clone());
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            let (l, a) = (l.clone(), a.clone());
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let request_line = line.trim_end().to_string();
                l.lock().unwrap().push(request_line.clone());
                let mut auth = None;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("proxy-authorization") {
                            auth = Some(v.trim().to_string());
                        }
                    }
                }
                a.lock().unwrap().push(auth.clone());
                let mut stream = reader.into_inner();
                if let Some((user, pass)) = required_auth {
                    let expected = format!(
                        "Basic {}",
                        base64::engine::general_purpose::STANDARD
                            .encode(format!("{user}:{pass}"))
                    );
                    if auth.as_deref() != Some(expected.as_str()) {
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                        return;
                    }
                }
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let target = parts.next().unwrap_or("").to_string();
                if method == "CONNECT" {
                    if let Some(status) = refuse_connect {
                        let _ = stream
                            .write_all(
                                format!(
                                    "HTTP/1.1 {status} Refused\r\nContent-Length: 0\r\n\r\n"
                                )
                                .as_bytes(),
                            )
                            .await;
                        return;
                    }
                    // CONNECT host may be a name (localhost): resolve.
                    let mut origin = match TcpStream::connect(target.as_str()).await {
                        Ok(s) => s,
                        Err(_) => {
                            let _ = stream
                                .write_all(
                                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n",
                                )
                                .await;
                            return;
                        }
                    };
                    if stream
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut origin).await;
                } else {
                    // Absolute-form probe: answer as a proxy would.
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                }
            });
        }
    });
    ConnectProxy { addr, lines, auths }
}

// ---------------------------------------------------------------------
// SOCKS5 proxy
// ---------------------------------------------------------------------

struct SocksProxy {
    addr: SocketAddr,
    authed_user: Arc<Mutex<Option<String>>>,
    targets: Arc<Mutex<Vec<String>>>,
}

async fn spawn_socks5(expected: Option<(&'static str, &'static str)>) -> SocksProxy {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let authed_user = Arc::new(Mutex::new(None));
    let targets = Arc::new(Mutex::new(Vec::new()));
    let (au, tg) = (authed_user.clone(), targets.clone());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            let (au, tg) = (au.clone(), tg.clone());
            tokio::spawn(async move {
                let mut head = [0u8; 2];
                if stream.read_exact(&mut head).await.is_err() || head[0] != 5 {
                    return;
                }
                let mut methods = vec![0u8; head[1] as usize];
                if stream.read_exact(&mut methods).await.is_err() {
                    return;
                }
                if let Some((exp_user, exp_pass)) = expected {
                    if !methods.contains(&0x02) {
                        let _ = stream.write_all(&[5, 0xFF]).await;
                        return;
                    }
                    let _ = stream.write_all(&[5, 0x02]).await;
                    let mut b = [0u8; 2];
                    if stream.read_exact(&mut b).await.is_err() {
                        return;
                    }
                    let mut user = vec![0u8; b[1] as usize];
                    if stream.read_exact(&mut user).await.is_err() {
                        return;
                    }
                    let mut plen = [0u8; 1];
                    if stream.read_exact(&mut plen).await.is_err() {
                        return;
                    }
                    let mut pass = vec![0u8; plen[0] as usize];
                    if stream.read_exact(&mut pass).await.is_err() {
                        return;
                    }
                    if user != exp_user.as_bytes() || pass != exp_pass.as_bytes() {
                        let _ = stream.write_all(&[1, 1]).await;
                        return;
                    }
                    *au.lock().unwrap() =
                        Some(String::from_utf8_lossy(&user).into_owned());
                    let _ = stream.write_all(&[1, 0]).await;
                } else {
                    let _ = stream.write_all(&[5, 0x00]).await;
                }
                let mut req = [0u8; 4];
                if stream.read_exact(&mut req).await.is_err() || req[1] != 1 {
                    return;
                }
                let target = match req[3] {
                    1 => {
                        let mut ip = [0u8; 4];
                        if stream.read_exact(&mut ip).await.is_err() {
                            return;
                        }
                        format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
                    }
                    3 => {
                        let mut len = [0u8; 1];
                        if stream.read_exact(&mut len).await.is_err() {
                            return;
                        }
                        let mut name = vec![0u8; len[0] as usize];
                        if stream.read_exact(&mut name).await.is_err() {
                            return;
                        }
                        String::from_utf8_lossy(&name).into_owned()
                    }
                    _ => return,
                };
                let mut port_bytes = [0u8; 2];
                if stream.read_exact(&mut port_bytes).await.is_err() {
                    return;
                }
                let port = u16::from_be_bytes(port_bytes);
                tg.lock().unwrap().push(format!("{target}:{port}"));
                let mut origin = match TcpStream::connect(format!("{target}:{port}")).await {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = stream.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
                        return;
                    }
                };
                let _ = stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await;
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut origin).await;
            });
        }
    });
    SocksProxy {
        addr,
        authed_user,
        targets,
    }
}

// ---------------------------------------------------------------------
// WebSocket echo server (plain + TLS)
// ---------------------------------------------------------------------

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type BoxIo = Pin<Box<dyn Io>>;

struct WsServer {
    addr: SocketAddr,
    handshakes: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<String>>>,
    pongs: Arc<Mutex<Vec<Vec<u8>>>>,
}

fn ws_accept(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

async fn ws_write_frame(stream: &mut BoxIo, fin: bool, opcode: u8, payload: &[u8]) {
    let mut frame = vec![(if fin { 0x80 } else { 0 }) | opcode];
    let len = payload.len();
    if len < 126 {
        frame.push(len as u8);
    } else if len <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    let _ = stream.write_all(&frame).await;
    let _ = stream.flush().await;
}

async fn ws_handle(
    mut stream: BoxIo,
    handshakes: Arc<AtomicUsize>,
    paths: Arc<Mutex<Vec<String>>>,
    pongs: Arc<Mutex<Vec<Vec<u8>>>>,
) {
    // Handshake head.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf.len() > 64 * 1024 {
            return;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut pending: Vec<u8> = buf[head_end..].to_vec();
    let path = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    paths.lock().unwrap().push(path);
    let header = |name: &str| {
        head.lines().skip(1).find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case(name) {
                Some(v.trim().to_string())
            } else {
                None
            }
        })
    };
    let key = match header("sec-websocket-key") {
        Some(k) => k,
        None => return,
    };
    handshakes.fetch_add(1, Ordering::SeqCst);
    let mut response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n",
        ws_accept(&key)
    );
    if let Some(protocols) = header("sec-websocket-protocol") {
        if let Some(first) = protocols.split(',').next() {
            response.push_str(&format!("Sec-WebSocket-Protocol: {}\r\n", first.trim()));
        }
    }
    response.push_str("\r\n");
    if stream.write_all(response.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.flush().await;

    // Frame loop: echo text/binary, ping->pong, close->close.
    // Text commands: "fragment" (fragmented reply), "pingme"
    // (server ping), "close-me" (server-initiated close 1001).
    async fn read_exact(
        stream: &mut BoxIo,
        pending: &mut Vec<u8>,
        n: usize,
    ) -> Option<Vec<u8>> {
        while pending.len() < n {
            let mut chunk = vec![0u8; 8192];
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return None,
                Ok(read) => {
                    chunk.truncate(read);
                    pending.extend_from_slice(&chunk);
                }
            }
        }
        Some(pending.drain(..n).collect())
    }

    let mut fragment: Option<(u8, Vec<u8>)> = None;
    loop {
        let head = match read_exact(&mut stream, &mut pending, 2).await {
            Some(h) => h,
            None => return,
        };
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0F;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7F) as u64;
        if len == 126 {
            let ext = match read_exact(&mut stream, &mut pending, 2).await {
                Some(v) => v,
                None => return,
            };
            len = u16::from_be_bytes([ext[0], ext[1]]) as u64;
        } else if len == 127 {
            let ext = match read_exact(&mut stream, &mut pending, 8).await {
                Some(v) => v,
                None => return,
            };
            len = u64::from_be_bytes(ext.try_into().unwrap());
        }
        let mask = if masked {
            match read_exact(&mut stream, &mut pending, 4).await {
                Some(m) => m,
                None => return,
            }
        } else {
            vec![0; 4]
        };
        let mut payload = match read_exact(&mut stream, &mut pending, len as usize).await {
            Some(p) => p,
            None => return,
        };
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        match opcode {
            0x0 => {
                if let Some((op, data)) = &mut fragment {
                    data.extend_from_slice(&payload);
                    if fin {
                        let (op, data) = (*op, std::mem::take(data));
                        fragment = None;
                        ws_write_frame(&mut stream, true, op, &data).await;
                    }
                }
            }
            0x1 | 0x2 => {
                if !fin {
                    fragment = Some((opcode, payload));
                    continue;
                }
                if opcode == 0x1 && payload == b"fragment" {
                    ws_write_frame(&mut stream, false, 0x1, b"frag").await;
                    ws_write_frame(&mut stream, true, 0x0, b"mented").await;
                } else if opcode == 0x1 && payload == b"pingme" {
                    ws_write_frame(&mut stream, true, 0x9, b"server-ping").await;
                } else if opcode == 0x1 && payload == b"close-me" {
                    let mut p = 1001u16.to_be_bytes().to_vec();
                    p.extend_from_slice(b"going away");
                    ws_write_frame(&mut stream, true, 0x8, &p).await;
                    return;
                } else {
                    ws_write_frame(&mut stream, true, opcode, &payload).await;
                }
            }
            0x8 => {
                ws_write_frame(&mut stream, true, 0x8, &payload).await;
                return;
            }
            0x9 => ws_write_frame(&mut stream, true, 0xA, &payload).await,
            0xA => pongs.lock().unwrap().push(payload),
            _ => return,
        }
    }
}

async fn spawn_ws_server() -> WsServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handshakes = Arc::new(AtomicUsize::new(0));
    let paths = Arc::new(Mutex::new(Vec::new()));
    let pongs = Arc::new(Mutex::new(Vec::new()));
    let (h, p, po) = (handshakes.clone(), paths.clone(), pongs.clone());
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            tokio::spawn(ws_handle(
                Box::pin(stream),
                h.clone(),
                p.clone(),
                po.clone(),
            ));
        }
    });
    WsServer {
        addr,
        handshakes,
        paths,
        pongs,
    }
}

async fn spawn_wss_server() -> WsServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handshakes = Arc::new(AtomicUsize::new(0));
    let paths = Arc::new(Mutex::new(Vec::new()));
    let pongs = Arc::new(Mutex::new(Vec::new()));
    let acceptor = tokio_rustls::TlsAcceptor::from(tls_server_config(
        &[&rustls::version::TLS13, &rustls::version::TLS12],
        &[b"http/1.1"],
    ));
    let (h, p, po) = (handshakes.clone(), paths.clone(), pongs.clone());
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            let (acceptor, h, p, po) = (acceptor.clone(), h.clone(), p.clone(), po.clone());
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(stream).await {
                    ws_handle(Box::pin(tls), h, p, po).await;
                }
            });
        }
    });
    WsServer {
        addr,
        handshakes,
        paths,
        pongs,
    }
}

async fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

// ---------------------------------------------------------------------
// B10 multipart
// ---------------------------------------------------------------------

#[tokio::test]
async fn multipart_upload_reaches_server_intact() {
    let server = common::spawn().await;
    let client = NetworkClient::with_defaults().unwrap();

    // File part from disk.
    let dir = std::env::temp_dir().join(format!("rapidon-mp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join("report.txt");
    std::fs::write(&file_path, b"disk file contents").unwrap();

    let form = MultipartForm::new()
        .text("title", "hello multipart")
        .text("count", "42")
        .file_bytes(
            "upload",
            "note.txt",
            "text/plain",
            b"line1\r\nline2 --not-a-boundary".to_vec(),
        )
        .file("disk", &file_path)
        .unwrap();
    assert_eq!(form.part_count(), 4);
    let resp = client
        .post(server.url("/echo"))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    let content_type = v["headers"]["content-type"].as_str().unwrap().to_string();
    assert!(
        content_type.starts_with("multipart/form-data; boundary=----rapidon-"),
        "content-type: {content_type}"
    );
    let boundary = content_type.split("boundary=").nth(1).unwrap();
    let body = v["body"].as_str().unwrap();
    // Every part present with disposition + payload, proper closing.
    for expected in [
        "name=\"title\"",
        "hello multipart",
        "name=\"count\"",
        "name=\"upload\"; filename=\"note.txt\"",
        "Content-Type: text/plain",
        "line1\r\nline2 --not-a-boundary",
        "name=\"disk\"; filename=\"report.txt\"",
        "disk file contents",
    ] {
        assert!(body.contains(expected), "missing {expected:?} in:\n{body}");
    }
    assert!(body.contains(&format!("--{boundary}--")), "closing boundary");
    assert_eq!(body.matches(&format!("--{boundary}")).count(), 5);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------
// B15 cancellation
// ---------------------------------------------------------------------

#[tokio::test]
async fn cancellation_pre_cancelled_touches_no_network() {
    let server = common::spawn().await;
    let records: Arc<Mutex<Vec<ExchangeRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    let config = ClientConfig::default().observer(Arc::new(move |rec: ExchangeRecord| {
        sink.lock().unwrap().push(rec);
    }));
    let client = NetworkClient::new(config).unwrap();
    let token = CancellationToken::new();
    token.cancel();
    let err = client
        .get(server.url("/hello"))
        .cancel_token(token)
        .send()
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    assert!(err.is_cancelled());
    assert_eq!(server.hits.load(Ordering::SeqCst), 0, "no network traffic");
    let records = records.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].error.as_deref().unwrap().contains("cancelled"));
}

#[tokio::test]
async fn cancellation_mid_flight_aborts_slow_request() {
    let server = common::spawn().await; // /slow sleeps 1500ms
    let client = NetworkClient::with_defaults().unwrap();
    let token = CancellationToken::new();
    let canceller = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        canceller.cancel();
    });
    let started = Instant::now();
    let err = client
        .get(server.url("/slow"))
        .cancel_token(token)
        .send()
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_millis(1000),
        "cancelled promptly, took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn cancellation_stops_streaming_body() {
    let server = common::spawn().await;
    let client = NetworkClient::with_defaults().unwrap();
    let token = CancellationToken::new();
    let resp = client
        .get(server.url("/stream"))
        .cancel_token(token.clone())
        .send_streaming()
        .await
        .unwrap();
    let mut stream = resp.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert!(!first.is_empty());
    token.cancel();
    let next = stream.next().await.expect("a terminal item");
    assert_eq!(next.unwrap_err().kind(), ErrorKind::Cancelled);
}

// ---------------------------------------------------------------------
// B5 DNS caching
// ---------------------------------------------------------------------

struct CountingUpstream {
    calls: Arc<AtomicUsize>,
    addr: SocketAddr,
}

impl DnsResolver for CountingUpstream {
    fn resolve(
        &self,
        host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = if host == "rapidon.test" {
            Ok(vec![self.addr])
        } else {
            Err(format!("unknown host {host}"))
        };
        Box::pin(async move { result })
    }
}

#[tokio::test]
async fn dns_cache_serves_repeat_lookups() {
    let server = common::spawn().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut config = ClientConfig::default();
    config.pool_max_idle_per_host = 0; // force a fresh connect (and DNS) per request
    config.dns_cache = Some(DnsCacheConfig::with_ttl(Duration::from_secs(60)));
    config.dns_upstream = Some(Arc::new(CountingUpstream {
        calls: calls.clone(),
        addr: server.addr,
    }));
    let client = NetworkClient::new(config).unwrap();
    for _ in 0..3 {
        let resp = client
            .get(format!("http://rapidon.test:{}/hello", server.addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let _ = resp.bytes().await.unwrap();
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "upstream resolver hit once for 3 connects"
    );
    let stats = client.dns_cache_stats().unwrap();
    assert_eq!(stats.misses, 1);
    assert!(stats.hits >= 2, "stats: {stats:?}");
    assert_eq!(stats.entries, 1);
}

#[tokio::test]
async fn dns_cache_default_localhost_and_static_resolver() {
    let server = common::spawn().await;
    // Default config: cache on. localhost resolves via the OS once.
    let mut config = ClientConfig::default();
    config.pool_max_idle_per_host = 0;
    let client = NetworkClient::new(config).unwrap();
    for _ in 0..2 {
        let resp = client
            .get(format!("http://localhost:{}/hello", server.addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let _ = resp.bytes().await.unwrap();
    }
    let stats = client.dns_cache_stats().expect("cache enabled by default");
    assert!(stats.misses >= 1 && stats.hits >= 1, "stats: {stats:?}");

    // Static resolver + cache composition.
    let mut config = ClientConfig::default();
    config.dns_upstream = Some(Arc::new(
        StaticDnsResolver::new().add("static.test", vec![server.addr]),
    ));
    let client = NetworkClient::new(config).unwrap();
    let resp = client
        .get(format!("http://static.test:{}/hello", server.addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
}

// ---------------------------------------------------------------------
// B6 TLS + session reuse, HTTPS direct
// ---------------------------------------------------------------------

#[tokio::test]
async fn https_direct_with_explicit_root_and_verification_on() {
    let origin = spawn_tls_origin(&[&rustls::version::TLS13, &rustls::version::TLS12]).await;
    let client = NetworkClient::new(tls_client_config()).unwrap();
    let resp = client.get(origin.url("/hello")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["message"], "hello tls");
    assert_eq!(origin.hits.load(Ordering::SeqCst), 1);

    // Without the root, verification must fail (never disabled).
    let untrusted = NetworkClient::with_defaults().unwrap();
    let err = untrusted.get(origin.url("/hello")).send().await.unwrap_err();
    assert!(
        matches!(err.kind(), ErrorKind::Connect | ErrorKind::Request),
        "err: {err}"
    );
    assert_eq!(origin.hits.load(Ordering::SeqCst), 1, "no HTTP reached origin");
}

#[tokio::test]
async fn tls_session_reuse_resumes_handshakes() {
    // TLS 1.2 session-ID resumption is deterministic to observe:
    // pooling disabled, so every request is a fresh TCP+TLS
    // connection; only session reuse can make handshakes "Resumed".
    let origin = spawn_tls_origin(&[&rustls::version::TLS12]).await;
    let mut config = tls_client_config();
    config.pool_max_idle_per_host = 0;
    let client = NetworkClient::new(config).unwrap();
    for _ in 0..3 {
        let resp = client.get(origin.url("/hello")).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let _ = resp.bytes().await.unwrap();
    }
    assert_eq!(
        origin.connections.load(Ordering::SeqCst),
        3,
        "pooling off: 3 separate connections"
    );
    let kinds = origin.handshake_kinds.lock().unwrap().clone();
    assert_eq!(kinds.len(), 3, "kinds: {kinds:?}");
    assert!(kinds[0].contains("Full"), "first handshake full: {kinds:?}");
    assert!(
        kinds[1..].iter().all(|k| k.contains("Resumed")),
        "later handshakes resumed via TLS session reuse: {kinds:?}"
    );
    let versions = origin.protocol_versions.lock().unwrap().clone();
    assert!(
        versions.iter().all(|v| v.contains("TLSv1_2")),
        "versions: {versions:?}"
    );
}

#[tokio::test]
async fn tls13_session_ticket_reuse() {
    // TLS 1.3 PSK resumption via session tickets. Tickets arrive
    // after the response, so give the client a moment to process
    // them between requests.
    let origin = spawn_tls_origin(&[&rustls::version::TLS13]).await;
    let mut config = tls_client_config();
    config.pool_max_idle_per_host = 0;
    let client = NetworkClient::new(config).unwrap();
    for _ in 0..3 {
        let resp = client.get(origin.url("/hello")).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let _ = resp.bytes().await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let kinds = origin.handshake_kinds.lock().unwrap().clone();
    assert_eq!(kinds.len(), 3, "kinds: {kinds:?}");
    assert!(kinds[0].contains("Full"), "kinds: {kinds:?}");
    assert!(
        kinds[1..].iter().any(|k| k.contains("Resumed")),
        "at least one TLS1.3 ticket resumption: {kinds:?}"
    );
}

// ---------------------------------------------------------------------
// B18 HTTPS CONNECT proxy
// ---------------------------------------------------------------------

#[tokio::test]
async fn https_connect_proxy_with_auth_actually_tunnels() {
    let origin = spawn_tls_origin(&[&rustls::version::TLS13, &rustls::version::TLS12]).await;
    let proxy = spawn_connect_proxy(Some(("alice", "s3cret")), None).await;
    let mut config = tls_client_config();
    config.proxy = Some(
        ProxyConfig::http_with_auth("127.0.0.1", proxy.addr.port(), "alice", "s3cret").unwrap(),
    );
    let client = NetworkClient::new(config).unwrap();
    let resp = client.get(origin.url("/hello")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["n"], 7);
    assert_eq!(origin.hits.load(Ordering::SeqCst), 1);

    let lines = proxy.lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "lines: {lines:?}");
    assert_eq!(
        lines[0],
        format!("CONNECT localhost:{} HTTP/1.1", origin.addr.port()),
        "HTTPS must use CONNECT, not absolute-form"
    );
    let auths = proxy.auths.lock().unwrap().clone();
    assert_eq!(auths[0].as_deref(), Some("Basic YWxpY2U6czNjcmV0"));
}

#[tokio::test]
async fn https_connect_refusal_and_bad_auth_never_fall_back() {
    let origin = spawn_tls_origin(&[&rustls::version::TLS13]).await;

    // Proxy refuses CONNECT with 403.
    let proxy = spawn_connect_proxy(None, Some(403)).await;
    let mut config = tls_client_config();
    config.proxy = Some(ProxyConfig::http("127.0.0.1", proxy.addr.port()).unwrap());
    let client = NetworkClient::new(config).unwrap();
    assert!(client.get(origin.url("/hello")).send().await.is_err());
    assert_eq!(origin.hits.load(Ordering::SeqCst), 0, "no direct fallback");
    assert_eq!(origin.connections.load(Ordering::SeqCst), 0);

    // Wrong proxy credentials -> 407, still no fallback.
    let proxy = spawn_connect_proxy(Some(("alice", "s3cret")), None).await;
    let mut config = tls_client_config();
    config.proxy = Some(
        ProxyConfig::http_with_auth("127.0.0.1", proxy.addr.port(), "alice", "wrong").unwrap(),
    );
    let client = NetworkClient::new(config).unwrap();
    assert!(client.get(origin.url("/hello")).send().await.is_err());
    assert_eq!(origin.hits.load(Ordering::SeqCst), 0, "no direct fallback");
}

// ---------------------------------------------------------------------
// B22 proxy health checks
// ---------------------------------------------------------------------

#[tokio::test]
async fn proxy_health_checks_http_and_socks() {
    let origin = common::spawn().await;
    let target = origin.addr.to_string();
    let timeout = Duration::from_secs(5);

    // HTTP proxy with auth: tunnel check + probe.
    let proxy = spawn_connect_proxy(Some(("alice", "s3cret")), None).await;
    let good =
        ProxyConfig::http_with_auth("127.0.0.1", proxy.addr.port(), "alice", "s3cret").unwrap();
    let health = good.health_check(Some(&target), timeout).await;
    assert!(health.healthy, "health: {health:?}");
    assert_eq!(health.stage, ProxyHealthStage::Complete);
    assert_eq!(health.status_code, Some(200));
    let health = good.health_check(None, timeout).await;
    assert!(health.healthy, "probe health: {health:?}");

    // Wrong credentials: tunnel check fails with 407 recorded.
    let bad =
        ProxyConfig::http_with_auth("127.0.0.1", proxy.addr.port(), "alice", "wrong").unwrap();
    let health = bad.health_check(Some(&target), timeout).await;
    assert!(!health.healthy, "health: {health:?}");
    assert_eq!(health.status_code, Some(407));

    // Dead proxy: TCP stage failure.
    let dead = ProxyConfig::http("127.0.0.1", dead_port().await).unwrap();
    let health = dead.health_check(Some(&target), timeout).await;
    assert!(!health.healthy);
    assert_eq!(health.stage, ProxyHealthStage::TcpConnect);

    // SOCKS5 with auth: tunnel + probe healthy, wrong auth not.
    let socks = spawn_socks5(Some(("bob", "hunter2"))).await;
    let good =
        ProxyConfig::socks5_with_auth("127.0.0.1", socks.addr.port(), "bob", "hunter2").unwrap();
    let health = good.health_check(Some(&target), timeout).await;
    assert!(health.healthy, "socks health: {health:?}");
    assert_eq!(health.stage, ProxyHealthStage::Complete);
    let health = good.health_check(None, timeout).await;
    assert!(health.healthy, "socks probe: {health:?}");
    let bad =
        ProxyConfig::socks5_with_auth("127.0.0.1", socks.addr.port(), "bob", "nope").unwrap();
    let health = bad.health_check(Some(&target), timeout).await;
    assert!(!health.healthy, "bad socks auth health: {health:?}");
    assert!(health.detail.contains("credentials"), "detail: {}", health.detail);

    // Client-level helper mirrors the configured proxy.
    let mut config = ClientConfig::default();
    config.proxy = Some(good);
    let client = NetworkClient::new(config).unwrap();
    let health = client.proxy_health(Some(&target), timeout).await.unwrap();
    assert!(health.healthy);
    let direct = NetworkClient::with_defaults().unwrap();
    assert!(direct.proxy_health(Some(&target), timeout).await.is_none());
}

#[tokio::test]
async fn proxy_redacted_url_masks_password() {
    let proxy = ProxyConfig::http_with_auth("127.0.0.1", 8080, "alice", "s3cret").unwrap();
    let redacted = proxy.redacted_url();
    assert!(!redacted.contains("s3cret"), "redacted: {redacted}");
    assert!(redacted.contains("alice"), "redacted: {redacted}");
    assert_eq!(proxy.scheme(), "http");
}

// ---------------------------------------------------------------------
// B24 WebSocket client + proxy
// ---------------------------------------------------------------------

#[tokio::test]
async fn websocket_direct_echo_frames_and_close() {
    let server = spawn_ws_server().await;
    let mut ws = WebSocketConnection::connect(
        &format!("ws://{}/chat?room=1", server.addr),
        WsConnectOptions::new()
            .header("Origin", "http://localhost")
            .header("Authorization", "Bearer test-token"),
    )
    .await
    .unwrap();
    assert_eq!(server.handshakes.load(Ordering::SeqCst), 1);
    assert_eq!(server.paths.lock().unwrap()[0], "/chat?room=1");

    ws.send_text("hello websocket").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("hello websocket".to_string())
    );

    // Binary payloads across all three frame-length encodings.
    for size in [10usize, 200, 70_000] {
        let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        ws.send_binary(payload.clone()).await.unwrap();
        match ws.recv().await.unwrap() {
            WsMessage::Binary(data) => assert_eq!(&data[..], &payload[..], "size {size}"),
            other => panic!("expected binary echo, got {other:?}"),
        }
    }

    // Client ping -> server pong.
    ws.ping(b"ping-data").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Pong(bytes::Bytes::from_static(b"ping-data"))
    );

    // Fragmented server message reassembled.
    ws.send_text("fragment").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("fragmented".to_string())
    );

    // Server ping: auto-pong (server records it) + Ping surfaced.
    ws.send_text("pingme").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Ping(bytes::Bytes::from_static(b"server-ping"))
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        server.pongs.lock().unwrap().as_slice(),
        [b"server-ping".to_vec()],
        "client must auto-pong"
    );

    // Server-initiated close with code/reason.
    ws.send_text("close-me").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Close {
            code: Some(1001),
            reason: "going away".to_string()
        }
    );
    assert!(ws.is_closed());
    assert!(ws.recv().await.is_err());
}

#[tokio::test]
async fn websocket_subprotocol_negotiated() {
    let server = spawn_ws_server().await;
    let mut options = WsConnectOptions::new();
    options.subprotocols = vec!["chat".to_string(), "super".to_string()];
    let mut ws = WebSocketConnection::connect(&format!("ws://{}/", server.addr), options)
        .await
        .unwrap();
    assert_eq!(ws.subprotocol(), Some("chat"));
    ws.close().await.unwrap();
    assert!(ws.is_closed());
}

#[tokio::test]
async fn websocket_via_http_connect_proxy() {
    let server = spawn_ws_server().await;
    let proxy = spawn_connect_proxy(Some(("alice", "s3cret")), None).await;
    let options = WsConnectOptions::new().proxy(
        ProxyConfig::http_with_auth("127.0.0.1", proxy.addr.port(), "alice", "s3cret").unwrap(),
    );
    let mut ws = WebSocketConnection::connect(&format!("ws://{}/via-proxy", server.addr), options)
        .await
        .unwrap();
    ws.send_text("through connect").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("through connect".to_string())
    );
    let lines = proxy.lines.lock().unwrap().clone();
    assert_eq!(
        lines,
        [format!("CONNECT {} HTTP/1.1", server.addr)],
        "WS must tunnel via CONNECT"
    );
    ws.close().await.unwrap();
}

#[tokio::test]
async fn websocket_via_socks5_and_socks5h() {
    let server = spawn_ws_server().await;
    let socks = spawn_socks5(Some(("bob", "hunter2"))).await;

    let options = WsConnectOptions::new().proxy(
        ProxyConfig::socks5_with_auth("127.0.0.1", socks.addr.port(), "bob", "hunter2").unwrap(),
    );
    let mut ws = WebSocketConnection::connect(&format!("ws://{}/socks", server.addr), options)
        .await
        .unwrap();
    ws.send_text("through socks5").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("through socks5".to_string())
    );
    ws.close().await.unwrap();
    assert_eq!(socks.authed_user.lock().unwrap().as_deref(), Some("bob"));
    assert_eq!(socks.targets.lock().unwrap().as_slice(), [server.addr.to_string()]);

    // socks5h: domain name sent to the proxy (remote DNS).
    let options = WsConnectOptions::new().proxy(
        ProxyConfig::new(format!(
            "socks5h://bob:hunter2@127.0.0.1:{}",
            socks.addr.port()
        ))
        .unwrap(),
    );
    let mut ws = WebSocketConnection::connect(
        &format!("ws://localhost:{}/socks5h", server.addr.port()),
        options,
    )
    .await
    .unwrap();
    ws.send_text("through socks5h").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("through socks5h".to_string())
    );
    ws.close().await.unwrap();
    let targets = socks.targets.lock().unwrap().clone();
    assert_eq!(
        targets.last().unwrap(),
        &format!("localhost:{}", server.addr.port()),
        "socks5h must send the domain, not a resolved IP"
    );
}

#[tokio::test]
async fn websocket_dead_or_refusing_proxy_never_falls_back() {
    let server = spawn_ws_server().await;

    let options = WsConnectOptions::new()
        .proxy(ProxyConfig::http("127.0.0.1", dead_port().await).unwrap());
    let err = WebSocketConnection::connect(&format!("ws://{}/", server.addr), options)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Proxy, "err: {err}");
    assert_eq!(server.handshakes.load(Ordering::SeqCst), 0, "origin untouched");

    let proxy = spawn_connect_proxy(None, Some(403)).await;
    let options =
        WsConnectOptions::new().proxy(ProxyConfig::http("127.0.0.1", proxy.addr.port()).unwrap());
    let err = WebSocketConnection::connect(&format!("ws://{}/", server.addr), options)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Proxy, "err: {err}");
    assert!(err.to_string().contains("403"), "err: {err}");
    assert_eq!(server.handshakes.load(Ordering::SeqCst), 0, "origin untouched");
}

#[tokio::test]
async fn wss_via_connect_proxy_and_direct() {
    let server = spawn_wss_server().await;
    let url = format!("wss://localhost:{}/secure", server.addr.port());

    // Direct wss with explicit root.
    let mut options = WsConnectOptions::new();
    options.root_certificates_pem = vec![CA_PEM.to_vec()];
    let mut ws = WebSocketConnection::connect(&url, options).await.unwrap();
    ws.send_text("secure direct").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("secure direct".to_string())
    );
    ws.close().await.unwrap();

    // wss through CONNECT proxy (TLS inside the tunnel).
    let proxy = spawn_connect_proxy(None, None).await;
    let mut options = WsConnectOptions::new()
        .proxy(ProxyConfig::http("127.0.0.1", proxy.addr.port()).unwrap());
    options.root_certificates_pem = vec![CA_PEM.to_vec()];
    let mut ws = WebSocketConnection::connect(&url, options).await.unwrap();
    ws.send_text("secure via proxy").await.unwrap();
    assert_eq!(
        ws.recv().await.unwrap(),
        WsMessage::Text("secure via proxy".to_string())
    );
    ws.close().await.unwrap();
    let lines = proxy.lines.lock().unwrap().clone();
    assert_eq!(
        lines,
        [format!("CONNECT localhost:{} HTTP/1.1", server.addr.port())]
    );

    // Without the root, wss verification fails.
    let err = WebSocketConnection::connect(&url, WsConnectOptions::new())
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Tls, "err: {err}");
}

// ---------------------------------------------------------------------
// B3 HTTP/3
// ---------------------------------------------------------------------

#[cfg(not(feature = "http3"))]
#[tokio::test]
async fn http3_without_feature_is_explicit_error_not_downgrade() {
    let config = ClientConfig::default().http3_prior_knowledge(true);
    let err = NetworkClient::new(config).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported, "err: {err}");
    assert!(err.to_string().contains("http3"), "err: {err}");
}

#[cfg(feature = "http3")]
#[tokio::test]
// QUIC needs UDP send, which this VM's sandbox denies with EPERM
// even on loopback (measured 2026-12-26, see docs/round5-d.md), so
// this cannot pass here. Run where UDP works:
//   RUSTFLAGS='--cfg reqwest_unstable' cargo test -p rapidon-network \
//     --features http3 --test round5 http3 -- --ignored --nocapture
#[ignore = "requires UDP send (sandbox denies it with EPERM); see docs/round5-d.md"]
async fn http3_prior_knowledge_against_local_quic_origin() {
    // Local HTTP/3 origin: quinn + h3 server with the localhost
    // fixture cert (ALPN "h3").
    let cert = rustls_pki_types::CertificateDer::from(pem_der(CERT_PEM));
    let key = rustls_pki_types::PrivateKeyDer::Pkcs8(
        rustls_pki_types::PrivatePkcs8KeyDer::from(pem_der(KEY_PEM)),
    );
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    tls_config.alpn_protocols = vec![b"h3".to_vec()];
    tls_config.max_early_data_size = u32::MAX;
    let quic_config = quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(tls_config).unwrap(),
    ));
    let endpoint = quinn::Endpoint::server(quic_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = endpoint.local_addr().unwrap();
    tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            tokio::spawn(async move {
                let conn = match incoming.await {
                    Ok(c) => c,
                    Err(_) => return,
                };
                let mut h3_conn =
                    match h3::server::Connection::new(h3_quinn::Connection::new(conn)).await {
                        Ok(c) => c,
                        Err(_) => return,
                    };
                loop {
                    match h3_conn.accept().await {
                        Ok(Some(resolver)) => {
                            tokio::spawn(async move {
                                if let Ok((_req, mut stream)) = resolver.resolve_request().await
                                {
                                    let response = http::Response::builder()
                                        .status(200)
                                        .header("content-type", "application/json")
                                        .body(())
                                        .unwrap();
                                    let _ = stream.send_response(response).await;
                                    let _ = stream
                                        .send_data(bytes::Bytes::from_static(
                                            br#"{"message":"hello http3"}"#,
                                        ))
                                        .await;
                                    let _ = stream.finish().await;
                                }
                            });
                        }
                        _ => break,
                    }
                }
            });
        }
    });

    let mut config = tls_client_config().http3_prior_knowledge(true);
    config.timeout = Some(Duration::from_secs(8));
    let client = NetworkClient::new(config).unwrap();
    let started = Instant::now();
    let resp = client
        .get(format!("https://127.0.0.1:{}/hello", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        resp.version(),
        rapidon_network::Version::HTTP_3,
        "response must really be HTTP/3"
    );
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["message"], "hello http3");
    eprintln!("http3 first request (QUIC handshake + GET): {:?}", started.elapsed());
}
