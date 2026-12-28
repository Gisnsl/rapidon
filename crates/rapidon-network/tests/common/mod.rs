//! Minimal raw HTTP/1.1 test server (keep-alive capable) used by the
//! integration tests. No external network involved.

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub struct TestServer {
    pub addr: SocketAddr,
    pub hits: Arc<AtomicUsize>,
    pub connections: Arc<AtomicUsize>,
}

impl TestServer {
    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base(), path)
    }
}

pub async fn spawn() -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let (h, c) = (hits.clone(), connections.clone());
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            c.fetch_add(1, Ordering::SeqCst);
            let h = h.clone();
            tokio::spawn(handle_conn(stream, h));
        }
    });
    TestServer {
        addr,
        hits,
        connections,
    }
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    if reader.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    loop {
        let mut l = String::new();
        if reader.read_line(&mut l).await.ok()? == 0 {
            return None;
        }
        let l = l.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body).await.ok()?;
    }
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

async fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn zlib_bytes(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn zstd_bytes(data: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(data, 3).unwrap()
}

fn brotli_bytes(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
        writer.write_all(data).unwrap();
    }
    out
}

async fn handle_conn(stream: TcpStream, hits: Arc<AtomicUsize>) {
    let mut reader = BufReader::new(stream);
    loop {
        let req = match read_request(&mut reader).await {
            Some(r) => r,
            None => return,
        };
        hits.fetch_add(1, Ordering::SeqCst);
        let stream = reader.get_mut();
        let path_only = req.path.split('?').next().unwrap_or("/").to_string();
        match path_only.as_str() {
            "/hello" => {
                respond(
                    stream,
                    200,
                    "OK",
                    "application/json",
                    &[],
                    br#"{"message":"hello rapidon","n":42}"#,
                )
                .await;
            }
            "/echo" => {
                let payload = serde_json::json!({
                    "method": req.method,
                    "path": req.path,
                    "headers": req.headers,
                    "body": String::from_utf8_lossy(&req.body),
                });
                respond(
                    stream,
                    200,
                    "OK",
                    "application/json",
                    &[],
                    payload.to_string().as_bytes(),
                )
                .await;
            }
            "/set-cookie" => {
                respond(
                    stream,
                    200,
                    "OK",
                    "text/plain",
                    &[("Set-Cookie", "session=abc123; Path=/")],
                    b"cookie set",
                )
                .await;
            }
            "/cookie-echo" => {
                let cookie = req.headers.get("cookie").cloned().unwrap_or_default();
                respond(stream, 200, "OK", "text/plain", &[], cookie.as_bytes()).await;
            }
            "/gzip" => {
                let body = gzip_bytes(b"hello gzip world, hello gzip world");
                respond(
                    stream,
                    200,
                    "OK",
                    "text/plain",
                    &[("Content-Encoding", "gzip")],
                    &body,
                )
                .await;
            }
            "/brotli" => {
                let body = brotli_bytes(b"hello brotli world, hello brotli world");
                respond(
                    stream,
                    200,
                    "OK",
                    "text/plain",
                    &[("Content-Encoding", "br")],
                    &body,
                )
                .await;
            }
            "/zstd" => {
                let body = zstd_bytes(b"hello zstd world, hello zstd world");
                respond(
                    stream,
                    200,
                    "OK",
                    "text/plain",
                    &[("Content-Encoding", "zstd")],
                    &body,
                )
                .await;
            }
            "/deflate" => {
                let body = zlib_bytes(b"hello deflate world, hello deflate world");
                respond(
                    stream,
                    200,
                    "OK",
                    "text/plain",
                    &[("Content-Encoding", "deflate")],
                    &body,
                )
                .await;
            }
            "/slow" => {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                respond(stream, 200, "OK", "text/plain", &[], b"slow done").await;
            }
            "/stream" => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n";
                let _ = stream.write_all(head.as_bytes()).await;
                for chunk in ["chunk-1;", "chunk-2;", "chunk-3"] {
                    let _ = stream
                        .write_all(format!("{:x}\r\n{}\r\n", chunk.len(), chunk).as_bytes())
                        .await;
                    let _ = stream.flush().await;
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
                let _ = stream.flush().await;
            }
            "/redirect-loop" => {
                respond(
                    stream,
                    302,
                    "Found",
                    "text/plain",
                    &[("Location", "/redirect-loop")],
                    b"",
                )
                .await;
            }
            p if p.starts_with("/redirect/") => {
                let n: u32 = p.trim_start_matches("/redirect/").parse().unwrap_or(0);
                if n == 0 {
                    respond(stream, 200, "OK", "text/plain", &[], b"redirect done").await;
                } else {
                    let loc = format!("/redirect/{}", n - 1);
                    respond(
                        stream,
                        302,
                        "Found",
                        "text/plain",
                        &[("Location", &loc)],
                        b"",
                    )
                    .await;
                }
            }
            p if p.starts_with("/status/") => {
                let code: u16 = p.trim_start_matches("/status/").parse().unwrap_or(200);
                respond(stream, code, "Status", "text/plain", &[], b"status body").await;
            }
            _ => {
                respond(stream, 404, "Not Found", "text/plain", &[], b"not found").await;
            }
        }
        // HTTP/1.1 keep-alive: loop for the next request on this socket.
        if req
            .headers
            .get("connection")
            .map(|v| v.eq_ignore_ascii_case("close"))
            .unwrap_or(false)
        {
            return;
        }
    }
}
