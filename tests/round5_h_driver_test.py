#!/usr/bin/env python3
"""Round 5h (agent H) closure checks: <img> subresource load +
capture, download capture entries, modal alert click, hidden
element rect, BiDi network intercept pause/continue/fail/
provideResponse + setExtraHeaders + data collectors + user
contexts, Service Worker navigation interception + importScripts.

    cargo build --release -p rapidon-webdriver --no-default-features
    python3 tests/round5_h_driver_test.py [path-to-rapidon-driver]

Self-contained: spawns its own fixture HTTP server and the driver.
Every check is named; exit code is non-zero if any fails.
"""
import base64
import json
import os
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} {detail if not condition else ''}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


PNG_1X1 = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=")
SVG = b'<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><rect width="40" height="30"/></svg>'

PAGE = """<!doctype html><html><head><title>h</title></head><body>
<h1 id="h">round5h</h1>
<img id="img-svg" src="/assets/logo.svg">
<img id="img-png" src="/assets/pixel.png">
<img id="img-broken" src="/assets/missing.png">
<img id="img-srcset" srcset="/assets/small.png 100w, /assets/logo.svg 800w" sizes="100px">
<a id="download-link" href="/download/small.txt" download="small.txt">dl</a>
<div id="hidden-div" style="display:none;width:100px;height:20px">hidden</div>
<div id="hidden-parent" style="display:none"><span id="hidden-child">x</span></div>
<div id="hidden-attr" hidden>attr</div>
<input id="hidden-input" type="hidden">
<span id="visible-span">visible</span>
<button id="alert-btn" onclick="alert('Hello Alert');document.getElementById('result').textContent='alert done'">a</button>
<button id="confirm-btn" onclick="document.getElementById('result').textContent='confirm '+confirm('Sure?')">c</button>
<button id="prompt-btn" onclick="document.getElementById('result').textContent='prompt '+prompt('Name?','def')">p</button>
<div id="result"></div>
</body></html>"""

SW_LIB = "self.__swLibMarker = 'from-import';\n"
SW = """
importScripts('/sw-lib.js');
self.addEventListener('install', (e) => {
  e.waitUntil((async () => {
    const cache = await caches.open('shell-v1');
    await cache.put('/app', new Response(
      '<!doctype html><title>app</title><h1 id="h">cached shell ' +
      self.__swLibMarker + '</h1>',
      {headers: {'content-type': 'text/html'}}));
    await self.skipWaiting();
  })());
});
self.addEventListener('activate', (e) => { e.waitUntil(clients.claim()); });
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (url.pathname === '/app') {
    e.respondWith(caches.match('/app'));
  } else if (url.pathname === '/from-sw') {
    e.respondWith(new Response(
      '<!doctype html><title>sw</title><h1 id="h">served by sw ' +
      self.__swLibMarker + ' mode=' + e.request.mode + '</h1>',
      {headers: {'content-type': 'text/html'}}));
  }
});
"""


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, status, body, content_type="text/html", extra=None):
        if isinstance(body, str):
            body = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for key, value in (extra or {}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?")[0]
        if path in ("/", "/page"):
            self._send(200, PAGE)
        elif path == "/assets/logo.svg":
            self._send(200, SVG, "image/svg+xml")
        elif path in ("/assets/pixel.png", "/assets/small.png"):
            self._send(200, PNG_1X1, "image/png")
        elif path == "/assets/missing.png":
            self._send(404, "nope", "text/plain")
        elif path == "/download/small.txt":
            self._send(200, "hello download\n", "text/plain",
                       {"Content-Disposition": 'attachment; filename="small.txt"'})
        elif path == "/sw.js":
            self._send(200, SW, "text/javascript")
        elif path == "/sw-lib.js":
            self._send(200, SW_LIB, "text/javascript")
        elif path == "/app":
            self._send(200, "<!doctype html><title>app</title>"
                            "<h1 id=\"h\">network app</h1>")
        elif path == "/from-sw":
            self._send(200, "<!doctype html><title>net</title>"
                            "<h1 id=\"h\">network from-sw</h1>")
        elif path == "/api/data":
            self._send(200, json.dumps({
                "x-extra": self.headers.get("X-Extra", ""),
                "x-intercept": self.headers.get("X-Intercept", ""),
            }), "application/json")
        elif path == "/set-cookie":
            self._send(200, "<!doctype html><title>c</title>ok",
                       extra={"Set-Cookie": "who=default; Path=/"})
        elif path == "/cookie-echo":
            self._send(200, self.headers.get("Cookie", ""), "text/plain")
        else:
            self._send(404, "not found", "text/plain")


class Http:
    def __init__(self, base):
        self.base = base

    def __call__(self, method, path, body=None, timeout=30):
        req = urllib.request.Request(
            self.base + path, method=method,
            data=json.dumps(body or {}).encode() if method != "GET" else None,
            headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, json.load(resp)
        except urllib.error.HTTPError as exc:
            return exc.code, json.load(exc)


class Ws:
    """Minimal RFC 6455 client (masked frames), like round5_b."""

    def __init__(self, url):
        host_port, _, path = url.removeprefix("ws://").partition("/")
        host, _, port = host_port.partition(":")
        self.sock = socket.create_connection((host, int(port)), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((
            f"GET /{path} HTTP/1.1\r\nHost: {host_port}\r\n"
            "Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode())
        response = b""
        while b"\r\n\r\n" not in response:
            response += self.sock.recv(4096)
        head, _, rest = response.partition(b"\r\n\r\n")
        assert b" 101 " in head.split(b"\r\n")[0], head
        self.buffer = bytearray(rest)
        self.next_id = 0
        self.events = []
        self.responses = {}

    def _read_exact(self, count):
        while len(self.buffer) < count:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("ws closed")
            self.buffer.extend(chunk)
        out = bytes(self.buffer[:count])
        del self.buffer[:count]
        return out

    def _send(self, payload):
        mask = os.urandom(4)
        header = bytearray([0x81])
        if len(payload) < 126:
            header.append(0x80 | len(payload))
        elif len(payload) <= 0xFFFF:
            header.append(0x80 | 126)
            header.extend(struct.pack(">H", len(payload)))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack(">Q", len(payload)))
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(header) + mask + masked)

    def _recv_message(self, timeout=10):
        self.sock.settimeout(timeout)
        fragment = b""
        while True:
            header = self._read_exact(2)
            fin, opcode = header[0] & 0x80, header[0] & 0x0F
            length = header[1] & 0x7F
            if length == 126:
                length = struct.unpack(">H", self._read_exact(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", self._read_exact(8))[0]
            payload = self._read_exact(length) if length else b""
            if opcode == 0x8:
                raise ConnectionError("ws close frame")
            if opcode in (0x1, 0x0):
                fragment += payload
                if fin:
                    return json.loads(fragment.decode())

    def command(self, method, params=None, timeout=20):
        self.next_id += 1
        message_id = self.next_id
        self._send(json.dumps(
            {"id": message_id, "method": method, "params": params or {}}).encode())
        deadline = time.time() + timeout
        while time.time() < deadline:
            message = self._recv_message(timeout=max(1, deadline - time.time()))
            if message.get("type") == "event":
                self.events.append(message)
                continue
            if message.get("id") != message_id:
                self.responses[message.get("id")] = message
                continue
            return message
        raise TimeoutError(method)

    def send_only(self, method, params=None):
        self.next_id += 1
        message_id = self.next_id
        self._send(json.dumps(
            {"id": message_id, "method": method, "params": params or {}}).encode())
        return message_id

    def read_until(self, predicate, timeout=20):
        for message_id, message in list(self.responses.items()):
            if predicate(message):
                del self.responses[message_id]
                return message
        deadline = time.time() + timeout
        while time.time() < deadline:
            message = self._recv_message(
                timeout=max(0.2, deadline - time.time()))
            if message.get("type") == "event":
                self.events.append(message)
                if predicate(message):
                    self.events.remove(message)
                    return message
            elif predicate(message):
                return message
        raise TimeoutError("read_until")

    def wait_event(self, method, timeout=15, predicate=None):
        deadline = time.time() + timeout
        while time.time() < deadline:
            for event in self.events:
                if event.get("method") == method and (
                        predicate is None or predicate(event)):
                    self.events.remove(event)
                    return event
            try:
                message = self._recv_message(
                    timeout=max(0.2, deadline - time.time()))
            except (TimeoutError, socket.timeout):
                continue
            if message.get("type") == "event":
                self.events.append(message)
        raise TimeoutError(f"event {method}")


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release" / "rapidon-driver")
    fixture_port = free_port()
    driver_port = free_port()
    server = ThreadingHTTPServer(("127.0.0.1", fixture_port), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{fixture_port}"
    env = dict(os.environ)
    env.pop("DISPLAY", None)
    proc = subprocess.Popen(
        [driver, "--port", str(driver_port), "--allow-private-network"],
        env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    http = Http(f"http://127.0.0.1:{driver_port}")
    try:
        for _ in range(100):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)
        status, created = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"browserName": "rapidon",
                            "webSocketUrl": True,
                            "rapidon:options": {"captureNetwork": True}}}})
        assert status == 200, created
        session = created["value"]["sessionId"]
        caps = created["value"]["capabilities"]
        ws_url = caps.get("webSocketUrl")

        def wd(method, path, body=None, timeout=30):
            return http(method, f"/session/{session}{path}", body, timeout)

        def execute(script, args=None, timeout=30):
            status, value = wd("POST", "/execute/sync",
                               {"script": script, "args": args or []}, timeout)
            assert status == 200, value
            return value["value"]

        def find(css):
            status, value = wd("POST", "/element",
                               {"using": "css selector", "value": css})
            assert status == 200, value
            return next(iter(value["value"].values()))

        def capture():
            status, value = wd("GET", "/rapidon/network/requests")
            assert status == 200, value
            return value["value"]

        # ---- (1) img subresources load + capture ----
        status, _ = wd("POST", "/url", {"url": base + "/page"})
        check("goto page", status == 200)
        img_state = execute(
            "return ['img-svg','img-png','img-broken','img-srcset'].map(id => {"
            " const i = document.getElementById(id);"
            " return {id, complete: i.complete, naturalWidth: i.naturalWidth,"
            " naturalHeight: i.naturalHeight, currentSrc: i.currentSrc}; })")
        by_id = {item["id"]: item for item in img_state}
        check("img svg complete+natural size",
              by_id["img-svg"]["complete"] and by_id["img-svg"]["naturalWidth"] == 40
              and by_id["img-svg"]["naturalHeight"] == 30, str(by_id["img-svg"]))
        check("img png complete+natural size",
              by_id["img-png"]["complete"] and by_id["img-png"]["naturalWidth"] == 1,
              str(by_id["img-png"]))
        check("img broken complete zero width",
              by_id["img-broken"]["complete"] and by_id["img-broken"]["naturalWidth"] == 0,
              str(by_id["img-broken"]))
        check("img srcset picks candidate",
              by_id["img-srcset"]["complete"]
              and by_id["img-srcset"]["currentSrc"].endswith("/assets/small.png"),
              str(by_id["img-srcset"]))
        entries = capture()
        image_entries = [e for e in entries
                         if e.get("resourceType") == "Image"]
        image_urls = sorted(e["url"].rsplit("/", 1)[-1] for e in image_entries)
        check("capture has Image entries",
              image_urls == ["logo.svg", "missing.png", "pixel.png", "small.png"],
              str(image_urls))
        # load/error events on dynamically inserted images
        status, value = wd("POST", "/execute/async", {"script":
            "const cb = arguments[arguments.length - 1];"
            "const ok = new Image(); const bad = new Image();"
            "let seen = [];"
            "ok.onload = () => { seen.push('ok:' + ok.naturalWidth);"
            "  if (seen.length === 2) cb(seen.sort().join(',')); };"
            "bad.onerror = () => { seen.push('bad');"
            "  if (seen.length === 2) cb(seen.sort().join(',')); };"
            "ok.src = '/assets/pixel.png'; bad.src = '/assets/missing.png';"
            "setTimeout(() => cb('timeout:' + seen.join(',')), 5000);",
            "args": []}, timeout=15)
        check("dynamic img load/error events",
              status == 200 and value["value"] == "bad,ok:1", str(value))

        # ---- (2) download in capture ----
        before = len(capture())
        element = find("#download-link")
        status, _ = wd("POST", f"/element/{element}/click", {}, timeout=15)
        check("download click returns", status == 200)
        deadline = time.time() + 10
        downloads = []
        while time.time() < deadline:
            status, value = wd("GET", "/rapidon/downloads")
            downloads = value["value"].get("downloads", []) if status == 200 else []
            if downloads:
                break
            time.sleep(0.2)
        check("download recorded", bool(downloads)
              and downloads[-1].get("filename") == "small.txt", str(downloads))
        entries = capture()
        download_entries = [e for e in entries
                            if e.get("resourceType") == "Download"]
        check("download in capture entries",
              len(download_entries) == 1
              and download_entries[0]["url"].endswith("/download/small.txt"),
              str([(e.get("resourceType"), e["url"]) for e in entries[before:]]))
        status, value = wd("GET", "/rapidon/network/responses")
        download_responses = [e for e in value["value"]
                              if e.get("resourceType") == "Download"]
        check("download response status/body",
              bool(download_responses)
              and download_responses[0]["status"] == 200
              and "hello download" in (download_responses[0].get("body") or ""),
              str(download_responses))

        # ---- (4) hidden rect ----
        for css in ("#hidden-div", "#hidden-child", "#hidden-attr",
                    "#hidden-input"):
            element = find(css)
            status, value = wd("GET", f"/element/{element}/rect")
            rect = value["value"]
            check(f"hidden rect zero {css}",
                  rect["width"] == 0 and rect["height"] == 0, str(rect))
        element = find("#visible-span")
        status, value = wd("GET", f"/element/{element}/rect")
        check("visible inline rect non-zero",
              value["value"]["width"] > 0 and value["value"]["height"] > 0,
              str(value["value"]))

        # ---- (3) modal alert/confirm/prompt click no hang ----
        for button, kind, text, accept, expected in (
                ("#alert-btn", "alert", "Hello Alert", True, "alert done"),
                ("#confirm-btn", "confirm", "Sure?", True, "confirm true"),
                ("#prompt-btn", "prompt", "Name?", True, "prompt def")):
            element = find(button)
            started = time.time()
            status, _ = wd("POST", f"/element/{element}/click", {}, timeout=10)
            elapsed = time.time() - started
            check(f"{kind} click does not hang",
                  status == 200 and elapsed < 5, f"{status} {elapsed:.2f}s")
            status, value = wd("GET", "/alert/text")
            check(f"{kind} text", status == 200 and value["value"] == text,
                  str(value))
            status, _ = wd("POST", "/alert/accept" if accept else "/alert/dismiss", {})
            check(f"{kind} accept", status == 200)
            result = execute("return document.getElementById('result').textContent")
            check(f"{kind} page result", result == expected, str(result))

        # ---- (7) Service Worker navigation + importScripts ----
        status, value = wd("POST", "/execute/async", {"script":
            "const cb = arguments[arguments.length - 1];"
            "navigator.serviceWorker.register('/sw.js')"
            " .then(async (reg) => { await navigator.serviceWorker.ready;"
            "   cb('registered:' + reg.scope); })"
            " .catch((e) => cb('error:' + e.message));"
            "setTimeout(() => cb('timeout'), 8000);",
            "args": []}, timeout=15)
        check("sw register (importScripts evaluated)",
              status == 200 and str(value["value"]).startswith("registered:"),
              str(value))
        status, _ = wd("POST", "/url", {"url": base + "/from-sw"})
        title = execute("return document.getElementById('h').textContent")
        check("sw navigation interception respondWith",
              status == 200 and title == "served by sw from-import mode=navigate",
              str(title))
        status, _ = wd("POST", "/url", {"url": base + "/app"})
        title = execute("return document.getElementById('h').textContent")
        check("sw navigation cache-first app shell",
              status == 200 and title == "cached shell from-import", str(title))
        entries = capture()
        app_entries = [e for e in entries if e["url"].endswith("/app")]
        # Final-8: navigation requests are now recorded in the capture
        # even when a service worker serves them from cache (as in
        # Chrome DevTools). Assert exactly one such entry and that it
        # carries no network fetch evidence (no headers/body/status),
        # which is stronger than the old "no entry at all" check.
        check("sw cache navigation recorded without network fetch",
              len(app_entries) == 1
              and app_entries[0]["method"] == "GET"
              and app_entries[0]["resourceType"] == "Document"
              and app_entries[0]["headers"] == {}
              and app_entries[0]["body"] == ""
              and not app_entries[0].get("status"),
              str(app_entries))

        # ---- (6) BiDi ----
        check("bidi websocket url capability", bool(ws_url), str(caps))
        if ws_url:
            ws = Ws(ws_url)
            result = ws.command("session.subscribe", {"events": [
                "network.beforeRequestSent", "network.responseCompleted"]})
            check("bidi subscribe", "result" in result, str(result))
            tree = ws.command("browsingContext.getTree", {})["result"]
            context = tree["contexts"][0]["context"]

            # setExtraHeaders reaches fetch
            result = ws.command("network.setExtraHeaders", {"headers": [
                {"name": "X-Extra",
                 "value": {"type": "string", "value": "bidi-extra"}}]})
            check("bidi setExtraHeaders", "result" in result, str(result))
            fetched = execute(
                "return fetch('/api/data').then(r => r.json())"
                ".then(j => j['x-extra'])")
            # execute/sync may return promise result directly in rapidon
            if not isinstance(fetched, str):
                status, value = wd("POST", "/execute/async", {"script":
                    "const cb = arguments[arguments.length - 1];"
                    "fetch('/api/data').then(r => r.json())"
                    ".then(j => cb(j['x-extra']));", "args": []}, timeout=15)
                fetched = value["value"]
            check("extra header reaches fetch", fetched == "bidi-extra",
                  str(fetched))

            # data collector over capture
            collector = ws.command("network.addDataCollector", {
                "dataTypes": ["response"], "maxEncodedDataSize": 100000,
            })["result"]["collector"]
            check("bidi addDataCollector", bool(collector))
            ws.command("browsingContext.navigate",
                       {"context": context, "url": base + "/page",
                        "wait": "complete"})
            event = ws.wait_event(
                "network.responseCompleted",
                predicate=lambda e: e["params"]["request"]["url"].endswith("/page"))
            request_id = event["params"]["request"]["request"]
            data = ws.command("network.getData", {
                "collector": collector, "request": request_id,
                "dataType": "response"})["result"]
            body = base64.b64decode(data["bytes"]["value"]).decode(
                "utf-8", "replace")
            check("bidi getData response body", "round5h" in body, body[:80])
            ws.command("network.disownData", {
                "collector": collector, "request": request_id,
                "dataType": "response"})
            result = ws.command("network.getData", {
                "collector": collector, "request": request_id,
                "dataType": "response"})
            check("bidi disownData then getData errors", "error" in result,
                  str(result))
            result = ws.command("network.removeDataCollector",
                                {"collector": collector})
            check("bidi removeDataCollector", "result" in result, str(result))

            # intercept: provideResponse for navigation
            intercept = ws.command("network.addIntercept", {
                "phases": ["beforeRequestSent"],
                "urlPatterns": [{"type": "string", "pattern": "/intercepted"}],
            })["result"]["intercept"]
            check("bidi addIntercept", bool(intercept))
            nav_id = ws.send_only("browsingContext.navigate", {
                "context": context, "url": base + "/intercepted",
                "wait": "complete"})
            event = ws.read_until(
                lambda m: m.get("method") == "network.beforeRequestSent"
                and m["params"].get("isBlocked"))
            paused_id = event["params"]["request"]["request"]
            check("bidi intercept pauses navigation",
                  event["params"]["intercepts"] == [intercept], str(event))
            result = ws.command("network.provideResponse", {
                "request": paused_id, "statusCode": 200,
                "headers": [{"name": "content-type",
                             "value": {"type": "string",
                                       "value": "text/html"}}],
                "body": {"type": "string",
                         "value": "<!doctype html><title>i</title>"
                                  "<h1 id=\"h\">provided</h1>"}})
            check("bidi provideResponse", "result" in result, str(result))
            nav_response = ws.read_until(
                lambda m: m.get("id") == nav_id)
            check("intercepted navigation completes",
                  "result" in nav_response, str(nav_response))
            title = execute("return document.getElementById('h').textContent")
            check("provided response rendered", title == "provided", str(title))

            # intercept: continueRequest with modified header (fetch)
            ws.command("network.removeIntercept", {"intercept": intercept})
            intercept2 = ws.command("network.addIntercept", {
                "phases": ["beforeRequestSent"],
                "urlPatterns": [{"type": "pattern", "pathname": "/api/data"}],
            })["result"]["intercept"]
            fetch_result = {}

            def do_fetch():
                status, value = wd("POST", "/execute/async", {"script":
                    "const cb = arguments[arguments.length - 1];"
                    "fetch('/api/data').then(r => r.json())"
                    ".then(j => cb(j['x-intercept']))"
                    ".catch(e => cb('error:' + e.message));",
                    "args": []}, timeout=25)
                fetch_result["value"] = value.get("value")

            thread = threading.Thread(target=do_fetch)
            thread.start()
            event = ws.wait_event(
                "network.beforeRequestSent",
                predicate=lambda e: e["params"].get("isBlocked"))
            paused_id = event["params"]["request"]["request"]
            headers = [
                {"name": h["name"], "value": h["value"]}
                for h in event["params"]["request"]["headers"]]
            headers.append({"name": "X-Intercept",
                            "value": {"type": "string", "value": "yes"}})
            result = ws.command("network.continueRequest", {
                "request": paused_id, "headers": headers})
            check("bidi continueRequest", "result" in result, str(result))
            thread.join(timeout=25)
            check("continued request carries modified header",
                  fetch_result.get("value") == "yes", str(fetch_result))

            # intercept: failRequest
            fetch_result.clear()
            thread = threading.Thread(target=do_fetch)
            thread.start()
            event = ws.wait_event(
                "network.beforeRequestSent",
                predicate=lambda e: e["params"].get("isBlocked"))
            paused_id = event["params"]["request"]["request"]
            result = ws.command("network.failRequest",
                                {"request": paused_id})
            check("bidi failRequest", "result" in result, str(result))
            thread.join(timeout=25)
            check("failed request rejects fetch",
                  str(fetch_result.get("value", "")).startswith("error:"),
                  str(fetch_result))
            ws.command("network.removeIntercept", {"intercept": intercept2})
            # Response-phase pause (round 5k N2, updated 5m):
            # real fetch pauses, continueResponse overrides.
            ws.command("session.subscribe",
                       {"events": ["network.responseStarted"]})
            intercept3 = ws.command("network.addIntercept", {
                "phases": ["responseStarted"],
                "urlPatterns": [{"type": "pattern",
                                 "pathname": "/api/data"}],
            })["result"]["intercept"]
            check("bidi responseStarted addIntercept",
                  bool(intercept3), str(intercept3))
            fetch_result.clear()
            status_result = {}

            def do_fetch_status():
                status, value = wd("POST", "/execute/async", {"script":
                    "const cb = arguments[arguments.length - 1];"
                    "fetch('/api/data').then(async r => cb({"
                    "status: r.status,"
                    "modified: r.headers.get('x-modified')}))"
                    ".catch(e => cb({error: String(e)}));",
                    "args": []}, timeout=25)
                status_result["value"] = value.get("value")

            thread = threading.Thread(target=do_fetch_status)
            thread.start()
            event = ws.wait_event(
                "network.responseStarted",
                predicate=lambda e: e["params"].get("isBlocked"))
            check("bidi responseStarted blocked event",
                  event["params"]["response"]["status"] == 200
                  and event["params"].get("intercepts")
                  == [intercept3],
                  str(event))
            result = ws.command("network.continueResponse", {
                "request": event["params"]["request"]["request"],
                "statusCode": 299,
                "headers": [{"name": "x-modified",
                             "value": {"type": "string",
                                       "value": "yes"}},
                            {"name": "content-type",
                             "value": {"type": "string",
                                       "value":
                                       "application/json"}}]})
            check("bidi continueResponse", "result" in result,
                  str(result))
            thread.join(timeout=25)
            check("continued response seen by fetch",
                  status_result.get("value") == {"status": 299,
                                                 "modified": "yes"},
                  str(status_result))
            ws.command("network.removeIntercept",
                       {"intercept": intercept3})

            # user contexts isolation
            created_uc = ws.command("browser.createUserContext", {})["result"]
            user_context = created_uc["userContext"]
            check("bidi createUserContext", bool(user_context))
            contexts = ws.command("browser.getUserContexts", {})["result"]
            check("bidi getUserContexts lists both",
                  {c["userContext"] for c in contexts["userContexts"]}
                  == {"default", user_context}, str(contexts))
            # default context sets cookie
            ws.command("browsingContext.navigate", {
                "context": context, "url": base + "/set-cookie",
                "wait": "complete"})
            new_ctx = ws.command("browsingContext.create", {
                "type": "tab", "userContext": user_context})["result"]["context"]
            tree = ws.command("browsingContext.getTree", {})["result"]
            owners = {c["context"]: c["userContext"]
                      for c in tree["contexts"]}
            check("bidi context owner reported",
                  owners.get(new_ctx) == user_context, str(owners))
            ws.command("browsingContext.navigate", {
                "context": new_ctx, "url": base + "/cookie-echo",
                "wait": "complete"})
            # read body via script evaluate in that context
            evaluated = ws.command("script.evaluate", {
                "expression": "document.body.textContent",
                "target": {"context": new_ctx},
                "awaitPromise": False})["result"]
            cookie_text = evaluated["result"].get("value", "")
            check("user context cookie isolation",
                  "who=default" not in str(cookie_text), str(evaluated))
            result = ws.command("browser.removeUserContext",
                                {"userContext": user_context})
            check("bidi removeUserContext", "result" in result, str(result))
            contexts = ws.command("browser.getUserContexts", {})["result"]
            check("user context gone",
                  {c["userContext"] for c in contexts["userContexts"]}
                  == {"default"}, str(contexts))

        http("DELETE", f"/session/{session}")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        server.shutdown()
    failed = [name for name, ok, _ in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} passed")
    if failed:
        print("FAILED:", ", ".join(failed))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
