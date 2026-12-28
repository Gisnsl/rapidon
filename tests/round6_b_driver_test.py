#!/usr/bin/env python3
"""Round 6b (agent B) closure checks:

1. Input event order (keydown/beforeinput/value/input/keyup)
   through WebDriver send_keys.
2. D10 measured dns/connect/ssl/send timings through HTTP proxy
   (absolute-form + CONNECT), SOCKS5 (local DNS) and SOCKS5h
   (remote DNS), all with real local proxy servers that log what
   they actually saw.
3. N2 BiDi responseStarted/authRequired pauses for subresources
   (image, parser script, stylesheet, module script) with
   continueResponse / provideResponse / failRequest /
   continueWithAuth; CSP nonce/hash/unsafe-inline/strict-dynamic
   gate behavior.
4. N5 service-worker notificationclick/notificationclose
   dispatch and a real RFC 8291 aes128gcm encrypted push payload
   (encrypted by an external Node sender to the subscription's
   p256dh/auth) decrypted by the engine.

    cargo build --release -p rapidon-webdriver --no-default-features
    python3 tests/round6_b_driver_test.py [path-to-rapidon-driver]

Self-contained fixture/proxy servers. Non-zero exit on failure.
"""
import base64
import hashlib
import json
import os
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from round5_h_driver_test import Http, Ws, free_port  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


PAGE = "<!doctype html><title>b</title><h1 id=\"h\">round6b</h1>"

INPUT_PAGE = """<!doctype html><title>input</title>
<input id="name" type="text">
<script>
window.__events = [];
const el = document.getElementById('name');
for (const type of ['keydown', 'beforeinput', 'input', 'keyup']) {
  el.addEventListener(type, (e) => {
    window.__events.push(type + ':' + (e.key || e.data || '') +
      ':' + el.value);
  });
}
</script>"""

SUB_PAGE = """<!doctype html><title>sub</title>
<link rel="stylesheet" href="/sub.css">
<img id="pic" src="/img.png">
<script src="/sub.js"></script>
<script type="module" src="/mod.js"></script>
<h1 id="h">sub</h1>"""

AUTH_SUB_PAGE = """<!doctype html><title>authsub</title>
<img id="pic" src="/auth-img.png">
<script src="/auth-script.js"></script>
<h1 id="h">authsub</h1>"""

HASH_SCRIPT = "window.__hashRan = 'hash-ok';"
HASH_VALUE = base64.b64encode(
    hashlib.sha256(HASH_SCRIPT.encode()).digest()).decode()

CSP_PAGES = {
    "/csp-nonce": (
        "script-src 'nonce-abc123'",
        """<!doctype html><title>csp</title>
<script nonce="abc123">window.__good = 'nonce-ok';</script>
<script nonce="wrong">window.__bad = 'nonce-bad';</script>
<script>window.__plain = 'plain';</script>
<script src="/ext.js"></script>
<script nonce="abc123" src="/ext-nonce.js"></script>"""),
    "/csp-hash": (
        f"script-src 'sha256-{HASH_VALUE}'",
        f"""<!doctype html><title>csp</title>
<script>{HASH_SCRIPT}</script>
<script>window.__other = 'other';</script>"""),
    "/csp-unsafe-nonce": (
        "script-src 'unsafe-inline' 'nonce-xyz'",
        """<!doctype html><title>csp</title>
<script>window.__plain = 'plain';</script>
<script nonce="xyz">window.__good = 'nonce-ok';</script>"""),
    "/csp-strict": (
        "script-src 'strict-dynamic' 'nonce-yyy' 'self'",
        """<!doctype html><title>csp</title>
<script nonce="yyy">window.__good = 'nonce-ok';</script>
<script src="/ext.js"></script>
<script nonce="yyy" src="/ext-nonce.js"></script>"""),
}

SW_B = """
self.addEventListener('install', (e) => {
  e.waitUntil(self.skipWaiting());
});
self.addEventListener('activate', (e) => {
  e.waitUntil(clients.claim());
});
async function mark(name, value) {
  const cache = await caches.open('b-events');
  await cache.put('/' + name, new Response(value));
}
self.addEventListener('notificationclick', (e) => {
  e.waitUntil(mark('click', JSON.stringify({
    title: e.notification.title,
    tag: e.notification.tag,
    action: e.action,
    data: e.notification.data,
  })));
});
self.addEventListener('notificationclose', (e) => {
  e.waitUntil(mark('close', e.notification.tag));
});
self.addEventListener('push', (e) => {
  e.waitUntil(mark('push', e.data ? e.data.text() : ''));
});
"""

# 1x1 transparent PNG
PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8"
    "Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=")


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
        elif path == "/input":
            self._send(200, INPUT_PAGE)
        elif path == "/sub":
            self._send(200, SUB_PAGE)
        elif path == "/auth-sub":
            self._send(200, AUTH_SUB_PAGE)
        elif path == "/img.png":
            self._send(200, PNG, "image/png")
        elif path == "/sub.js":
            self._send(200, "window.__sub = 'sub-ok';",
                       "text/javascript")
        elif path == "/mod.js":
            self._send(200, "window.__mod = 'mod-ok';",
                       "text/javascript")
        elif path == "/sub.css":
            self._send(200, "h1 { color: rgb(1, 2, 3); }", "text/css")
        elif path == "/ext.js":
            self._send(200, "window.__extRan = 'ext-ok';",
                       "text/javascript")
        elif path == "/ext-nonce.js":
            self._send(200, "window.__extNonceRan = 'ext-nonce-ok';",
                       "text/javascript")
        elif path == "/api/sub":
            self._send(200, json.dumps({"ok": True}),
                       "application/json")
        elif path in ("/auth-img.png", "/auth-script.js"):
            auth = self.headers.get("Authorization", "")
            want = "Basic " + base64.b64encode(
                b"alice:secret").decode()
            if auth == want:
                if path.endswith(".png"):
                    self._send(200, PNG, "image/png")
                else:
                    self._send(200,
                               "window.__authScript = 'auth-ok';",
                               "text/javascript")
            else:
                self._send(401, "auth required", "text/plain", {
                    "WWW-Authenticate": 'Basic realm="b-sub"'})
        elif path == "/sw-b.js":
            self._send(200, SW_B, "text/javascript")
        elif path in CSP_PAGES:
            policy, body = CSP_PAGES[path]
            self._send(200, body,
                       extra={"Content-Security-Policy": policy})
        else:
            self._send(404, "not found", "text/plain")


# ---------------- real local proxies ----------------

PROXY_LOG = []


def _relay(a, b):
    def pump(src, dst):
        try:
            while True:
                data = src.recv(65536)
                if not data:
                    break
                dst.sendall(data)
        except OSError:
            pass
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass
    threading.Thread(target=pump, args=(a, b), daemon=True).start()
    pump(b, a)


def _read_head(conn):
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = conn.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    return head.decode("latin1"), rest


class HttpProxy:
    """Forward proxy: absolute-form for http, CONNECT tunnel.
    public.test maps to the fixture; logs every request line and
    whether Proxy-Authorization arrived."""

    def __init__(self, fixture_port):
        self.fixture_port = fixture_port
        self.sock = socket.socket()
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(50)
        self.port = self.sock.getsockname()[1]
        threading.Thread(target=self._serve, daemon=True).start()

    def _serve(self):
        while True:
            conn, _ = self.sock.accept()
            threading.Thread(target=self._handle, args=(conn,),
                             daemon=True).start()

    def _handle(self, conn):
        try:
            head, rest = _read_head(conn)
            lines = head.split("\r\n")
            method, target = lines[0].split(" ")[:2]
            headers = {}
            for line in lines[1:]:
                if ":" in line:
                    k, v = line.split(":", 1)
                    headers[k.strip().lower()] = v.strip()
            PROXY_LOG.append({
                "method": method, "target": target,
                "proxyAuth": "proxy-authorization" in headers,
            })
            if method == "CONNECT":
                host, _, port = target.rpartition(":")
                upstream = socket.create_connection(
                    (host, int(port)), timeout=10)
                conn.sendall(b"HTTP/1.1 200 Connection Established"
                             b"\r\n\r\n")
                if rest:
                    upstream.sendall(rest)
                _relay(conn, upstream)
                return
            # absolute-form
            rest_url = target.split("://", 1)[-1]
            hostport, _, path = rest_url.partition("/")
            if hostport.startswith("public.test"):
                upstream_addr = ("127.0.0.1", self.fixture_port)
            else:
                host, _, port = hostport.partition(":")
                upstream_addr = (host, int(port or 80))
            upstream = socket.create_connection(upstream_addr,
                                                timeout=10)
            forwarded = [f"{method} /{path} HTTP/1.1"]
            for line in lines[1:]:
                if line.lower().startswith("proxy-"):
                    continue
                forwarded.append(line)
            upstream.sendall(("\r\n".join(forwarded) +
                              "\r\n\r\n").encode() + rest)
            _relay(conn, upstream)
        except Exception as exc:  # noqa: BLE001
            PROXY_LOG.append({"error": str(exc)})
        finally:
            try:
                conn.close()
            except OSError:
                pass


class SocksProxy:
    """SOCKS5 (username/password auth required) + SOCKS4/4a.
    public.test maps to the fixture (remote DNS for socks5h/4a)."""

    def __init__(self, fixture_port):
        self.fixture_port = fixture_port
        self.sock = socket.socket()
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(50)
        self.port = self.sock.getsockname()[1]
        threading.Thread(target=self._serve, daemon=True).start()

    def _serve(self):
        while True:
            conn, _ = self.sock.accept()
            threading.Thread(target=self._handle, args=(conn,),
                             daemon=True).start()

    def _resolve(self, host, port):
        if host == "public.test":
            return ("127.0.0.1", self.fixture_port)
        if host == "::1":
            return ("127.0.0.1", port)
        return (host, port)

    def _handle(self, conn):
        try:
            first = conn.recv(1)
            if first == b"\x05":
                self._socks5(conn)
            elif first == b"\x04":
                self._socks4(conn)
        except Exception as exc:  # noqa: BLE001
            PROXY_LOG.append({"socksError": str(exc)})
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _socks5(self, conn):
        nmethods = conn.recv(1)[0]
        methods = conn.recv(nmethods)
        assert 0x02 in methods, "client must offer user/pass auth"
        conn.sendall(b"\x05\x02")
        version = conn.recv(1)[0]
        assert version == 0x01
        ulen = conn.recv(1)[0]
        user = conn.recv(ulen).decode()
        plen = conn.recv(1)[0]
        password = conn.recv(plen).decode()
        PROXY_LOG.append({"socks5Auth": user})
        if (user, password) != ("proxyuser", "proxypass"):
            conn.sendall(b"\x01\x01")
            return
        conn.sendall(b"\x01\x00")
        head = conn.recv(4)
        assert head[0] == 0x05 and head[1] == 0x01
        atyp = head[3]
        if atyp == 0x01:
            host = socket.inet_ntoa(conn.recv(4))
        elif atyp == 0x03:
            length = conn.recv(1)[0]
            host = conn.recv(length).decode()
        elif atyp == 0x04:
            host = socket.inet_ntop(socket.AF_INET6, conn.recv(16))
        else:
            raise ValueError(f"atyp {atyp}")
        port = struct.unpack(">H", conn.recv(2))[0]
        PROXY_LOG.append({"socks5": host, "port": port,
                          "atyp": atyp})
        upstream = socket.create_connection(
            self._resolve(host, port), timeout=10)
        conn.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00")
        _relay(conn, upstream)

    def _socks4(self, conn):
        cmd = conn.recv(1)[0]
        assert cmd == 0x01
        port = struct.unpack(">H", conn.recv(2))[0]
        ip = conn.recv(4)
        userid = b""
        while not userid.endswith(b"\x00"):
            userid += conn.recv(1)
        if ip[:3] == b"\x00\x00\x00" and ip[3] != 0:
            domain = b""
            while not domain.endswith(b"\x00"):
                domain += conn.recv(1)
            host = domain[:-1].decode()
        else:
            host = socket.inet_ntoa(ip)
        PROXY_LOG.append({"socks4": host, "port": port})
        upstream = socket.create_connection(
            self._resolve(host, port), timeout=10)
        conn.sendall(b"\x00\x5a" + struct.pack(">H", port) + ip)
        _relay(conn, upstream)


# ---------------- driver harness ----------------

class Driver:
    def __init__(self, binary, env_extra=None):
        self.port = free_port()
        self.http = Http(f"http://127.0.0.1:{self.port}")
        env = dict(os.environ)
        env.pop("DISPLAY", None)
        env.update(env_extra or {})
        self.proc = subprocess.Popen(
            [binary, "--port", str(self.port),
             "--allow-private-network"],
            env=env, stdout=subprocess.DEVNULL,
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
        return created["value"]["sessionId"], \
            created["value"]["capabilities"]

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

    def execute(self, script, timeout=30):
        status, value = self.wd(
            "POST", "/execute/sync",
            {"script": script, "args": []}, timeout)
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


def timings(entry):
    return entry.get("timings") or {}


def all_measured(t):
    keys = ["dnsMs", "connectMs", "sslMs", "sendMs", "waitMs",
            "receiveMs", "totalMs"]
    return all(t.get(k) is not None and t[k] >= 0 for k in keys)


def main():
    binary = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release" / "rapidon-driver")
    fixture_port = free_port()
    server = ThreadingHTTPServer(("127.0.0.1", fixture_port), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{fixture_port}"

    tmp = tempfile.mkdtemp(prefix="rapidon-b-")
    https_base = None
    ca_file = None
    https_port = None
    try:
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048",
             "-keyout", f"{tmp}/ca.key", "-out", f"{tmp}/ca.pem",
             "-days", "2", "-nodes", "-subj", "/CN=rapidon-b-ca"],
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
        threading.Thread(target=https_server.serve_forever,
                         daemon=True).start()
        https_base = f"https://127.0.0.1:{https_port}"
        ca_file = f"{tmp}/ca.pem"
    except Exception as exc:
        print(f"HTTPS fixture unavailable: {exc}")

    env_extra = {"SSL_CERT_FILE": ca_file} if ca_file else {}
    driver = Driver(binary, env_extra=env_extra)
    http_proxy = HttpProxy(fixture_port)
    socks_proxy = SocksProxy(fixture_port)
    try:
        # ---------- 1. input event order ----------
        session = Session(driver)
        session.goto(base + "/input")
        status, found = session.wd(
            "POST", "/element",
            {"using": "css selector", "value": "#name"})
        eid = list(found["value"].values())[0]
        session.wd("POST", f"/element/{eid}/click", {})
        session.wd("POST", f"/element/{eid}/value", {"text": "Ab"})
        events = session.execute("return window.__events;")
        check("input order keydown/beforeinput/input/keyup",
              events == [
                  "keydown:A:", "beforeinput:A:", "input:A:A",
                  "keyup:A:A",
                  "keydown:b:A", "beforeinput:b:A", "input:b:Ab",
                  "keyup:b:Ab",
              ], str(events))

        # ---------- 3a. CSP nonce/hash ----------
        session.goto(base + "/csp-nonce")
        got = session.execute(
            "return [window.__good || null, window.__bad || null,"
            " window.__plain || null, window.__extRan || null,"
            " window.__extNonceRan || null];")
        check("CSP nonce allows matching inline+external only",
              got == ["nonce-ok", None, None, None, "ext-nonce-ok"],
              str(got))
        session.goto(base + "/csp-hash")
        got = session.execute(
            "return [window.__hashRan || null,"
            " window.__other || null];")
        check("CSP sha256 hash allows exact inline script only",
              got == ["hash-ok", None], str(got))
        session.goto(base + "/csp-unsafe-nonce")
        got = session.execute(
            "return [window.__plain || null, window.__good || null];")
        check("CSP unsafe-inline ignored when nonce present",
              got == [None, "nonce-ok"], str(got))
        session.goto(base + "/csp-strict")
        got = session.execute(
            "return [window.__good || null, window.__extRan || null,"
            " window.__extNonceRan || null];")
        check("CSP strict-dynamic ignores 'self', nonce rules",
              got == ["nonce-ok", None, "ext-nonce-ok"], str(got))

        # ---------- 3b. BiDi subresource pauses ----------
        ws = Ws(session.caps["webSocketUrl"])

        def bidi_ok(method, params=None, timeout=25):
            message = ws.command(method, params or {}, timeout)
            assert message.get("type") == "success", (method, message)
            return message["result"]

        bidi_ok("session.subscribe", {"events": [
            "network.responseStarted", "network.authRequired",
            "network.beforeRequestSent"]})

        def goto_async(url, key, store):
            store[key] = session.goto(url, timeout=25)

        def intercept(phases, pattern):
            return bidi_ok("network.addIntercept", {
                "phases": phases,
                "urlPatterns": [{"type": "string",
                                 "pattern": pattern}]})["intercept"]

        def blocked_event(method, pattern):
            return ws.wait_event(
                method, timeout=20,
                predicate=lambda e: e["params"].get("isBlocked")
                and pattern in e["params"]["request"]["url"])

        # Image responseStarted + continueResponse status override.
        iid = intercept(["responseStarted"], "/img.png")
        store = {}
        thread = threading.Thread(
            target=goto_async, args=(base + "/sub", "img", store),
            daemon=True)
        thread.start()
        event = blocked_event("network.responseStarted", "/img.png")
        check("BiDi image responseStarted blocked",
              event["params"]["response"]["status"] == 200
              and event["params"]["intercepts"] == [iid],
              str(event["params"]))
        bidi_ok("network.continueResponse", {
            "request": event["params"]["request"]["request"],
            "statusCode": 299,
            "headers": [{"name": "content-type",
                         "value": {"type": "string",
                                   "value": "image/png"}}]})
        thread.join(timeout=25)
        got = session.execute(
            "const img = document.getElementById('pic');"
            "return [img.complete, img.naturalWidth,"
            " window.__sub || null, window.__mod || null];")
        check("BiDi image continueResponse delivered, page complete",
              store.get("img", (0,))[0] == 200
              and got[0] is True and got[1] == 1
              and got[2] == "sub-ok" and got[3] == "mod-ok",
              f"{store} {got}")
        bidi_ok("network.removeIntercept", {"intercept": iid})

        # Parser script provideResponse replaces the script body.
        iid = intercept(["responseStarted"], "/sub.js")
        thread = threading.Thread(
            target=goto_async, args=(base + "/sub", "script", store),
            daemon=True)
        thread.start()
        event = blocked_event("network.responseStarted", "/sub.js")
        bidi_ok("network.provideResponse", {
            "request": event["params"]["request"]["request"],
            "statusCode": 200,
            "headers": [{"name": "content-type",
                         "value": {"type": "string",
                                   "value": "text/javascript"}}],
            "body": {"type": "string",
                     "value": "window.__sub = 'provided';"}})
        thread.join(timeout=25)
        got = session.execute("return window.__sub || null;")
        check("BiDi parser script provideResponse runs",
              got == "provided", str(got))
        bidi_ok("network.removeIntercept", {"intercept": iid})

        # Stylesheet failRequest: page still loads, sheet dropped.
        iid = intercept(["responseStarted"], "/sub.css")
        thread = threading.Thread(
            target=goto_async, args=(base + "/sub", "css", store),
            daemon=True)
        thread.start()
        event = blocked_event("network.responseStarted", "/sub.css")
        bidi_ok("network.failRequest", {
            "request": event["params"]["request"]["request"]})
        thread.join(timeout=25)
        got = session.execute(
            "return [document.getElementById('h').textContent,"
            " window.__sub || null];")
        check("BiDi stylesheet failRequest drops sheet, page loads",
              store.get("css", (0,))[0] == 200
              and got == ["sub", "sub-ok"], f"{store} {got}")
        bidi_ok("network.removeIntercept", {"intercept": iid})

        # Module script provideResponse.
        iid = intercept(["responseStarted"], "/mod.js")
        thread = threading.Thread(
            target=goto_async, args=(base + "/sub", "mod", store),
            daemon=True)
        thread.start()
        event = blocked_event("network.responseStarted", "/mod.js")
        bidi_ok("network.provideResponse", {
            "request": event["params"]["request"]["request"],
            "statusCode": 200,
            "headers": [{"name": "content-type",
                         "value": {"type": "string",
                                   "value": "text/javascript"}}],
            "body": {"type": "string",
                     "value": "window.__mod = 'mod-provided';"}})
        thread.join(timeout=25)
        got = session.execute("return window.__mod || null;")
        check("BiDi module script provideResponse runs",
              got == "mod-provided", str(got))
        bidi_ok("network.removeIntercept", {"intercept": iid})

        # authRequired for image + script subresources.
        iid = intercept(["authRequired"], "/auth-")
        thread = threading.Thread(
            target=goto_async,
            args=(base + "/auth-sub", "auth", store), daemon=True)
        thread.start()
        # Resolve in arrival order: the parser script pauses
        # before the image is even requested.
        seen_auth = []
        for _ in range(2):
            event = ws.wait_event(
                "network.authRequired", timeout=20,
                predicate=lambda e: e["params"].get("isBlocked"))
            pattern = event["params"]["request"]["url"]
            seen_auth.append(pattern)
            check(f"BiDi authRequired blocked {pattern}",
                  event["params"]["authChallenges"][0]["scheme"]
                  == "basic", str(event["params"]))
            bidi_ok("network.continueWithAuth", {
                "request": event["params"]["request"]["request"],
                "action": "provideCredentials",
                "credentials": {"type": "password",
                                "username": "alice",
                                "password": "secret"}})
        thread.join(timeout=25)
        check("BiDi authRequired seen for image and script",
              any(u.endswith("/auth-img.png") for u in seen_auth)
              and any(u.endswith("/auth-script.js")
                      for u in seen_auth), str(seen_auth))
        got = session.execute(
            "const img = document.getElementById('pic');"
            "return [img.naturalWidth,"
            " window.__authScript || null];")
        check("BiDi subresource auth retry delivers image+script",
              got == [1, "auth-ok"], str(got))
        bidi_ok("network.removeIntercept", {"intercept": iid})
        session.delete()

        # ---------- 4. SW notificationclick + encrypted push ----
        session = Session(driver)
        session.goto(base + "/page")
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const reg = await navigator.serviceWorker.register("
            "   '/sw-b.js', {scope: '/'});"
            " await navigator.serviceWorker.ready;"
            " const sub = await reg.pushManager.subscribe("
            "   {userVisibleOnly: true});"
            " await reg.showNotification('hello', {"
            "   body: 'body', tag: 'tag-1',"
            "   data: {id: 42},"
            "   actions: [{action: 'open', title: 'Open'}]});"
            " await reg.showNotification('bye', {tag: 'tag-2'});"
            " const notes = await reg.getNotifications();"
            " cb({endpoint: sub.endpoint,"
            "     keys: sub.toJSON().keys,"
            "     notes: notes.map(n => n.tag)});"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("SW subscribe + showNotification stored",
              isinstance(result, dict)
              and result.get("notes") == ["tag-1", "tag-2"]
              and result.get("keys", {}).get("p256dh"),
              str(result))
        click = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "globalThis.__obscura_sw_dispatch('notificationclick',"
            " '', location.origin, {tag: 'tag-1', action: 'open'})"
            ".then(cb).catch(e => cb({error: String(e)}));",
            timeout=25)
        got = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const cache = await caches.open('b-events');"
            " const hit = await cache.match('/click');"
            " const reg = await navigator.serviceWorker"
            "   .getRegistration('/');"
            " const notes = await reg.getNotifications();"
            " cb({click: hit ? JSON.parse(await hit.text()) : null,"
            "     notes: notes.map(n => n.tag)});"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("SW notificationclick dispatched + closed",
              isinstance(click, dict) and click.get("ok") is True
              and isinstance(got, dict)
              and got.get("click") == {
                  "title": "hello", "tag": "tag-1",
                  "action": "open", "data": {"id": 42}}
              and got.get("notes") == ["tag-2"],
              f"{click} {got}")
        bad = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "globalThis.__obscura_sw_dispatch('notificationclick',"
            " '', location.origin, {tag: 'nope'})"
            ".then(cb).catch(e => cb({error: String(e)}));",
            timeout=25)
        check("SW notificationclick unknown tag is an error",
              isinstance(bad, dict) and "error" in bad, str(bad))
        close = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "(async () => {"
            " const reg = await navigator.serviceWorker"
            "   .getRegistration('/');"
            " const notes = await reg.getNotifications();"
            " notes[0].close();"
            " await new Promise(r => setTimeout(r, 300));"
            " const cache = await caches.open('b-events');"
            " const hit = await cache.match('/close');"
            " cb({close: hit ? await hit.text() : null,"
            "     notes: (await reg.getNotifications()).length});"
            "})().catch(e => cb({error: String(e)}));", timeout=25)
        check("SW notification.close fires notificationclose",
              isinstance(close, dict)
              and close.get("close") == "tag-2"
              and close.get("notes") == 0, str(close))

        # Real RFC 8291 encrypted push from an external sender
        # (Node crypto) to the subscription keys.
        node = None
        for candidate in (str(Path.home() / "workspace/tools/node"
                              "/bin/node"), "node"):
            try:
                subprocess.run([candidate, "--version"],
                               check=True, capture_output=True)
                node = candidate
                break
            except Exception:
                continue
        if node and isinstance(result, dict) and result.get("keys"):
            encrypt_js = r"""
const crypto = require('crypto');
const keys = JSON.parse(process.argv[1]);
const uaPublic = Buffer.from(keys.p256dh, 'base64url');
const auth = Buffer.from(keys.auth, 'base64url');
const ecdh = crypto.createECDH('prime256v1');
const asPublic = ecdh.generateKeys();
const shared = ecdh.computeSecret(uaPublic);
const hkdf = (salt, ikm, info, len) =>
  Buffer.from(crypto.hkdfSync('sha256', ikm, salt, info, len));
const keyInfo = Buffer.concat([
  Buffer.from('WebPush: info\0'), uaPublic, asPublic]);
const ikm = hkdf(auth, shared, keyInfo, 32);
const salt = crypto.randomBytes(16);
const cek = hkdf(salt, ikm,
  Buffer.from('Content-Encoding: aes128gcm\0'), 16);
const nonce = hkdf(salt, ikm,
  Buffer.from('Content-Encoding: nonce\0'), 12);
const plain = Buffer.concat([
  Buffer.from('encrypted-hello'), Buffer.from([2])]);
const cipher = crypto.createCipheriv('aes-128-gcm', cek, nonce);
const encrypted = Buffer.concat([
  cipher.update(plain), cipher.final(), cipher.getAuthTag()]);
const header = Buffer.alloc(21);
salt.copy(header, 0);
header.writeUInt32BE(4096, 16);
header[20] = asPublic.length;
process.stdout.write(Buffer.concat(
  [header, asPublic, encrypted]).toString('base64'));
"""
            encrypted = subprocess.run(
                [node, "-e", encrypt_js,
                 json.dumps(result["keys"])],
                check=True, capture_output=True, text=True).stdout
            delivered = session.execute_async(
                "const cb = arguments[arguments.length - 1];"
                "globalThis.__obscura_sw_dispatch("
                " 'push-encrypted', '', location.origin,"
                f" {{bodyBase64: {json.dumps(encrypted)}}})"
                ".then(async (r) => {"
                " const cache = await caches.open('b-events');"
                " const hit = await cache.match('/push');"
                " cb(hit ? await hit.text() :"
                "   {dispatch: r}); })"
                ".catch(e => cb({error: String(e)}));", timeout=25)
            check("SW RFC8291 encrypted push decrypted + delivered",
                  delivered == "encrypted-hello", str(delivered))
        else:
            print("node unavailable: encrypted push check skipped "
                  "(declared)")
        session.delete()

        # ---------- 2. proxy timings ----------
        # HTTP proxy, absolute-form, with credentials.
        PROXY_LOG.clear()
        session = Session(driver, {
            "proxy": f"http://proxyuser:proxypass@127.0.0.1:"
                     f"{http_proxy.port}"})
        status, _ = session.goto("http://public.test/page")
        entries = [e for e in session.capture()
                   if e["url"].endswith("/page")]
        t = timings(entries[-1]) if entries else {}
        check("proxy http absolute-form page loads",
              status == 200
              and session.execute(
                  "return document.getElementById('h').textContent;")
              == "round6b", str(status))
        check("proxy http timings all measured (ssl 0)",
              all_measured(t) and t.get("sslMs") == 0
              and t.get("connectMs", 0) > 0, str(t))
        check("proxy saw absolute-form + Proxy-Authorization",
              any(e.get("method") == "GET"
                  and e.get("target") == "http://public.test/page"
                  and e.get("proxyAuth") for e in PROXY_LOG),
              str(PROXY_LOG))
        check("proxy credentials not in capture",
              "proxypass" not in json.dumps(session.capture()))
        if https_base:
            PROXY_LOG.clear()
            status, _ = session.goto(https_base + "/page")
            entries = [e for e in session.capture()
                       if e["url"].startswith("https://")]
            t = timings(entries[-1]) if entries else {}
            check("proxy CONNECT https page loads", status == 200,
                  str(status))
            check("proxy CONNECT timings measured, connect>=ssl>0",
                  all_measured(t) and t.get("sslMs", 0) > 0
                  and t.get("connectMs", 0) >= t.get("sslMs", 0),
                  str(t))
            check("proxy saw CONNECT with auth",
                  any(e.get("method") == "CONNECT"
                      and e.get("target")
                      == f"127.0.0.1:{https_port}"
                      and e.get("proxyAuth") for e in PROXY_LOG),
                  str(PROXY_LOG))
        session.delete()

        # SOCKS5h: remote DNS (domain sent to proxy).
        PROXY_LOG.clear()
        session = Session(driver, {
            "proxy": f"socks5h://proxyuser:proxypass@127.0.0.1:"
                     f"{socks_proxy.port}"})
        status, _ = session.goto("http://public.test/page")
        entries = [e for e in session.capture()
                   if e["url"].endswith("/page")]
        t = timings(entries[-1]) if entries else {}
        check("socks5h page loads, domain resolved by proxy",
              status == 200 and any(
                  e.get("socks5") == "public.test"
                  and e.get("atyp") == 3 for e in PROXY_LOG),
              f"{status} {PROXY_LOG}")
        check("socks5h timings measured (dns 0: remote)",
              all_measured(t) and t.get("dnsMs") == 0
              and t.get("connectMs", 0) > 0, str(t))
        if https_base:
            status, _ = session.goto(https_base + "/page")
            entries = [e for e in session.capture()
                       if e["url"].startswith("https://")]
            t = timings(entries[-1]) if entries else {}
            check("socks5h https timings, connect>=ssl>0",
                  status == 200 and all_measured(t)
                  and t.get("sslMs", 0) > 0
                  and t.get("connectMs", 0) >= t.get("sslMs", 0),
                  f"{status} {t}")
        session.delete()

        # SOCKS5: local DNS for hostname target.
        PROXY_LOG.clear()
        session = Session(driver, {
            "proxy": f"socks5://proxyuser:proxypass@127.0.0.1:"
                     f"{socks_proxy.port}"})
        status, _ = session.goto(
            f"http://localhost:{fixture_port}/page")
        entries = [e for e in session.capture()
                   if e["url"].endswith("/page")]
        t = timings(entries[-1]) if entries else {}
        check("socks5 local DNS, IP sent to proxy",
              status == 200 and any(
                  e.get("socks5") in ("127.0.0.1", "::1")
                  and e.get("atyp") in (1, 4) for e in PROXY_LOG),
              f"{status} {PROXY_LOG}")
        check("socks5 timings measured incl local dns",
              all_measured(t) and t.get("dnsMs") is not None
              and t.get("connectMs", 0) > 0, str(t))
        session.delete()

        # SOCKS4a: domain sent to proxy.
        PROXY_LOG.clear()
        session = Session(driver, {
            "proxy": f"socks4a://127.0.0.1:{socks_proxy.port}"})
        status, _ = session.goto("http://public.test/page")
        entries = [e for e in session.capture()
                   if e["url"].endswith("/page")]
        t = timings(entries[-1]) if entries else {}
        check("socks4a page loads, timings measured",
              status == 200 and all_measured(t)
              and any(e.get("socks4") == "public.test"
                      for e in PROXY_LOG),
              f"{status} {t} {PROXY_LOG}")
        session.delete()
    finally:
        driver.stop()

    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} round6_b checks passed")
    if passed != len(RESULTS):
        for name, ok, detail in RESULTS:
            if not ok:
                print(f"FAILED: {name} {detail}")
        sys.exit(1)
    print("ROUND6-B-OK")


if __name__ == "__main__":
    main()
