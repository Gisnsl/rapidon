#!/usr/bin/env python3
"""Round 5k (agent K) closure checks: D10 measured dns/connect/
ssl/send timings, I8 DNS-rebinding + redirect-to-private SSRF
fixture, N2 BiDi responseStarted/authRequired interception +
continueResponse/continueWithAuth + cache behavior + CSP bypass
(+ screencast honest error on norender / frames on render),
N5 service-worker push/sync/periodic-sync/navigation preload/
POST navigation/persistent worker state, CDP Fetch pause.

    cargo build --release -p rapidon-webdriver --no-default-features
    python3 tests/round5_k_driver_test.py [path-to-rapidon-driver]

RAPIDON_EXPECT_RENDER=1 asserts screencast frames instead of the
norender honest error. Self-contained: fixture HTTP/HTTPS/proxy
servers + driver processes. Non-zero exit on any failure.
"""
import base64
import gzip
import hashlib
import json
import os
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from round5_h_driver_test import Http, Ws, free_port  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []
EXPECT_RENDER = os.environ.get("RAPIDON_EXPECT_RENDER") == "1"


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


HITS = {"private": 0, "api": 0, "preload": []}
PROXY_LOG = []

SW_K = """
self.__count = 0;
self.addEventListener('install', (e) => {
  e.waitUntil(self.skipWaiting());
});
self.addEventListener('activate', (e) => {
  e.waitUntil(clients.claim());
});
async function mark(name, value) {
  const cache = await caches.open('k-events');
  await cache.put('/' + name, new Response(value || '1'));
}
self.addEventListener('push', (e) => {
  e.waitUntil((async () => {
    await mark('push', e.data ? e.data.text() : '');
    await self.registration.showNotification('push-title',
      {body: e.data ? e.data.text() : '', tag: 'push-tag'});
  })());
});
self.addEventListener('sync', (e) => {
  e.waitUntil(mark('sync-' + e.tag));
});
self.addEventListener('periodicsync', (e) => {
  e.waitUntil(mark('periodic-' + e.tag));
});
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url);
  if (url.pathname === '/counter') {
    self.__count += 1;
    e.respondWith(new Response(String(self.__count),
      {headers: {'content-type': 'text/plain'}}));
  } else if (url.pathname === '/post-sw') {
    e.respondWith((async () => {
      const text = await e.request.text();
      return new Response(
        '<!doctype html><title>post</title><h1 id="h">sw-post:' +
        e.request.method + ':' + text + '</h1>',
        {headers: {'content-type': 'text/html'}});
    })());
  } else if (url.pathname === '/preload-page') {
    e.respondWith((async () => {
      const preloaded = await e.preloadResponse;
      if (preloaded) return preloaded;
      return new Response(
        '<!doctype html><title>p</title><h1 id="h">no-preload</h1>',
        {headers: {'content-type': 'text/html'}});
    })());
  }
});
"""

PAGE = """<!doctype html><html><head><title>k</title></head><body>
<h1 id="h">round5k</h1><div id="result"></div></body></html>"""

CSP_PAGE = """<!doctype html><html><head><title>csp</title></head><body>
<h1 id="h">csp</h1>
<script>window.__cspRan = 'inline-ran';</script>
<script src="/ext.js"></script>
</body></html>"""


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
        elif path == "/api/data":
            HITS["api"] += 1
            self._send(200, json.dumps({
                "cacheControl": self.headers.get("Cache-Control", ""),
                "ok": True,
            }), "application/json")
        elif path == "/gzip":
            body = gzip.compress(b"gzip-body-" + b"x" * 500)
            self._send(200, body, "text/plain",
                       {"Content-Encoding": "gzip"})
        elif path == "/deflate":
            body = zlib.compress(b"deflate-body-" + b"y" * 500)
            self._send(200, body, "text/plain",
                       {"Content-Encoding": "deflate"})
        elif path == "/auth-basic":
            auth = self.headers.get("Authorization", "")
            want = "Basic " + base64.b64encode(
                b"alice:secret").decode()
            if auth == want:
                self._send(200, "basic-ok", "text/plain")
            else:
                self._send(401, "auth required", "text/plain", {
                    "WWW-Authenticate": 'Basic realm="k-basic"'})
        elif path == "/auth-digest":
            auth = self.headers.get("Authorization", "")
            nonce = "k-nonce-123"
            realm = "k-digest"
            ok = False
            if auth.startswith("Digest "):
                params = {}
                for part in auth[7:].split(","):
                    if "=" in part:
                        k, v = part.strip().split("=", 1)
                        params[k] = v.strip().strip('"')
                ha1 = hashlib.md5(
                    f"bob:{realm}:hunter2".encode()).hexdigest()
                ha2 = hashlib.md5(
                    f"GET:{params.get('uri', '')}".encode()).hexdigest()
                if params.get("qop"):
                    want = hashlib.md5(
                        f"{ha1}:{nonce}:{params.get('nc')}:"
                        f"{params.get('cnonce')}:{params.get('qop')}:"
                        f"{ha2}".encode()).hexdigest()
                else:
                    want = hashlib.md5(
                        f"{ha1}:{nonce}:{ha2}".encode()).hexdigest()
                ok = params.get("response") == want
            if ok:
                self._send(200, "digest-ok", "text/plain")
            else:
                self._send(401, "auth required", "text/plain", {
                    "WWW-Authenticate":
                        f'Digest realm="{realm}", nonce="{nonce}", '
                        f'qop="auth", algorithm=MD5'})
        elif path == "/csp":
            self._send(200, CSP_PAGE, extra={
                "Content-Security-Policy": "script-src 'none'"})
        elif path == "/csp-self":
            self._send(200, CSP_PAGE, extra={
                "Content-Security-Policy": "script-src 'self'"})
        elif path == "/ext.js":
            self._send(200, "window.__extRan = 'ext-ran';",
                       "text/javascript")
        elif path == "/sw-k.js":
            self._send(200, SW_K, "text/javascript")
        elif path == "/preload-page":
            header = self.headers.get(
                "Service-Worker-Navigation-Preload", "")
            HITS["preload"].append(header)
            self._send(200, "<!doctype html><title>p</title>"
                            f"<h1 id=\"h\">preload:{header}</h1>")
        elif path == "/private":
            HITS["private"] += 1
            self._send(200, "private-secret", "text/plain")
        elif path == "/redirect-private":
            port = self.server.server_address[1]
            self._send(302, "", "text/plain", {
                "Location": f"http://127.0.0.1:{port}/private"})
        elif path == "/redirect-api":
            self._send(302, "", "text/plain",
                       {"Location": "/api/data"})
        else:
            self._send(404, "not found", "text/plain")

    def do_POST(self):
        path = self.path.split("?")[0]
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        if path == "/post-echo":
            self._send(200, "echo:" + body.decode(), "text/plain")
        elif path == "/post-sw":
            self._send(200, "<!doctype html><title>net</title>"
                            "<h1 id=\"h\">network-post</h1>")
        else:
            self._send(404, "not found", "text/plain")


class ProxyHandler(BaseHTTPRequestHandler):
    """Recording forward proxy: public.test maps to the fixture,
    everything else is refused and logged."""

    fixture_port = 0

    def log_message(self, *args):
        pass

    def do_GET(self):
        PROXY_LOG.append(self.path)
        # Absolute-form: http://public.test/path
        rest = self.path.split("://", 1)[-1]
        host, _, path = rest.partition("/")
        if host.startswith("public.test"):
            import http.client
            conn = http.client.HTTPConnection(
                "127.0.0.1", self.fixture_port, timeout=10)
            conn.request("GET", "/" + path)
            resp = conn.getresponse()
            body = resp.read()
            self.send_response(resp.status)
            for key, value in resp.getheaders():
                if key.lower() not in ("transfer-encoding",
                                       "connection"):
                    self.send_header(key, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            conn.close()
        else:
            body = b"proxy refused"
            self.send_response(502)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)


class Driver:
    def __init__(self, binary, allow_private=True, env_extra=None):
        self.port = free_port()
        self.http = Http(f"http://127.0.0.1:{self.port}")
        env = dict(os.environ)
        env.pop("DISPLAY", None)
        env.update(env_extra or {})
        args = [binary, "--port", str(self.port)]
        if allow_private:
            args.append("--allow-private-network")
        self.proc = subprocess.Popen(
            args, env=env, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL)
        for _ in range(100):
            try:
                status, _ = self.http("GET", "/status")
                if status == 200:
                    return
            except Exception:
                time.sleep(0.1)
        raise RuntimeError("driver did not start")

    def session(self, options=None):
        caps = {"browserName": "rapidon", "webSocketUrl": True,
                "rapidon:options": {"captureNetwork": True,
                                    **(options or {})}}
        status, created = self.http(
            "POST", "/session",
            {"capabilities": {"alwaysMatch": caps}})
        assert status == 200, created
        return created["value"]["sessionId"], created["value"]["capabilities"]

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


class Session:
    def __init__(self, driver, options=None):
        self.driver = driver
        self.id, self.caps = driver.session(options)

    def wd(self, method, path, body=None, timeout=30):
        return self.driver.http(
            method, f"/session/{self.id}{path}", body, timeout)

    def goto(self, url, timeout=30):
        return self.wd("POST", "/url", {"url": url}, timeout)

    def execute(self, script, args=None, timeout=30):
        status, value = self.wd(
            "POST", "/execute/sync",
            {"script": script, "args": args or []}, timeout)
        assert status == 200, value
        return value["value"]

    def execute_async(self, script, timeout=30):
        status, value = self.wd(
            "POST", "/execute/async",
            {"script": script, "args": []}, timeout)
        assert status == 200, value
        return value["value"]

    def capture(self):
        status, value = self.wd("GET", "/rapidon/network/requests")
        assert status == 200, value
        return value["value"]

    def delete(self):
        self.wd("DELETE", "")

def timings_ok(entry):
    t = entry.get("timings") or {}
    keys = ["dnsMs", "connectMs", "sslMs", "sendMs", "waitMs",
            "receiveMs", "totalMs"]
    return all(t.get(k) is not None and t[k] >= 0 for k in keys), t


class CdpWs(Ws):
    """Ws (round5_h) classifies events by BiDi type=="event"; CDP
    events carry method without id/type, so classify those too."""

    def _is_event(self, message):
        return message.get("type") == "event" or (
            "method" in message and "id" not in message)

    def command(self, method, params=None, timeout=20):
        self.next_id += 1
        message_id = self.next_id
        self._send(json.dumps(
            {"id": message_id, "method": method,
             "params": params or {}}).encode())
        deadline = time.time() + timeout
        while time.time() < deadline:
            message = self._recv_message(
                timeout=max(1, deadline - time.time()))
            if self._is_event(message):
                self.events.append(message)
                continue
            if message.get("id") != message_id:
                self.responses[message.get("id")] = message
                continue
            return message
        raise TimeoutError(method)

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
            if self._is_event(message):
                self.events.append(message)
        raise TimeoutError(f"event {method}")


def main():
    binary = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release" / "rapidon-driver")
    fixture_port = free_port()
    server = ThreadingHTTPServer(("127.0.0.1", fixture_port), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{fixture_port}"

    # HTTPS fixture with a local CA (openssl), like round5_f.
    tmp = tempfile.mkdtemp(prefix="rapidon-k-")
    https_base = None
    ca_file = None
    try:
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048",
             "-keyout", f"{tmp}/ca.key", "-out", f"{tmp}/ca.pem",
             "-days", "2", "-nodes", "-subj", "/CN=rapidon-k-ca"],
            check=True, capture_output=True)
        subprocess.run(
            ["openssl", "req", "-newkey", "rsa:2048",
             "-keyout", f"{tmp}/leaf.key", "-out", f"{tmp}/leaf.csr",
             "-nodes", "-subj", "/CN=127.0.0.1"],
            check=True, capture_output=True)
        Path(f"{tmp}/ext.cnf").write_text(
            "subjectAltName=IP:127.0.0.1,DNS:localhost\n")
        subprocess.run(
            ["openssl", "x509", "-req", "-in", f"{tmp}/leaf.csr",
             "-CA", f"{tmp}/ca.pem", "-CAkey", f"{tmp}/ca.key",
             "-CAcreateserial", "-out", f"{tmp}/leaf.pem",
             "-days", "2", "-extfile", f"{tmp}/ext.cnf"],
            check=True, capture_output=True)
        https_port = free_port()
        https_server = ThreadingHTTPServer(
            ("127.0.0.1", https_port), Fixture)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(f"{tmp}/leaf.pem", f"{tmp}/leaf.key")
        https_server.socket = context.wrap_socket(
            https_server.socket, server_side=True)
        threading.Thread(
            target=https_server.serve_forever, daemon=True).start()
        https_base = f"https://127.0.0.1:{https_port}"
        ca_file = f"{tmp}/ca.pem"
    except Exception as exc:  # openssl missing: declared, not faked
        print(f"HTTPS fixture unavailable: {exc}")

    env_extra = {"SSL_CERT_FILE": ca_file} if ca_file else {}
    driver = Driver(binary, env_extra=env_extra)
    try:
        session = Session(driver)
        ws = Ws(session.caps["webSocketUrl"])
        context_id = None

        def bidi(method, params=None, timeout=20):
            message = ws.command(method, params or {}, timeout)
            return message

        def bidi_ok(method, params=None, timeout=20):
            message = bidi(method, params, timeout)
            assert message.get("type") == "success", (method, message)
            return message["result"]

        tree = bidi_ok("browsingContext.getTree")
        context_id = tree["contexts"][0]["context"]
        bidi_ok("session.subscribe", {"events": [
            "network.responseStarted", "network.authRequired",
            "network.beforeRequestSent",
            "browsingContext.screencastFrame"]})

        # ---- D10: measured phases, navigation + fetch ----
        status, _ = session.goto(base + "/page")
        check("D10 goto http page", status == 200)
        entries = [e for e in session.capture()
                   if e["url"].endswith("/page")]
        ok, t = timings_ok(entries[-1]) if entries else (False, {})
        check("D10 navigation timings all measured", ok, str(t))
        check("D10 http ssl is 0, dns 0 for IP literal",
              t.get("sslMs") == 0 and t.get("dnsMs") == 0, str(t))
        check("D10 phases sum within total+blocked slack",
              t and (t["dnsMs"] + t["connectMs"] + t["sendMs"]
                     + t["waitMs"] + t["receiveMs"]
                     <= t["totalMs"] + 50), str(t))

        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api/data').then(r => r.text())"
            ".then(t => cb(t)).catch(e => cb('ERR ' + e));")
        check("D10 fetch works", '"ok": true' in result, result)
        entries = [e for e in session.capture()
                   if e["url"].endswith("/api/data")]
        ok, t = timings_ok(entries[-1]) if entries else (False, {})
        check("D10 fetch timings all measured", ok, str(t))

        # Compression still decoded through timed transport.
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "Promise.all(['/gzip','/deflate'].map(u =>"
            " fetch(u).then(r => r.text())))"
            ".then(([g, d]) => cb(g.slice(0, 9) + '|' + g.length"
            " + '|' + d.slice(0, 12) + '|' + d.length))"
            ".catch(e => cb('ERR ' + e));")
        check("D10 gzip+deflate decoded",
              result == "gzip-body|510|deflate-body|513", result)

        if https_base:
            status, _ = session.goto(https_base + "/page")
            check("D10 goto https page (private CA)", status == 200)
            entries = [e for e in session.capture()
                       if e["url"].startswith("https://")]
            ok, t = timings_ok(entries[-1]) if entries else (False, {})
            check("D10 https timings all measured", ok, str(t))
            check("D10 https ssl>0 and connect>=ssl",
                  t.get("sslMs", 0) > 0
                  and t.get("connectMs", 0) >= t.get("sslMs", 0),
                  str(t))
            session.goto(base + "/page")
        else:
            check("D10 https fixture available", False,
                  "openssl fixture failed")

        # HAR carries the split (not -1) for direct requests.
        status, value = session.wd("GET", "/rapidon/network/har")
        har = value.get("value", value) if status == 200 else {}
        har_entries = har.get("log", {}).get("entries", [])
        direct = [e for e in har_entries
                  if e["request"]["url"].endswith("/page")]
        ht = direct[-1]["timings"] if direct else {}
        check("D10 HAR dns/connect/ssl/send not -1",
              ht.get("dns", -1) >= 0 and ht.get("connect", -1) >= 0
              and ht.get("ssl", -1) >= 0 and ht.get("send", -1) >= 0,
              str(ht))

        # ---- N2: responseStarted pause + continueResponse ----
        intercept = bidi_ok("network.addIntercept", {
            "phases": ["responseStarted"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/api/data"}]})["intercept"]
        fetch_result = {}

        def run_fetch(path, key):
            fetch_result[key] = session.execute_async(
                "const cb = arguments[arguments.length - 1];"
                f"fetch('{path}').then(async r => cb({{"
                "status: r.status,"
                "modified: r.headers.get('x-modified'),"
                "body: await r.text()}))"
                ".catch(e => cb({error: String(e)}));",
                timeout=25)

        thread = threading.Thread(
            target=run_fetch, args=("/api/data", "resp"), daemon=True)
        thread.start()
        event = ws.wait_event(
            "network.responseStarted", timeout=15,
            predicate=lambda e: e["params"].get("isBlocked"))
        params = event["params"]
        check("N2 responseStarted blocked event",
              params["response"]["status"] == 200
              and params["intercepts"] == [intercept], str(params))
        bidi_ok("network.continueResponse", {
            "request": params["request"]["request"],
            "statusCode": 299,
            "headers": [{"name": "x-modified",
                         "value": {"type": "string",
                                   "value": "yes"}},
                        {"name": "content-type",
                         "value": {"type": "string",
                                   "value": "application/json"}}]})
        thread.join(timeout=20)
        got = fetch_result.get("resp") or {}
        check("N2 continueResponse status/header seen by page",
              got.get("status") == 299 and got.get("modified") == "yes",
              str(got))
        bidi_ok("network.removeIntercept", {"intercept": intercept})

        # provideResponse at response phase replaces the response.
        intercept = bidi_ok("network.addIntercept", {
            "phases": ["responseStarted"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/api/data"}]})["intercept"]
        thread = threading.Thread(
            target=run_fetch, args=("/api/data", "provide"),
            daemon=True)
        thread.start()
        event = ws.wait_event(
            "network.responseStarted", timeout=15,
            predicate=lambda e: e["params"].get("isBlocked"))
        bidi_ok("network.provideResponse", {
            "request": event["params"]["request"]["request"],
            "statusCode": 201,
            "headers": [{"name": "content-type",
                         "value": {"type": "string",
                                   "value": "text/plain"}}],
            "body": {"type": "string", "value": "provided-body"}})
        thread.join(timeout=20)
        got = fetch_result.get("provide") or {}
        check("N2 provideResponse at response phase",
              got.get("status") == 201
              and got.get("body") == "provided-body", str(got))
        bidi_ok("network.removeIntercept", {"intercept": intercept})

        # ---- N2: authRequired Basic + Digest + cancel ----
        intercept = bidi_ok("network.addIntercept", {
            "phases": ["authRequired"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/auth-"}]})["intercept"]
        thread = threading.Thread(
            target=run_fetch, args=("/auth-basic", "basic"),
            daemon=True)
        thread.start()
        event = ws.wait_event("network.authRequired", timeout=15)
        check("N2 authRequired event (basic)",
              event["params"]["authChallenges"][0]["scheme"] == "basic"
              and event["params"]["isBlocked"], str(event["params"]))
        bidi_ok("network.continueWithAuth", {
            "request": event["params"]["request"]["request"],
            "action": "provideCredentials",
            "credentials": {"type": "password",
                            "username": "alice",
                            "password": "secret"}})
        thread.join(timeout=20)
        got = fetch_result.get("basic") or {}
        check("N2 continueWithAuth Basic 200",
              got.get("status") == 200 and got.get("body") == "basic-ok",
              str(got))

        thread = threading.Thread(
            target=run_fetch, args=("/auth-digest", "digest"),
            daemon=True)
        thread.start()
        event = ws.wait_event("network.authRequired", timeout=15)
        check("N2 authRequired event (digest)",
              event["params"]["authChallenges"][0]["scheme"] == "digest",
              str(event["params"]))
        bidi_ok("network.continueWithAuth", {
            "request": event["params"]["request"]["request"],
            "action": "provideCredentials",
            "credentials": {"type": "password",
                            "username": "bob",
                            "password": "hunter2"}})
        thread.join(timeout=20)
        got = fetch_result.get("digest") or {}
        check("N2 continueWithAuth Digest 200",
              got.get("status") == 200
              and got.get("body") == "digest-ok", str(got))

        thread = threading.Thread(
            target=run_fetch, args=("/auth-basic", "cancel"),
            daemon=True)
        thread.start()
        event = ws.wait_event("network.authRequired", timeout=15)
        bidi_ok("network.continueWithAuth", {
            "request": event["params"]["request"]["request"],
            "action": "cancel"})
        thread.join(timeout=20)
        got = fetch_result.get("cancel") or {}
        check("N2 continueWithAuth cancel delivers 401",
              got.get("status") == 401, str(got))
        bidi_ok("network.removeIntercept", {"intercept": intercept})

        # Navigation auth: continueWithAuth on a document load.
        intercept = bidi_ok("network.addIntercept", {
            "phases": ["authRequired"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/auth-basic"}]})["intercept"]
        nav_result = {}

        def run_nav():
            nav_result["status"], _ = session.goto(
                base + "/auth-basic", timeout=25)

        thread = threading.Thread(target=run_nav, daemon=True)
        thread.start()
        event = ws.wait_event("network.authRequired", timeout=15)
        bidi_ok("network.continueWithAuth", {
            "request": event["params"]["request"]["request"],
            "action": "provideCredentials",
            "credentials": {"type": "password",
                            "username": "alice",
                            "password": "secret"}})
        thread.join(timeout=20)
        text = session.execute("return document.body.textContent;")
        check("N2 navigation authRequired + credentials",
              nav_result.get("status") == 200 and "basic-ok" in text,
              f"{nav_result} {text!r}")
        bidi_ok("network.removeIntercept", {"intercept": intercept})
        session.goto(base + "/page")

        # ---- N2: cache behavior ----
        bidi_ok("network.setCacheBehavior",
                {"cacheBehavior": "bypass"})
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api/data').then(r => r.json())"
            ".then(j => cb(j.cacheControl))"
            ".catch(e => cb('ERR ' + e));")
        check("N2 setCacheBehavior bypass sends no-cache",
              result == "no-cache", result)
        bidi_ok("network.setCacheBehavior",
                {"cacheBehavior": "default"})
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api/data').then(r => r.json())"
            ".then(j => cb(j.cacheControl))"
            ".catch(e => cb('ERR ' + e));")
        check("N2 setCacheBehavior default restores",
              result == "", result)

        # ---- N2: CSP gate + bypass ----
        session.goto(base + "/csp")
        ran = session.execute(
            "return [window.__cspRan || null, window.__extRan || null];")
        check("N2 CSP script-src 'none' blocks inline+external",
              ran == [None, None], str(ran))
        bidi_ok("browsingContext.setBypassCSP", {"bypass": True})
        session.goto(base + "/csp")
        ran = session.execute(
            "return [window.__cspRan || null, window.__extRan || null];")
        check("N2 setBypassCSP true lets scripts run",
              ran == ["inline-ran", "ext-ran"], str(ran))
        bidi_ok("browsingContext.setBypassCSP", {"bypass": False})
        session.goto(base + "/csp-self")
        ran = session.execute(
            "return [window.__cspRan || null, window.__extRan || null];")
        check("N2 CSP script-src 'self' blocks inline, allows ext",
              ran == [None, "ext-ran"], str(ran))
        session.goto(base + "/page")

        # ---- N2: screencast ----
        if EXPECT_RENDER:
            cast = bidi_ok("browsingContext.startScreencast",
                           {"context": context_id})
            frame_event = ws.wait_event(
                "browsingContext.screencastFrame", timeout=15)
            frame = frame_event["params"]["frame"]
            check("N2 screencast frame is PNG",
                  base64.b64decode(frame)[:8]
                  == b"\x89PNG\r\n\x1a\n", frame[:40])
            session.execute(
                "document.body.style.background = '#123456';"
                "document.getElementById('h').textContent = 'changed';"
                "return true;")
            frame2 = ws.wait_event(
                "browsingContext.screencastFrame", timeout=15)
            check("N2 screencast second frame on change",
                  frame2["params"]["frame"] != frame, "")
            bidi_ok("browsingContext.stopScreencast",
                    {"screencast": cast["screencast"]})
        else:
            message = bidi("browsingContext.startScreencast",
                           {"context": context_id})
            check("N2 screencast norender honest error",
                  message.get("type") == "error"
                  and "render" in json.dumps(message).lower(),
                  str(message))

        # ---- N5: service worker push/sync/periodic/preload/
        # POST navigation/persistent state ----
        session.goto(base + "/page")
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const reg = await navigator.serviceWorker.register("
            "   '/sw-k.js', {scope: '/'});"
            " await navigator.serviceWorker.ready;"
            " const sub = await reg.pushManager.subscribe("
            "   {userVisibleOnly: true});"
            " const again = await reg.pushManager.getSubscription();"
            " await reg.navigationPreload.enable();"
            " await reg.navigationPreload.setHeaderValue('k-preload');"
            " const preload = await reg.navigationPreload.getState();"
            " cb({endpoint: sub.endpoint,"
            "     p256dh: sub.toJSON().keys.p256dh.length,"
            "     auth: sub.toJSON().keys.auth.length,"
            "     same: again && again.endpoint === sub.endpoint,"
            "     preload});"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("N5 pushManager.subscribe local subscription",
              isinstance(result, dict)
              and str(result.get("endpoint", "")).startswith(
                  "https://push.rapidon.invalid/subscriptions/")
              and result.get("p256dh", 0) > 40
              and result.get("auth", 0) > 10
              and result.get("same") is True, str(result))
        check("N5 navigationPreload enable+header+getState",
              isinstance(result, dict)
              and result.get("preload") == {
                  "enabled": True, "headerValue": "k-preload"},
              str(result))

        # Push delivery through CDP ServiceWorker.deliverPushMessage.
        cdp = CdpWs(session.caps["rapidon:cdpUrl"])

        def cdp_call(method, params=None, timeout=20):
            message = cdp.command(method, params or {}, timeout)
            return message

        message = cdp_call("ServiceWorker.deliverPushMessage", {
            "origin": base, "registrationId": base + "/",
            "data": "hello-push"})
        check("N5 CDP deliverPushMessage ok",
              "result" in message, str(message))
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const cache = await caches.open('k-events');"
            " const hit = await cache.match('/push');"
            " const reg = await navigator.serviceWorker"
            "   .getRegistration('/');"
            " const notes = await reg.getNotifications("
            "   {tag: 'push-tag'});"
            " cb({push: hit ? await hit.text() : null,"
            "     notes: notes.map(n => n.title + ':' + n.body)});"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("N5 push event delivered + showNotification stored",
              isinstance(result, dict)
              and result.get("push") == "hello-push"
              and result.get("notes") == ["push-title:hello-push"],
              str(result))

        # Sync: register, handler marks cache, tag cleared.
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const reg = await navigator.serviceWorker"
            "   .getRegistration('/');"
            " await reg.sync.register('tag1');"
            " cb(await reg.sync.getTags());"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("N5 sync.register + getTags", result == ["tag1"],
              str(result))
        deadline = time.time() + 15
        sync_state = None
        while time.time() < deadline:
            sync_state = session.execute_async(
                "const cb = arguments[arguments.length - 1];"
                "(async () => {"
                " const cache = await caches.open('k-events');"
                " const hit = await cache.match('/sync-tag1');"
                " const reg = await navigator.serviceWorker"
                "   .getRegistration('/');"
                " cb({marked: !!hit, tags: await reg.sync.getTags()});"
                "})().catch(e => cb({error: String(e)}));",
                timeout=25)
            if isinstance(sync_state, dict) \
                    and sync_state.get("marked") \
                    and sync_state.get("tags") == []:
                break
            time.sleep(0.3)
        check("N5 sync event dispatched, tag cleared",
              isinstance(sync_state, dict)
              and sync_state.get("marked")
              and sync_state.get("tags") == [], str(sync_state))

        # Periodic sync with a short (declared-floor) interval.
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const reg = await navigator.serviceWorker"
            "   .getRegistration('/');"
            " await reg.periodicSync.register('p1',"
            "   {minInterval: 300});"
            " cb(await reg.periodicSync.getTags());"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("N5 periodicSync.register + getTags",
              result == ["p1"], str(result))
        deadline = time.time() + 15
        periodic_marked = False
        while time.time() < deadline:
            periodic_marked = session.execute_async(
                "const cb = arguments[arguments.length - 1];"
                "(async () => {"
                " const cache = await caches.open('k-events');"
                " cb(!!(await cache.match('/periodic-p1')));"
                "})().catch(e => cb(false));", timeout=25)
            if periodic_marked:
                break
            time.sleep(0.3)
        check("N5 periodicsync event dispatched", periodic_marked)
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const reg = await navigator.serviceWorker"
            "   .getRegistration('/');"
            " await reg.periodicSync.unregister('p1');"
            " cb(await reg.periodicSync.getTags());"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("N5 periodicSync.unregister", result == [], str(result))

        # Navigation preload: SW answers from preloadResponse,
        # server saw the preload header.
        HITS["preload"].clear()
        status, _ = session.goto(base + "/preload-page")
        text = session.execute(
            "return document.getElementById('h').textContent;")
        check("N5 navigation preload response used",
              status == 200 and text == "preload:k-preload",
              f"{status} {text!r} hits={HITS['preload']}")

        # Persistent worker state across document replacement.
        session.goto(base + "/page")
        first = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/counter').then(r => r.text()).then(cb)"
            ".catch(e => cb('ERR ' + e));")
        session.goto(base + "/page")
        second = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/counter').then(r => r.text()).then(cb)"
            ".catch(e => cb('ERR ' + e));")
        check("N5 persistent worker state counter",
              (first, second) == ("1", "2"), f"{first!r} {second!r}")

        # POST form navigation intercepted by the worker.
        session.execute(
            "const form = document.createElement('form');"
            "form.method = 'POST'; form.action = '/post-sw';"
            "const input = document.createElement('input');"
            "input.name = 'field'; input.value = 'post-value';"
            "form.appendChild(input); document.body.appendChild(form);"
            "form.submit(); return true;")
        deadline = time.time() + 15
        text = ""
        while time.time() < deadline:
            try:
                text = session.execute(
                    "const h = document.getElementById('h');"
                    "return h ? h.textContent : '';")
            except AssertionError:
                text = ""
            if "sw-post" in str(text):
                break
            time.sleep(0.3)
        check("N5 POST navigation intercepted with body",
              text == "sw-post:POST:field=post-value", repr(text))

        # ---- CDP Fetch pause (request stage) ----
        session.goto(base + "/page")
        message = cdp_call("Fetch.enable", {"patterns": [
            {"urlPattern": "*/api/data", "requestStage": "Request"}]})
        check("H4 CDP Fetch.enable", "result" in message, str(message))
        fetch_result.clear()
        thread = threading.Thread(
            target=run_fetch, args=("/api/data", "cdp"), daemon=True)
        thread.start()
        event = cdp.wait_event("Fetch.requestPaused", timeout=15)
        check("H4 CDP Fetch.requestPaused event",
              event["params"]["request"]["url"].endswith("/api/data"),
              str(event["params"]))
        message = cdp_call("Fetch.fulfillRequest", {
            "requestId": event["params"]["requestId"],
            "responseCode": 218,
            "responseHeaders": [
                {"name": "content-type", "value": "text/plain"}],
            "body": base64.b64encode(b"cdp-fulfilled").decode()})
        check("H4 CDP Fetch.fulfillRequest", "result" in message,
              str(message))
        thread.join(timeout=20)
        got = fetch_result.get("cdp") or {}
        check("H4 CDP fulfilled response seen by page",
              got.get("status") == 218
              and got.get("body") == "cdp-fulfilled", str(got))
        message = cdp_call("Fetch.disable", {})
        check("H4 CDP Fetch.disable", "result" in message,
              str(message))
        session.delete()
    finally:
        driver.stop()

    # ---- I8: DNS rebinding + redirect-to-private ----
    ProxyHandler.fixture_port = fixture_port
    proxy = ThreadingHTTPServer(("127.0.0.1", 0), ProxyHandler)
    threading.Thread(target=proxy.serve_forever, daemon=True).start()
    proxy_port = proxy.server_address[1]
    ssrf_driver = Driver(
        binary, allow_private=False,
        env_extra={"RAPIDON_HOST_RESOLVER_RULES":
                   "MAP rebind.test 127.0.0.1,"
                   "MAP public.test 127.0.0.1"})
    try:
        session = Session(ssrf_driver)
        HITS["private"] = 0
        status, value = session.goto(
            f"http://rebind.test:{fixture_port}/private")
        check("I8 rebinding navigation blocked",
              status != 200 and HITS["private"] == 0,
              f"{status} hits={HITS['private']} {value}")
        status, value = session.goto(
            f"http://127.0.0.1:{fixture_port}/private")
        check("I8 literal private navigation blocked",
              status != 200 and HITS["private"] == 0,
              f"{status} hits={HITS['private']}")
        session.delete()

        # Proxy session: initial public name served by proxy,
        # redirect to literal private must be blocked before a
        # second proxy request.
        PROXY_LOG.clear()
        HITS["private"] = 0
        session = Session(ssrf_driver, {
            "proxy": f"http://127.0.0.1:{proxy_port}"})
        status, value = session.goto(
            "http://public.test/redirect-private")
        check("I8 redirect-to-private blocked (proxy session)",
              status != 200 and HITS["private"] == 0
              and len(PROXY_LOG) == 1,
              f"{status} hits={HITS['private']} log={PROXY_LOG} {value}")
        # Control: ordinary proxied public page works.
        status, _ = session.goto("http://public.test/page")
        text = session.execute(
            "return document.getElementById('h').textContent;")
        check("I8 proxy control page loads",
              status == 200 and text == "round5k",
              f"{status} {text!r}")
        # Fetch redirect-to-private from a proxied page.
        HITS["private"] = 0
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/redirect-private').then(async r =>"
            " cb(r.status + ':' + (await r.text())))"
            ".catch(e => cb('ERR'));" , timeout=25)
        check("I8 fetch redirect-to-private blocked",
              HITS["private"] == 0
              and "private-secret" not in str(result),
              f"{result!r} hits={HITS['private']}")
        session.delete()

        # Control: same rebinding name succeeds when private
        # network is explicitly allowed (fixture reachable; the
        # block above is policy, not a dead fixture).
        control_driver = Driver(
            binary, allow_private=True,
            env_extra={"RAPIDON_HOST_RESOLVER_RULES":
                       "MAP rebind.test 127.0.0.1"})
        try:
            session = Session(control_driver)
            HITS["private"] = 0
            status, _ = session.goto(
                f"http://rebind.test:{fixture_port}/private")
            text = session.execute(
                "return document.body.textContent;")
            check("I8 control: allowed-private rebinding name loads",
                  status == 200 and HITS["private"] == 1
                  and "private-secret" in text,
                  f"{status} hits={HITS['private']} {text!r}")
            session.delete()
        finally:
            control_driver.stop()
    finally:
        ssrf_driver.stop()
        proxy.shutdown()
        server.shutdown()

    failed = [name for name, ok, _ in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} passed")
    if failed:
        print("FAILED:", ", ".join(failed))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
