mod common;

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use rapidon_network::{
    ClientConfig, ErrorKind, ExchangeRecord, NetworkClient, ProxyConfig, Version,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

fn client() -> NetworkClient {
    NetworkClient::with_defaults().unwrap()
}

#[tokio::test]
async fn get_json_and_custom_headers() {
    let server = common::spawn().await;
    let resp = client()
        .get(server.url("/hello"))
        .header("x-rapidon-test", "yes")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.content_type().as_deref(), Some("application/json"));
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["message"], "hello rapidon");
    assert_eq!(v["n"], 42);

    // Custom header actually reaches the server.
    let resp = client()
        .get(server.url("/echo"))
        .header("x-rapidon-test", "yes-123")
        .query("q", "a b")
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["headers"]["x-rapidon-test"], "yes-123");
    assert!(v["path"].as_str().unwrap().contains("q=a+b"));
}

#[tokio::test]
async fn post_json_body() {
    let server = common::spawn().await;
    let resp = client()
        .post(server.url("/echo"))
        .json(&serde_json::json!({"name": "rapidon", "items": [1, 2, 3]}))
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["method"], "POST");
    assert_eq!(v["headers"]["content-type"], "application/json");
    let sent: serde_json::Value = serde_json::from_str(v["body"].as_str().unwrap()).unwrap();
    assert_eq!(sent["name"], "rapidon");
    assert_eq!(sent["items"][2], 3);
}

#[tokio::test]
async fn cookies_are_stored_and_resent() {
    let server = common::spawn().await;
    let c = client();
    let resp = c.get(server.url("/set-cookie")).send().await.unwrap();
    assert_eq!(resp.text().await.unwrap(), "cookie set");
    let resp = c.get(server.url("/cookie-echo")).send().await.unwrap();
    let cookie = resp.text().await.unwrap();
    assert!(cookie.contains("session=abc123"), "cookie header: {cookie:?}");

    // Manual jar insertion also works.
    let c2 = client();
    c2.set_cookie(&server.base(), "manual=xyz; Path=/").unwrap();
    let resp = c2.get(server.url("/cookie-echo")).send().await.unwrap();
    assert!(resp.text().await.unwrap().contains("manual=xyz"));
}

#[tokio::test]
async fn redirect_chain_followed_and_limit_enforced() {
    let server = common::spawn().await;
    let resp = client()
        .get(server.url("/redirect/3"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.url().as_str().ends_with("/redirect/0"));
    assert_eq!(resp.text().await.unwrap(), "redirect done");

    // Limit 2 < chain of 3 => structured redirect error.
    let limited = NetworkClient::new(ClientConfig::default().redirect_limit(2)).unwrap();
    let err = limited
        .get(server.url("/redirect/3"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Redirect, "err: {err}");

    // Limit 0 => 302 returned as-is.
    let none = NetworkClient::new(ClientConfig::default().redirect_limit(0)).unwrap();
    let resp = none.get(server.url("/redirect/1")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 302);
    assert_eq!(resp.header("location"), Some("/redirect/0"));
}

#[tokio::test]
async fn gzip_brotli_deflate_zstd_decoded() {
    let server = common::spawn().await;
    let c = client();
    for (path, expected) in [
        ("/gzip", "hello gzip world, hello gzip world"),
        ("/brotli", "hello brotli world, hello brotli world"),
        ("/deflate", "hello deflate world, hello deflate world"),
        ("/zstd", "hello zstd world, hello zstd world"),
    ] {
        let resp = c.get(server.url(path)).send().await.unwrap();
        assert_eq!(resp.text().await.unwrap(), expected, "path {path}");
    }
}

#[tokio::test]
async fn timeout_is_structured_error() {
    let server = common::spawn().await;
    let c = NetworkClient::new(
        ClientConfig::default().timeout(Duration::from_millis(250)),
    )
    .unwrap();
    let err = c.get(server.url("/slow")).send().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Timeout, "err: {err}");
    assert!(err.is_timeout());
}

#[tokio::test]
async fn connection_pooling_reuses_keep_alive_connection() {
    let server = common::spawn().await;
    let c = client();
    for _ in 0..5 {
        let resp = c.get(server.url("/hello")).send().await.unwrap();
        let _ = resp.bytes().await.unwrap();
    }
    assert_eq!(server.hits.load(Ordering::SeqCst), 5);
    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        1,
        "5 sequential requests should reuse one pooled keep-alive connection"
    );
}

#[tokio::test]
async fn streaming_body_chunks() {
    let server = common::spawn().await;
    let resp = client()
        .get(server.url("/stream"))
        .send_streaming()
        .await
        .unwrap();
    let mut stream = resp.bytes_stream();
    let mut collected = Vec::new();
    let mut chunks = 0;
    while let Some(chunk) = stream.next().await {
        collected.extend_from_slice(&chunk.unwrap());
        chunks += 1;
    }
    assert_eq!(String::from_utf8(collected).unwrap(), "chunk-1;chunk-2;chunk-3");
    assert!(chunks >= 1);
}

#[tokio::test]
async fn observer_receives_exchange_record() {
    let server = common::spawn().await;
    let records: Arc<Mutex<Vec<ExchangeRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    let config = ClientConfig::default().observer(Arc::new(move |rec: ExchangeRecord| {
        sink.lock().unwrap().push(rec);
    }));
    let c = NetworkClient::new(config).unwrap();
    let resp = c
        .post(server.url("/echo"))
        .header("x-obs", "1")
        .json(&serde_json::json!({"a": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let _ = resp.bytes().await.unwrap();
    let records = records.lock().unwrap();
    assert_eq!(records.len(), 1);
    let rec = &records[0];
    assert_eq!(rec.request.method, "POST");
    assert!(rec.request.url.ends_with("/echo"));
    assert!(rec
        .request
        .headers
        .iter()
        .any(|(k, v)| k == "x-obs" && v == "1"));
    assert!(rec
        .request
        .body
        .as_ref()
        .map(|b| String::from_utf8_lossy(b).contains("\"a\":1"))
        .unwrap_or(false));
    let response = rec.response.as_ref().unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.http_version, "HTTP/1.1");
    assert_eq!(response.mime_type.as_deref(), Some("application/json"));
    assert!(response.body.is_some());
    assert!(rec.error.is_none());
}

// ---------- HTTP proxy test server ----------

struct ProxyServer {
    addr: SocketAddr,
    request_lines: Arc<Mutex<Vec<String>>>,
    proxy_auth: Arc<Mutex<Vec<Option<String>>>>,
}

/// Minimal forward proxy: records the request line (absolute URI form)
/// and Proxy-Authorization, then forwards to the origin.
async fn spawn_http_proxy() -> ProxyServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let request_lines = Arc::new(Mutex::new(Vec::new()));
    let proxy_auth = Arc::new(Mutex::new(Vec::new()));
    let (rl, pa) = (request_lines.clone(), proxy_auth.clone());
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            let (rl, pa) = (rl.clone(), pa.clone());
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let request_line = line.trim_end().to_string();
                rl.lock().unwrap().push(request_line.clone());
                let mut headers: Vec<(String, String)> = Vec::new();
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
                        let (k, v) = (k.trim().to_string(), v.trim().to_string());
                        if k.eq_ignore_ascii_case("content-length") {
                            content_length = v.parse().unwrap_or(0);
                        }
                        headers.push((k, v));
                    }
                }
                pa.lock().unwrap().push(
                    headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization"))
                        .map(|(_, v)| v.clone()),
                );
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    let _ = reader.read_exact(&mut body).await;
                }
                // Parse "GET http://host:port/path HTTP/1.1"
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let absolute = parts.next().unwrap_or("").to_string();
                let url = match rapidon_network::Url::parse(&absolute) {
                    Ok(u) => u,
                    Err(_) => return,
                };
                let host = url.host_str().unwrap_or("127.0.0.1").to_string();
                let port = url.port_or_known_default().unwrap_or(80);
                let mut path = url.path().to_string();
                if let Some(q) = url.query() {
                    path.push('?');
                    path.push_str(q);
                }
                let mut origin = match TcpStream::connect(format!("{host}:{port}")).await {
                    Ok(s) => s,
                    Err(_) => return,
                };
                let mut out = format!("{method} {path} HTTP/1.1\r\n");
                for (k, v) in &headers {
                    if k.eq_ignore_ascii_case("proxy-authorization")
                        || k.eq_ignore_ascii_case("proxy-connection")
                        || k.eq_ignore_ascii_case("connection")
                    {
                        continue;
                    }
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("Connection: close\r\n\r\n");
                let _ = origin.write_all(out.as_bytes()).await;
                let _ = origin.write_all(&body).await;
                let mut client_stream = reader.into_inner();
                let _ = tokio::io::copy(&mut origin, &mut client_stream).await;
            });
        }
    });
    ProxyServer {
        addr,
        request_lines,
        proxy_auth,
    }
}

#[tokio::test]
async fn http_proxy_with_auth_actually_used() {
    let origin = common::spawn().await;
    let proxy = spawn_http_proxy().await;
    let config = ClientConfig::default().proxy(
        ProxyConfig::http_with_auth("127.0.0.1", proxy.addr.port(), "alice", "s3cret").unwrap(),
    );
    let c = NetworkClient::new(config).unwrap();
    let resp = c.get(origin.url("/hello")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["message"], "hello rapidon");

    // Proof the request went through the proxy, in absolute-URI form,
    // carrying Basic proxy credentials.
    let lines = proxy.request_lines.lock().unwrap();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with(&format!("GET http://{}/hello", origin.addr)),
        "request line: {}",
        lines[0]
    );
    let auth = proxy.proxy_auth.lock().unwrap();
    let auth = auth[0].clone().expect("Proxy-Authorization present");
    assert!(auth.starts_with("Basic "), "auth: {auth}");
    // base64("alice:s3cret")
    assert_eq!(auth, "Basic YWxpY2U6czNjcmV0");
}

#[tokio::test]
async fn dead_proxy_errors_without_direct_fallback() {
    let origin = common::spawn().await;
    // Reserve then release a port so nothing listens there.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);
    let config = ClientConfig::default()
        .proxy(ProxyConfig::http("127.0.0.1", dead_port).unwrap())
        .timeout(Duration::from_secs(5));
    let c = NetworkClient::new(config).unwrap();
    let err = c.get(origin.url("/hello")).send().await.unwrap_err();
    assert!(
        matches!(err.kind(), ErrorKind::Connect | ErrorKind::Request),
        "err: {err}"
    );
    // The origin must NOT have been contacted directly.
    assert_eq!(origin.hits.load(Ordering::SeqCst), 0);
}

// ---------- SOCKS5 test server ----------

struct SocksServer {
    addr: SocketAddr,
    authed_user: Arc<Mutex<Option<String>>>,
    connect_targets: Arc<Mutex<Vec<String>>>,
}

/// Minimal SOCKS5 server with optional username/password auth
/// (RFC 1928 + RFC 1929), IPv4 and domain CONNECT.
async fn spawn_socks5(expected: Option<(&'static str, &'static str)>) -> SocksServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let authed_user = Arc::new(Mutex::new(None));
    let connect_targets = Arc::new(Mutex::new(Vec::new()));
    let (au, ct) = (authed_user.clone(), connect_targets.clone());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            let (au, ct) = (au.clone(), ct.clone());
            tokio::spawn(async move {
                // Greeting: VER, NMETHODS, METHODS...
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
                    // RFC 1929: VER, ULEN, UNAME, PLEN, PASSWD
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
                    let user = String::from_utf8_lossy(&user).into_owned();
                    let pass = String::from_utf8_lossy(&pass).into_owned();
                    if user != exp_user || pass != exp_pass {
                        let _ = stream.write_all(&[1, 1]).await;
                        return;
                    }
                    *au.lock().unwrap() = Some(user);
                    let _ = stream.write_all(&[1, 0]).await;
                } else {
                    let _ = stream.write_all(&[5, 0x00]).await;
                }
                // Request: VER, CMD, RSV, ATYP, ADDR, PORT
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
                ct.lock().unwrap().push(format!("{target}:{port}"));
                let mut origin = match TcpStream::connect(format!("{target}:{port}")).await {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = stream
                            .write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
                            .await;
                        return;
                    }
                };
                let _ = stream
                    .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                    .await;
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut origin).await;
            });
        }
    });
    SocksServer {
        addr,
        authed_user,
        connect_targets,
    }
}

#[tokio::test]
async fn socks5_proxy_with_auth_actually_used() {
    let origin = common::spawn().await;
    let socks = spawn_socks5(Some(("bob", "hunter2"))).await;
    let config = ClientConfig::default().proxy(
        ProxyConfig::socks5_with_auth("127.0.0.1", socks.addr.port(), "bob", "hunter2").unwrap(),
    );
    let c = NetworkClient::new(config).unwrap();
    let resp = c.get(origin.url("/hello")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["n"], 42);
    assert_eq!(
        socks.authed_user.lock().unwrap().as_deref(),
        Some("bob"),
        "SOCKS5 username/password auth must have happened"
    );
    assert_eq!(
        socks.connect_targets.lock().unwrap().as_slice(),
        [origin.addr.to_string()]
    );
}

#[tokio::test]
async fn invalid_proxy_scheme_rejected() {
    assert_eq!(
        ProxyConfig::new("ftp://127.0.0.1:21").unwrap_err().kind(),
        ErrorKind::InvalidProxy
    );
    assert!(ProxyConfig::new("socks5h://127.0.0.1:1080").is_ok());
}

// ---------- HTTP/2 prior knowledge (h2c) ----------

struct FullBody(Option<bytes::Bytes>);

impl hyper::body::Body for FullBody {
    type Data = bytes::Bytes;
    type Error = hyper::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Ready(self.0.take().map(|b| Ok(hyper::body::Frame::data(b))))
    }
}

#[tokio::test]
async fn http2_prior_knowledge_h2c() {
    use hyper::body::Bytes as HyperBytes;
    use hyper::service::service_fn;
    use hyper::{Request, Response as HyperResponse};
    use hyper_util::rt::{TokioExecutor, TokioIo};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let service = service_fn(|_req: Request<hyper::body::Incoming>| async {
                    Ok::<_, hyper::Error>(HyperResponse::new(FullBody(Some(HyperBytes::from(
                        "hello h2c",
                    )))))
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });

    let mut config = ClientConfig::default();
    config.http2_prior_knowledge = true;
    let c = NetworkClient::new(config).unwrap();
    let resp = c
        .get(format!("http://{addr}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.version(), Version::HTTP_2);
    assert_eq!(resp.text().await.unwrap(), "hello h2c");
}
