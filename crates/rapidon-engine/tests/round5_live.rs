//! Round 5 live proofs against a local HTTP/WebSocket server:
//! request bodies in capture/interception, partitioned cookies,
//! bandwidth throttling, modal dialogs freezing JS, real
//! WebSocket capture, and service-worker registration/fetch/cache.
//! One test function: the engine holds one V8 isolate per process.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use rapidon_engine::{
    Browser, Cookie, EngineConfig, InterceptAction, InterceptRule, WaitStrategy,
};
use serde_json::{json, Value};

fn sha1(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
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
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn base64(input: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (n, v) = line.split_once(':')?;
        n.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn handle_ws(mut stream: std::net::TcpStream, headers: &str) {
    let key = header_value(headers, "sec-websocket-key").unwrap_or("");
    let accept = base64(&sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let protocol = header_value(headers, "sec-websocket-protocol")
        .map(|p| format!("\r\nSec-WebSocket-Protocol: {}", p.split(',').next().unwrap().trim()))
        .unwrap_or_default();
    let _ = write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}{protocol}\r\n\r\n"
    );
    let _ = stream.flush();
    loop {
        let mut head = [0u8; 2];
        if stream.read_exact(&mut head).is_err() {
            return;
        }
        let opcode = head[0] & 0x0f;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7f) as usize;
        if len == 126 {
            let mut b = [0u8; 2];
            if stream.read_exact(&mut b).is_err() {
                return;
            }
            len = u16::from_be_bytes(b) as usize;
        } else if len == 127 {
            let mut b = [0u8; 8];
            if stream.read_exact(&mut b).is_err() {
                return;
            }
            len = u64::from_be_bytes(b) as usize;
        }
        let mut mask = [0u8; 4];
        if masked && stream.read_exact(&mut mask).is_err() {
            return;
        }
        let mut payload = vec![0u8; len];
        if stream.read_exact(&mut payload).is_err() {
            return;
        }
        if masked {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        match opcode {
            1 | 2 => {
                let mut reply = if opcode == 1 {
                    format!("echo:{}", String::from_utf8_lossy(&payload)).into_bytes()
                } else {
                    let mut v = b"echo:".to_vec();
                    v.extend_from_slice(&payload);
                    v
                };
                let mut frame = vec![0x80 | opcode];
                if reply.len() < 126 {
                    frame.push(reply.len() as u8);
                } else {
                    frame.push(126);
                    frame.extend_from_slice(&(reply.len() as u16).to_be_bytes());
                }
                frame.append(&mut reply);
                if stream.write_all(&frame).is_err() {
                    return;
                }
                let _ = stream.flush();
            }
            8 => {
                let _ = stream.write_all(&[0x88, payload.len() as u8]);
                let _ = stream.write_all(&payload);
                let _ = stream.flush();
                return;
            }
            9 => {
                let mut frame = vec![0x8a, payload.len() as u8];
                frame.extend_from_slice(&payload);
                if stream.write_all(&frame).is_err() {
                    return;
                }
                let _ = stream.flush();
            }
            _ => {}
        }
    }
}

fn spawn_server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(end) =
                        request.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        break end + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&request[..header_end]).into_owned();
                let mut parts = headers.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                if path.starts_with("/ws") {
                    handle_ws(stream, &headers);
                    return;
                }
                let content_length: usize = header_value(&headers, "content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while request.len() < header_end + content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&chunk[..n]),
                    }
                }
                let body = request[header_end..]
                    .get(..content_length)
                    .unwrap_or(&[])
                    .to_vec();
                let (status, content_type, extra, payload): (u16, &str, String, Vec<u8>) =
                    if path == "/" || path.starts_with("/index") {
                        (
                            200,
                            "text/html",
                            String::new(),
                            b"<!doctype html><html><head><title>round5</title></head><body>hi</body></html>".to_vec(),
                        )
                    } else if path.starts_with("/echo") {
                        let extra_h = header_value(&headers, "x-extra").unwrap_or("-");
                        let cookie = header_value(&headers, "cookie").unwrap_or("-");
                        (
                            200,
                            "text/plain",
                            String::new(),
                            format!(
                                "{}|{}|x-extra={}|cookie={}",
                                method,
                                String::from_utf8_lossy(&body),
                                extra_h,
                                cookie
                            )
                            .into_bytes(),
                        )
                    } else if path.starts_with("/big") {
                        (200, "text/plain", String::new(), vec![b'x'; 20_000])
                    } else if path.starts_with("/sw.js") {
                        (
                            200,
                            "application/javascript",
                            String::new(),
                            br#"
self.addEventListener('install', (e) => { e.waitUntil(self.skipWaiting()); });
self.addEventListener('activate', (e) => { e.waitUntil(self.clients.claim()); });
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (url.pathname === '/sw-echo') {
    e.respondWith(new Response('from-sw:' + url.pathname, {status: 200, headers: {'content-type': 'text/plain'}}));
  } else if (url.pathname === '/cached-thing') {
    e.respondWith(caches.match(e.request).then((hit) => hit || fetch(e.request)));
  }
});
"#
                            .to_vec(),
                        )
                    } else if path.starts_with("/cached-thing") {
                        (200, "text/plain", String::new(), b"cached-body".to_vec())
                    } else {
                        (404, "text/plain", String::new(), b"not found".to_vec())
                    };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                    payload.len()
                );
                let _ = stream.write_all(&payload);
                let _ = stream.flush();
            });
        }
    });
    format!("http://{addr}")
}

async fn eval(page: &mut rapidon_engine::Page, script: &str) -> Value {
    page.execute_async(script, &json!([]), Duration::from_secs(15))
        .await
        .unwrap_or_else(|e| panic!("script failed: {e:?}\n{script}"))
}

#[tokio::test(flavor = "current_thread")]
async fn round5_live_features() {
    let base = spawn_server();
    let browser = Browser::launch(EngineConfig {
        allow_private_network: true,
        capture_network: true,
        unhandled_prompt_behavior: "dismiss and notify".to_string(),
        ..EngineConfig::default()
    })
    .unwrap();
    let mut page = browser.new_page();
    page.goto(&format!("{base}/"), None, WaitStrategy::Load)
        .await
        .unwrap();

    // -- Request body in capture + HAR --
    let out = eval(
        &mut page,
        "fetch('/echo', {method:'POST', headers:{'content-type':'text/plain'}, body:'hello-body'})
           .then(r => r.text()).then(t => arguments[arguments.length-1](t));",
    )
    .await;
    assert!(out.as_str().unwrap().contains("POST|hello-body"), "{out}");
    page.settle(300).await;
    let requests = browser.capture().requests_json();
    let echo = requests
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["url"].as_str().unwrap_or("").contains("/echo"))
        .expect("echo request captured")
        .clone();
    assert_eq!(echo["body"], json!("hello-body"), "{echo}");
    assert_eq!(echo["bodySize"], json!(10));
    let har = browser.capture().har_json().to_string();
    assert!(har.contains("hello-body"), "HAR postData missing body");

    // -- Interception sees the exact body --
    {
        let mut state = browser.intercept().lock().unwrap();
        state.add_rule(InterceptRule {
            id: String::new(),
            url_pattern: "*/echo*".to_string(),
            method: Some("POST".to_string()),
            resource_type: None,
            action: InterceptAction::Delay { delay_ms: 1 },
        });
    }
    page.set_interception_engine_enabled(true);
    let out = eval(
        &mut page,
        "fetch('/echo', {method:'POST', body:'intercept-me'})
           .then(r => r.text()).then(t => arguments[arguments.length-1](t));",
    )
    .await;
    assert!(out.as_str().unwrap().contains("intercept-me"), "{out}");
    {
        let state = browser.intercept().lock().unwrap();
        let entry = state
            .log
            .iter()
            .rev()
            .find(|e| e["url"].as_str().unwrap_or("").contains("/echo"))
            .expect("interception log entry")
            .clone();
        assert_eq!(entry["requestBodyKnown"], json!(true), "{entry}");
        assert_eq!(entry["requestBody"], json!("intercept-me"), "{entry}");
        assert_eq!(entry["requestBodySize"], json!(12));
    }
    page.set_interception_engine_enabled(false);
    browser.intercept().lock().unwrap().rules.clear();

    // -- Partitioned cookie: stored, listed, sent same-site --
    page.add_cookie(&Cookie {
        name: "chip".to_string(),
        value: "partitioned-value".to_string(),
        domain: "127.0.0.1".to_string(),
        path: "/".to_string(),
        secure: true,
        http_only: false,
        expiry: None,
        same_site: Some("None".to_string()),
        partitioned: true,
    })
    .unwrap();
    let cookies = page.cookies();
    assert!(
        cookies.iter().any(|c| c.name == "chip" && c.partitioned),
        "partitioned cookie not listed: {cookies:?}"
    );
    let out = eval(
        &mut page,
        "fetch('/echo').then(r => r.text()).then(t => arguments[arguments.length-1](t));",
    )
    .await;
    assert!(
        out.as_str().unwrap().contains("chip=partitioned-value"),
        "partitioned cookie not sent: {out}"
    );
    // Rejected without Secure/SameSite=None.
    assert!(page
        .add_cookie(&Cookie {
            name: "bad".to_string(),
            value: "x".to_string(),
            domain: "127.0.0.1".to_string(),
            path: "/".to_string(),
            secure: false,
            http_only: false,
            expiry: None,
            same_site: None,
            partitioned: true,
        })
        .is_err());

    // -- Bandwidth throttling: 20 KB at 20 KB/s takes ~1s --
    {
        let mut state = browser.intercept().lock().unwrap();
        state.download_bps = 20_000;
    }
    page.sync_network_conditions();
    let started = Instant::now();
    let out = eval(
        &mut page,
        "fetch('/big').then(r => r.text()).then(t => arguments[arguments.length-1](t.length));",
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(out, json!(20_000));
    assert!(
        elapsed >= Duration::from_millis(700),
        "download throttle did not pace: {elapsed:?}"
    );
    {
        let mut state = browser.intercept().lock().unwrap();
        state.download_bps = 0;
        state.upload_bps = 10_000;
    }
    page.sync_network_conditions();
    let started = Instant::now();
    let out = eval(
        &mut page,
        "fetch('/echo', {method:'POST', body:'x'.repeat(10000)})
           .then(r => r.text()).then(t => arguments[arguments.length-1](t.length));",
    )
    .await;
    let elapsed = started.elapsed();
    assert!(out.as_u64().unwrap() > 10_000, "{out}");
    assert!(
        elapsed >= Duration::from_millis(700),
        "upload throttle did not pace: {elapsed:?}"
    );
    browser.intercept().lock().unwrap().upload_bps = 0;
    page.sync_network_conditions();

    // -- Dialog freezes JS until resolved from another thread --
    let handle = browser.dialog_handle();
    let resolver = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            for _ in 0..200 {
                if let Some(dialog) = handle.pending() {
                    assert_eq!(dialog.kind, "prompt");
                    assert_eq!(dialog.message, "your name?");
                    // JS must still be frozen: nothing resolved yet.
                    std::thread::sleep(Duration::from_millis(150));
                    handle.send_text("ahmed").unwrap();
                    handle.accept().unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("dialog never became pending");
        })
    };
    let started = Instant::now();
    let out = page
        .execute_sync(
            "window.__order = ['before'];
             var answer = prompt('your name?', 'default');
             window.__order.push('after');
             return answer + '|' + window.__order.join(',');",
            &json!([]),
        )
        .await
        .unwrap();
    resolver.join().unwrap();
    assert_eq!(out, json!("ahmed|before,after"), "{out}");
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "dialog did not freeze JS"
    );

    // -- Real WebSocket + live capture --
    let ws_url = format!("{}/ws", base.replacen("http://", "ws://", 1));
    let script = format!(
        "var ws = new WebSocket({ws_url:?}, 'chat');
         var events = [];
         ws.onopen = () => {{ events.push('open:' + ws.protocol); ws.send('hello-ws'); }};
         ws.onmessage = (e) => {{
           events.push('message:' + e.data);
           ws.close(1000, 'done');
         }};
         ws.onerror = () => events.push('error');
         ws.onclose = (e) => {{
           events.push('close:' + e.code + ':' + e.reason + ':' + e.wasClean);
           arguments[arguments.length-1](events.join('|'));
         }};"
    );
    let out = eval(&mut page, &script).await;
    assert_eq!(
        out,
        json!("open:chat|message:echo:hello-ws|close:1000:done:true"),
        "{out}"
    );
    page.settle(300).await;
    let ws_json = browser.capture().websocket_json();
    let events = ws_json["events"].as_array().expect("ws events").clone();
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["kind"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        kinds,
        vec!["open", "message_sent", "message_received", "close"],
        "{ws_json}"
    );
    assert_eq!(events[0]["protocol"], json!("chat"));
    assert_eq!(events[3]["close_code"], json!(1000));

    // WebSocket to a dead port fails honestly (error + 1006).
    let out = eval(
        &mut page,
        "var ws = new WebSocket('ws://127.0.0.1:9/dead');
         var events = [];
         ws.onopen = () => events.push('open');
         ws.onerror = () => events.push('error');
         ws.onclose = (e) => {
           events.push('close:' + e.code + ':' + e.wasClean);
           arguments[arguments.length-1](events.join('|'));
         };",
    )
    .await;
    assert_eq!(out, json!("error|close:1006:false"), "{out}");

    // -- Service worker: register, activate, claim, fetch, cache --
    let out = eval(
        &mut page,
        "navigator.serviceWorker.register('/sw.js')
           .then(async (reg) => {
             const ready = await navigator.serviceWorker.ready;
             const controlled = !!navigator.serviceWorker.controller;
             const swText = await (await fetch('/sw-echo')).text();
             const cache = await caches.open('round5-cache');
             await cache.add('/cached-thing');
             const hit = await caches.match('/cached-thing');
             const cachedText = hit ? await hit.text() : 'miss';
             const viaSw = await (await fetch('/cached-thing')).text();
             arguments[arguments.length-1]([
               reg.scope.endsWith('/'),
               reg.active && reg.active.state,
               ready === reg,
               controlled,
               swText,
               cachedText,
               viaSw,
             ].join('|'));
           })
           .catch((e) => arguments[arguments.length-1]('error:' + e.message));",
    )
    .await;
    assert_eq!(
        out,
        json!("true|activated|true|true|from-sw:/sw-echo|cached-body|cached-body"),
        "{out}"
    );

    // Registration + cache survive navigation; controller restored.
    page.goto(&format!("{base}/index"), None, WaitStrategy::Load)
        .await
        .unwrap();
    let out = eval(
        &mut page,
        "(async () => {
           const regs = await navigator.serviceWorker.getRegistrations();
           const swText = await (await fetch('/sw-echo')).text();
           const hit = await caches.match('/cached-thing');
           arguments[arguments.length-1]([
             regs.length,
             !!navigator.serviceWorker.controller,
             swText,
             hit ? await hit.text() : 'miss',
           ].join('|'));
         })().catch((e) => arguments[arguments.length-1]('error:' + e.message));",
    )
    .await;
    assert_eq!(out, json!("1|true|from-sw:/sw-echo|cached-body"), "{out}");
}
