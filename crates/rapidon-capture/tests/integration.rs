use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rapidon_capture::{client_with_capture, CaptureConfig, CaptureFilter, CaptureStore};
use rapidon_network::ClientConfig;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Minimal keep-alive HTTP/1.1 origin for capture tests.
async fn spawn_origin() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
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
                    let stream = reader.get_mut();
                    let (status, ctype, payload, extra): (u16, &str, Vec<u8>, &str) =
                        if path.starts_with("/api/items") {
                            (
                                201,
                                "application/json",
                                br#"{"created":true}"#.to_vec(),
                                "Set-Cookie: sid=xyz; Path=/\r\n",
                            )
                        } else if path.starts_with("/big") {
                            (200, "text/plain", vec![b'x'; 5000], "")
                        } else {
                            (200, "text/html", b"<h1>hi</h1>".to_vec(), "")
                        };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n{extra}\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                    let _ = stream.flush().await;
                }
            });
        }
    });
    addr
}

#[tokio::test]
async fn captures_real_http_mode_requests() {
    let addr = spawn_origin().await;
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let client = client_with_capture(ClientConfig::default(), store.clone()).unwrap();

    let resp = client
        .get(format!("http://{addr}/page?lang=ar&n=2"))
        .header("x-test", "capture-me")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text().await.unwrap(), "<h1>hi</h1>");

    let resp = client
        .post(format!("http://{addr}/api/items"))
        .json(&serde_json::json!({"title": "hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 201);
    let _ = resp.bytes().await.unwrap();

    let entries = store.entries();
    assert_eq!(entries.len(), 2);

    let get = &entries[0];
    assert_eq!(get.request.method, "GET");
    assert!(get.request.url.contains("/page?lang=ar&n=2"));
    assert!(get
        .request
        .headers
        .iter()
        .any(|h| h.name == "x-test" && h.value == "capture-me"));
    let get_resp = get.response.as_ref().unwrap();
    assert_eq!(get_resp.status, 200);
    assert_eq!(get_resp.mime_type.as_deref(), Some("text/html"));
    assert_eq!(get_resp.body.as_ref().unwrap().text_lossy(), "<h1>hi</h1>");
    assert!(get.duration_ms >= 0.0);
    assert!(get.started_at_unix_ms > 0);

    let post = &entries[1];
    assert_eq!(post.request.method, "POST");
    let req_body = post.request.body.as_ref().unwrap();
    assert!(req_body.text_lossy().contains("\"title\":\"hello\""));
    assert_eq!(req_body.mime_type.as_deref(), Some("application/json"));
    assert_eq!(post.response.as_ref().unwrap().status, 201);
}

#[tokio::test]
async fn har_export_structure_is_valid() {
    let addr = spawn_origin().await;
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let client = client_with_capture(ClientConfig::default(), store.clone()).unwrap();
    let resp = client
        .post(format!("http://{addr}/api/items?src=test"))
        .json(&serde_json::json!({"title": "hello"}))
        .send()
        .await
        .unwrap();
    let _ = resp.bytes().await.unwrap();

    let har_text = store.export_har();
    let har: serde_json::Value = serde_json::from_str(&har_text).unwrap();
    let log = &har["log"];
    assert_eq!(log["version"], "1.2");
    assert_eq!(log["creator"]["name"], "RAPIDON");
    assert!(log["pages"].is_array());
    let entries = log["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    // startedDateTime is RFC3339 UTC
    let started = e["startedDateTime"].as_str().unwrap();
    assert!(started.ends_with('Z') && started.contains('T'), "{started}");
    assert!(e["time"].is_number());
    // Timing split is not measured by the network layer: -1 per
    // spec, total in `time`, explained in the entry comment.
    assert_eq!(e["timings"]["wait"], -1.0);
    assert_eq!(e["timings"]["send"], -1.0);
    assert!(e["comment"]
        .as_str()
        .unwrap()
        .contains("timing split not measured"));

    let req = &e["request"];
    assert_eq!(req["method"], "POST");
    assert!(req["url"].as_str().unwrap().contains("/api/items"));
    assert_eq!(req["httpVersion"], "HTTP/1.1");
    assert!(req["headers"].is_array());
    assert_eq!(req["queryString"][0]["name"], "src");
    assert_eq!(req["queryString"][0]["value"], "test");
    assert_eq!(req["postData"]["mimeType"], "application/json");
    assert!(req["postData"]["text"]
        .as_str()
        .unwrap()
        .contains("hello"));
    assert!(req["bodySize"].as_i64().unwrap() > 0);

    let resp = &e["response"];
    assert_eq!(resp["status"], 201);
    assert_eq!(resp["statusText"], "Created");
    assert_eq!(resp["content"]["mimeType"], "application/json");
    assert!(resp["content"]["text"]
        .as_str()
        .unwrap()
        .contains("created"));
    assert_eq!(resp["content"]["size"], resp["bodySize"]);
    // Set-Cookie parsed into HAR cookies
    assert_eq!(resp["cookies"][0]["name"], "sid");
    assert_eq!(resp["cookies"][0]["value"], "xyz");
    assert!(e["cache"].is_object());
}

#[tokio::test]
async fn body_limit_truncates_stored_body() {
    let addr = spawn_origin().await;
    let mut config = CaptureConfig::default();
    config.max_body_bytes = Some(100);
    let store = Arc::new(CaptureStore::new(config));
    let client = client_with_capture(ClientConfig::default(), store.clone()).unwrap();
    let resp = client.get(format!("http://{addr}/big")).send().await.unwrap();
    // Caller still receives the full 5000-byte body.
    assert_eq!(resp.bytes().await.unwrap().len(), 5000);
    let entries = store.entries();
    let body = entries[0].response.as_ref().unwrap().body.as_ref().unwrap();
    assert_eq!(body.stored_size, 100);
    assert!(body.truncated);
}

#[tokio::test]
async fn domain_filter_excludes_requests() {
    let addr = spawn_origin().await;
    let mut config = CaptureConfig::default();
    config.filter = CaptureFilter::new().exclude_domain("127.0.0.1");
    let store = Arc::new(CaptureStore::new(config));
    let client = client_with_capture(ClientConfig::default(), store.clone()).unwrap();
    let resp = client.get(format!("http://{addr}/page")).send().await.unwrap();
    let _ = resp.bytes().await.unwrap();
    assert_eq!(store.len(), 0, "excluded domain must not be captured");

    // Query-time filtering on a store that captured everything.
    let store2 = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let client2 = client_with_capture(ClientConfig::default(), store2.clone()).unwrap();
    for path in ["/page", "/api/items"] {
        let resp = client2
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();
        let _ = resp.bytes().await.unwrap();
    }
    assert_eq!(store2.len(), 2);
    let mut f = CaptureFilter::new();
    f.include_url_contains.push("/api/".to_string());
    let filtered = store2.query(&f);
    assert_eq!(filtered.len(), 1);
    assert!(filtered[0].request.url.contains("/api/items"));
    let har: serde_json::Value =
        serde_json::from_str(&store2.export_har_filtered(&f)).unwrap();
    assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn failed_request_is_captured_with_error() {
    // Nothing listening on this port.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let config = ClientConfig::default().timeout(Duration::from_secs(3));
    let client = client_with_capture(config, store.clone()).unwrap();
    let result = client
        .get(format!("http://127.0.0.1:{dead_port}/nope"))
        .send()
        .await;
    assert!(result.is_err());
    let entries = store.entries();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].response.is_none());
    assert!(entries[0].error.is_some());
    // HAR still exports, with status 0.
    let har: serde_json::Value = serde_json::from_str(&store.export_har()).unwrap();
    assert_eq!(har["log"]["entries"][0]["response"]["status"], 0);
}

#[tokio::test]
async fn status_filter_and_separate_body_limit_real_http() {
    let addr = spawn_origin().await;
    // Only 201 responses are recorded; response bodies capped at 5
    // bytes, request bodies dropped entirely.
    let config = CaptureConfig {
        filter: CaptureFilter::new().status_code(201),
        request_body_policy: rapidon_capture::BodyPolicy::Drop,
        response_body_policy: rapidon_capture::BodyPolicy::Limit(5),
        ..CaptureConfig::default()
    };
    let store = Arc::new(CaptureStore::new(config));
    let client = client_with_capture(ClientConfig::default(), store.clone()).unwrap();

    // 200 -> filtered out at record time.
    let resp = client.get(format!("http://{addr}/page")).send().await.unwrap();
    let _ = resp.bytes().await.unwrap();
    assert_eq!(store.len(), 0);

    // 201 -> recorded, with policies applied; caller gets full body.
    let resp = client
        .post(format!("http://{addr}/api/items"))
        .json(&serde_json::json!({"title": "hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.bytes().await.unwrap(), br#"{"created":true}"#.to_vec());
    assert_eq!(store.len(), 1);
    let e = &store.entries()[0];
    let req_body = e.request.body.as_ref().unwrap();
    assert!(req_body.dropped);
    assert_eq!(req_body.stored_size, 0);
    assert!(req_body.original_size.unwrap() > 0);
    let resp_body = e.response.as_ref().unwrap().body.as_ref().unwrap();
    assert_eq!(resp_body.stored_size, 5);
    assert!(resp_body.truncated);
    assert_eq!(resp_body.original_size, Some(16));

    // Streaming HAR export over the same store parses and matches.
    let mut buf: Vec<u8> = Vec::new();
    assert_eq!(store.export_har_to_writer(None, &mut buf).unwrap(), 1);
    let har: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(har["log"]["entries"][0]["response"]["status"], 201);
    assert_eq!(har["log"]["entries"][0]["response"]["bodySize"], 16);

    // HAR round-trip into a fresh store.
    let store2 = CaptureStore::new(CaptureConfig::default());
    assert_eq!(store2.import_har(&store.export_har()).unwrap(), 1);
    assert_eq!(store2.entries()[0].response.as_ref().unwrap().status, 201);
}
