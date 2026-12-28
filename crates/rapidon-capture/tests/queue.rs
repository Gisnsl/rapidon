//! Round 5 (agent D): D17 lazy body loading / backpressure / event
//! queue. The sink is exercised through a real HTTP client against a
//! local origin, plus deterministic paused-worker overflow proofs.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rapidon_capture::{
    CaptureConfig, CaptureStore, LazyBody, OverflowPolicy, QueuedCaptureSink, SinkMode,
};
use rapidon_network::{
    ClientConfig, ExchangeObserver, ExchangeRecord, NetworkClient, RecordedRequest,
    RecordedResponse,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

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
                    let payload = format!("response for {path}").into_bytes();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                        payload.len()
                    );
                    let stream = reader.get_mut();
                    if stream.write_all(head.as_bytes()).await.is_err()
                        || stream.write_all(&payload).await.is_err()
                        || stream.flush().await.is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    addr
}

fn synthetic_record(n: usize) -> ExchangeRecord {
    ExchangeRecord {
        started_at_unix_ms: 1_700_000_000_000 + n as u64,
        duration: Duration::from_millis(1),
        request: RecordedRequest {
            method: "GET".into(),
            url: format!("http://example.test/item/{n}"),
            headers: Vec::new(),
            body: None,
            body_truncated: false,
        },
        response: Some(RecordedResponse {
            status: 200,
            http_version: "HTTP/1.1".into(),
            url: format!("http://example.test/item/{n}"),
            headers: vec![("content-type".into(), "text/plain".into())],
            body: Some(format!("body-{n}").into_bytes()),
            body_truncated: false,
            mime_type: Some("text/plain".into()),
        }),
        error: None,
    }
}

#[tokio::test]
async fn queued_sink_records_real_http_traffic() {
    let addr = spawn_origin().await;
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let sink = Arc::new(QueuedCaptureSink::new(
        store.clone(),
        16,
        OverflowPolicy::Reject,
        SinkMode::TryPush,
    ));
    let mut config = ClientConfig::default();
    config.observer = Some(sink.clone() as Arc<dyn ExchangeObserver>);
    let client = NetworkClient::new(config).unwrap();
    for i in 0..5 {
        let resp = client
            .get(format!("http://{addr}/item/{i}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let _ = resp.bytes().await.unwrap();
    }
    assert!(sink.flush(Duration::from_secs(5)), "sink drained");
    let stats = sink.stats();
    assert_eq!(stats.recorded, 5);
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.queue.dropped_newest + stats.queue.dropped_oldest, 0);
    assert_eq!(store.len(), 5);
    sink.shutdown();
}

#[test]
fn paused_sink_overflow_is_bounded_and_counted() {
    // Worker paused: capacity 3, DropNewest. 10 records in =>
    // exactly 3 queued, 7 counted drops, memory bounded by design.
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let sink = QueuedCaptureSink::paused(
        store.clone(),
        3,
        OverflowPolicy::DropNewest,
        SinkMode::TryPush,
    );
    for i in 0..10 {
        sink.on_exchange(synthetic_record(i));
    }
    let stats = sink.stats();
    assert_eq!(stats.queue.len, 3);
    assert_eq!(stats.queue.high_water, 3);
    assert_eq!(stats.queue.dropped_newest, 7);
    assert_eq!(stats.recorded, 0);
    assert_eq!(store.len(), 0);

    sink.resume();
    assert!(sink.flush(Duration::from_secs(5)));
    assert_eq!(sink.stats().recorded, 3);
    assert_eq!(store.len(), 3);
    // The first three survived (DropNewest), in order.
    let urls: Vec<String> = store.summaries().iter().map(|s| s.url.clone()).collect();
    assert_eq!(
        urls,
        [
            "http://example.test/item/0",
            "http://example.test/item/1",
            "http://example.test/item/2"
        ]
    );
    sink.shutdown();
}

#[test]
fn paused_sink_drop_oldest_keeps_newest() {
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let sink = QueuedCaptureSink::paused(
        store.clone(),
        2,
        OverflowPolicy::DropOldest,
        SinkMode::TryPush,
    );
    for i in 0..5 {
        sink.on_exchange(synthetic_record(i));
    }
    assert_eq!(sink.stats().queue.dropped_oldest, 3);
    sink.resume();
    assert!(sink.flush(Duration::from_secs(5)));
    let urls: Vec<String> = store.summaries().iter().map(|s| s.url.clone()).collect();
    assert_eq!(
        urls,
        ["http://example.test/item/3", "http://example.test/item/4"]
    );
    sink.shutdown();
}

#[test]
fn blocking_sink_applies_backpressure_to_producer() {
    // Capacity 1 + Reject + Blocking: the second record cannot be
    // queued until the worker resumes and drains the first, so the
    // producer thread measurably waits (backpressure), then both
    // records land — nothing dropped.
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let sink = Arc::new(QueuedCaptureSink::paused(
        store.clone(),
        1,
        OverflowPolicy::Reject,
        SinkMode::Blocking(Some(Duration::from_secs(5))),
    ));
    sink.on_exchange(synthetic_record(0)); // fills the queue
    let producer_sink = sink.clone();
    let producer = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        producer_sink.on_exchange(synthetic_record(1)); // blocks
        started.elapsed()
    });
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(store.len(), 0, "worker still paused");
    sink.resume();
    let waited = producer.join().unwrap();
    assert!(
        waited >= Duration::from_millis(80),
        "producer was backpressured, waited {waited:?}"
    );
    assert!(sink.flush(Duration::from_secs(5)));
    assert_eq!(store.len(), 2);
    assert_eq!(sink.stats().queue.rejected, 0);
    sink.shutdown();
}

#[tokio::test]
async fn lazy_summaries_and_body_on_demand() {
    let addr = spawn_origin().await;
    let store = Arc::new(CaptureStore::new(CaptureConfig::default()));
    let client =
        rapidon_capture::client_with_capture(ClientConfig::default(), store.clone()).unwrap();
    let resp = client
        .post(format!("http://{addr}/submit"))
        .text_body("request payload here")
        .send()
        .await
        .unwrap();
    let _ = resp.bytes().await.unwrap();

    // Summary carries metadata + sizes, no bodies.
    let summaries = store.summaries();
    assert_eq!(summaries.len(), 1);
    let summary = &summaries[0];
    assert_eq!(summary.method, "POST");
    assert_eq!(summary.status, Some(200));
    assert_eq!(summary.request_body_size, Some(20));
    assert_eq!(
        summary.response_body_size,
        Some("response for /submit".len())
    );
    assert!(!summary.request_body_truncated);
    assert_eq!(store.summary(summary.id).as_ref(), Some(summary));
    assert!(store.summary(999_999).is_none());

    // Bodies fetched individually, on demand.
    let request_body = store.request_body_of(summary.id).unwrap();
    assert_eq!(request_body.text_lossy(), "request payload here");
    let response_body = store.response_body_of(summary.id).unwrap();
    assert_eq!(response_body.text_lossy(), "response for /submit");
    assert!(store.response_body_of(999_999).is_none());
}

#[test]
fn lazy_body_materializes_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let body = LazyBody::new(Some(4), Some("text/plain".into()), move || {
        counter.fetch_add(1, Ordering::SeqCst);
        b"lazy".to_vec()
    });
    assert_eq!(body.size(), Some(4));
    assert!(!body.is_loaded());
    assert_eq!(body.load(), b"lazy");
    assert!(body.is_loaded());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
