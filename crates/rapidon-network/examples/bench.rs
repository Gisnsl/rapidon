//! Honest local throughput benchmark: concurrent GETs against a local
//! keep-alive HTTP server spawned by this example. No external
//! comparison is made or implied.
//!
//! Run: cargo run --release --example bench [total_requests] [concurrency]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Instant;

use rapidon_network::NetworkClient;

fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => continue,
            };
            let _ = stream.set_nodelay(true);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    // Read request head.
                    let mut content_length = 0usize;
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                        let l = line.trim_end();
                        if l.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = l.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_length = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if content_length > 0 {
                        let mut buf = vec![0u8; content_length];
                        if reader.read_exact(&mut buf).is_err() {
                            return;
                        }
                    }
                    let body = br#"{"message":"hello rapidon","n":42}"#;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let mut response = head.into_bytes();
                    response.extend_from_slice(body);
                    if stream.write_all(&response).is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let total: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(2000);
    let concurrency: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(50);
    let port = spawn_server();
    let url = format!("http://127.0.0.1:{port}/hello");
    let client = Arc::new(NetworkClient::with_defaults().unwrap());

    // Warm up (pool connections).
    for _ in 0..concurrency {
        let _ = client.get(&url).send().await.unwrap().bytes().await.unwrap();
    }

    let started = Instant::now();
    let mut handles = Vec::new();
    let per_task = total / concurrency;
    for _ in 0..concurrency {
        let client = client.clone();
        let url = url.clone();
        handles.push(tokio::spawn(async move {
            let mut ok = 0usize;
            for _ in 0..per_task {
                let resp = client.get(&url).send().await.unwrap();
                assert_eq!(resp.status().as_u16(), 200);
                let _ = resp.bytes().await.unwrap();
                ok += 1;
            }
            ok
        }));
    }
    let mut done = 0usize;
    for h in handles {
        done += h.await.unwrap();
    }
    let elapsed = started.elapsed();
    println!(
        "rapidon-network local bench: {done} requests, concurrency {concurrency}, \
         elapsed {:.3}s, {:.0} req/s, {:.2} ms/req avg",
        elapsed.as_secs_f64(),
        done as f64 / elapsed.as_secs_f64(),
        elapsed.as_secs_f64() * 1000.0 / done as f64,
    );
}
