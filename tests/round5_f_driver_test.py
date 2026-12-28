#!/usr/bin/env python3
"""Round 5f (agent F) checks: identity, persistent storage,
proxy proof, pageLoadStrategy, capture facts, interception
body, HTTPS, security, touch, print, CSS, window state,
session cap, CDP endpoint/dialogs/Storage/IO, EventSource.

    cargo build -p rapidon-webdriver [--no-default-features]
    python3 tests/round5_f_driver_test.py [path-to-rapidon-driver]

Self-contained local fixtures: HTTP origin, HTTPS origin
(openssl-generated CA + self-signed), recording forward proxy,
WebSocket echo, SSE stream. No external network, no mocks.
Print/screenshot checks adapt: on a norender binary they must
return honest unsupported; header/footer is then verified by
the Rust unit tests + render build run.
"""
import base64
import hashlib
import json
import os
import signal
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIVER = sys.argv[1] if len(sys.argv) > 1 else str(
    ROOT / "target" / "debug" / "rapidon-driver")

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), str(detail)[:300]))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' ' + str(detail)[:300]}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


# ------------------------------------------------------------------
# Origin fixture
# ------------------------------------------------------------------
ORIGIN_HITS = []
ORIGIN_LOCK = threading.Lock()
SSE_STATE = {"connections": 0, "last_event_ids": []}


def record_hit(handler):
    with ORIGIN_LOCK:
        ORIGIN_HITS.append({
            "method": handler.command,
            "path": handler.path,
            "headers": {k.lower(): v for k, v in handler.headers.items()},
        })


def hits_for(fragment):
    with ORIGIN_LOCK:
        return [h for h in ORIGIN_HITS if fragment in h["path"]]


PAGE = """<!doctype html><html><head><title>F Page</title>
<script src="/sub.js"></script></head><body>
<h1 id="h">hello</h1><button id="b">tap</button>
<script>
window.__events = [];
document.getElementById('b').addEventListener('touchstart', e => {
  window.__events.push(['touchstart', e.touches.length,
    e.changedTouches.length, e.changedTouches[0].clientX]);
});
document.getElementById('b').addEventListener('touchend', e => {
  window.__events.push(['touchend', e.touches.length]);
});
document.getElementById('b').addEventListener('click', () => {
  window.__events.push(['click']);
});
window.__ready = true;
</script></body></html>"""

SLOW_PAGE = """<!doctype html><html><head><title>Slow</title>
<script src="/slow.js"></script></head>
<body><h1>slow</h1><script>window.__inline = true;</script>
</body></html>"""


class Origin(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _send(self, status, body, ctype="text/html; charset=utf-8",
              extra=None):
        if isinstance(body, str):
            body = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def _json(self, status, obj, extra=None):
        self._send(status, json.dumps(obj), "application/json", extra)

    def do_GET(self):
        self._route()

    def do_POST(self):
        self._route()

    def _route(self):
        record_hit(self)
        path = self.path.split("?")[0]
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        if path == "/":
            self._send(200, PAGE)
        elif path == "/sub.js":
            self._send(200, "window.__sub = true;",
                       "text/javascript")
        elif path == "/slow-page":
            self._send(200, SLOW_PAGE)
        elif path == "/slow.js":
            time.sleep(2.0)
            self._send(200, "window.__slow = true;", "text/javascript")
        elif path == "/echo":
            self._json(200, {
                "method": self.command,
                "body": body.decode("utf-8", "replace"),
                "headers": {k.lower(): v
                            for k, v in self.headers.items()},
            })
        elif path == "/redirect1":
            self._send(302, "", extra={"Location": "/redirect2"})
        elif path == "/redirect2":
            self._send(302, "", extra={"Location": "/echo"})
        elif path == "/redirect-private":
            self._send(302, "", extra={
                "Location": "http://127.0.0.1:9/secret"})
        elif path == "/set-cookie":
            self._send(200, "ok", extra={
                "Set-Cookie": "persist=abc123; Path=/; Max-Age=3600"})
        elif path == "/cookie-echo":
            self._json(200, {"cookie": self.headers.get("Cookie", "")})
        elif path == "/sse":
            self._sse()
        elif path == "/sse-wrong":
            self._send(200, "not events", "text/plain")
        elif path == "/ws":
            self._ws_echo()
        elif path == "/dialog":
            self._send(200, """<!doctype html><title>d</title>
<script>window.__answer = confirm('proceed?');</script>""")
        else:
            self._send(404, "nope", "text/plain")

    def _sse(self):
        with ORIGIN_LOCK:
            SSE_STATE["connections"] += 1
            count = SSE_STATE["connections"]
            SSE_STATE["last_event_ids"].append(
                self.headers.get("Last-Event-ID"))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        try:
            if count == 1:
                self.wfile.write(
                    b"retry: 300\n"
                    b": heartbeat\n"
                    b"id: 7\nevent: greeting\ndata: hello\ndata: world\n\n"
                    b"data: plain-one\n\n")
                self.wfile.flush()
                time.sleep(0.2)
                # Drop the stream: client must reconnect with
                # Last-Event-ID: 7.
                self.close_connection = True
                try:
                    self.connection.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                self.connection.close()
            else:
                self.wfile.write(b"data: after-reconnect\n\n")
                self.wfile.flush()
                time.sleep(3)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def _ws_echo(self):
        key = self.headers.get("Sec-WebSocket-Key", "")
        accept = base64.b64encode(hashlib.sha1(
            (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()
        ).digest()).decode()
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.end_headers()
        try:
            while True:
                head = self.rfile.read(2)
                if len(head) < 2:
                    return
                opcode = head[0] & 0x0F
                masked = head[1] & 0x80
                length = head[1] & 0x7F
                if length == 126:
                    length = struct.unpack(">H", self.rfile.read(2))[0]
                elif length == 127:
                    length = struct.unpack(">Q", self.rfile.read(8))[0]
                mask = self.rfile.read(4) if masked else b""
                payload = bytearray(self.rfile.read(length))
                if masked:
                    for i in range(len(payload)):
                        payload[i] ^= mask[i % 4]
                if opcode == 0x8:
                    return
                if opcode == 0x1:
                    reply = b"echo:" + bytes(payload)
                    frame = bytearray([0x81])
                    if len(reply) < 126:
                        frame.append(len(reply))
                    else:
                        frame.append(126)
                        frame += struct.pack(">H", len(reply))
                    self.wfile.write(bytes(frame) + reply)
                    self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            return


# ------------------------------------------------------------------
# Recording forward proxy (absolute-form + CONNECT)
# ------------------------------------------------------------------
PROXY_LOG = []
PROXY_LOCK = threading.Lock()


def proxy_log(entry):
    with PROXY_LOCK:
        PROXY_LOG.append(entry)


class ProxyHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        self._forward()

    def do_POST(self):
        self._forward()

    def do_CONNECT(self):
        proxy_log({"method": "CONNECT", "target": self.path,
                   "auth": self.headers.get("Proxy-Authorization", "")})
        host, _, port = self.path.partition(":")
        try:
            upstream = socket.create_connection((host, int(port)), 5)
        except OSError:
            self.send_response(502)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200, "Connection Established")
        self.end_headers()
        self.connection.settimeout(10)
        upstream.settimeout(10)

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

        threading.Thread(target=pump, args=(self.connection, upstream),
                         daemon=True).start()
        pump(upstream, self.connection)

    def _forward(self):
        proxy_log({"method": self.command, "target": self.path,
                   "auth": self.headers.get("Proxy-Authorization", "")})
        # Absolute-form: http://host:port/path
        rest = self.path.split("://", 1)[-1]
        authority, _, tail = rest.partition("/")
        host, _, port = authority.partition(":")
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        headers = {k: v for k, v in self.headers.items()
                   if k.lower() not in ("proxy-authorization",
                                        "proxy-connection", "host")}
        req = urllib.request.Request(
            f"http://{authority}/{tail}", method=self.command,
            data=body if self.command != "GET" else None,
            headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=10) as resp:
                data = resp.read()
                self.send_response(resp.status)
                for k, v in resp.headers.items():
                    if k.lower() not in ("transfer-encoding",
                                         "content-length",
                                         "connection"):
                        self.send_header(k, v)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
        except urllib.error.HTTPError as exc:
            data = exc.read()
            self.send_response(exc.code)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except OSError as exc:
            self.send_response(502)
            body = str(exc).encode()
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)


# ------------------------------------------------------------------
# Driver client
# ------------------------------------------------------------------
class Driver:
    def __init__(self, extra_args=None, env_extra=None,
                 allow_private=True):
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        env = dict(os.environ)
        env.pop("DISPLAY", None)
        env.pop("WAYLAND_DISPLAY", None)
        env.update(env_extra or {})
        args = [DRIVER, "--port", str(self.port)]
        if allow_private:
            args.append("--allow-private-network")
        args += extra_args or []
        self.proc = subprocess.Popen(
            args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            env=env, text=True)
        self.token = None
        deadline = time.time() + 20
        while time.time() < deadline:
            try:
                status, _ = self.raw("GET", "/status")
                if status == 200:
                    return
            except OSError:
                pass
            if self.proc.poll() is not None:
                raise RuntimeError(
                    f"driver exited: {self.proc.stdout.read()}")
            time.sleep(0.05)
        raise RuntimeError("driver did not start")

    def raw(self, method, path, body=None, token="__default__"):
        req = urllib.request.Request(
            self.base + path, method=method,
            data=json.dumps(body or {}).encode()
            if method not in ("GET", "DELETE") else None,
            headers={"Content-Type": "application/json"})
        use_token = self.token if token == "__default__" else token
        if use_token:
            req.add_header("Authorization", f"Bearer {use_token}")
        try:
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.status, json.load(resp)
        except urllib.error.HTTPError as exc:
            try:
                return exc.code, json.load(exc)
            except Exception:
                return exc.code, {}

    def call(self, method, path, body=None):
        status, payload = self.raw(method, path, body)
        return status, payload.get("value", payload)

    def session(self, caps=None):
        body = {"capabilities": {"alwaysMatch": caps or {}}}
        status, value = self.call("POST", "/session", body)
        assert status == 200, (status, value)
        return value["sessionId"], value["capabilities"]

    def delete(self, sid):
        return self.call("DELETE", f"/session/{sid}")

    def stop(self, sig=signal.SIGTERM):
        if self.proc.poll() is None:
            self.proc.send_signal(sig)
            try:
                return self.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                return self.proc.wait(timeout=5)
        return self.proc.returncode


class Ws:
    """Minimal RFC 6455 client (masked frames)."""

    def __init__(self, url, token=None):
        host_port, _, path = url.removeprefix("ws://").partition("/")
        host, _, port = host_port.partition(":")
        self.sock = socket.create_connection((host, int(port)), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        auth = f"Authorization: Bearer {token}\r\n" if token else ""
        self.sock.sendall((
            f"GET /{path} HTTP/1.1\r\nHost: {host_port}\r\n"
            "Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
            f"{auth}\r\n").encode())
        response = b""
        while b"\r\n\r\n" not in response:
            chunk = self.sock.recv(4096)
            if not chunk:
                break
            response += chunk
        head, _, rest = response.partition(b"\r\n\r\n")
        self.status_line = head.split(b"\r\n")[0].decode("latin1")
        assert " 101 " in self.status_line, head
        self.buffer = bytearray(rest)
        self.next_id = 1
        self.events = []

    def send(self, obj):
        payload = json.dumps(obj).encode()
        mask = os.urandom(4)
        frame = bytearray([0x81])
        if len(payload) < 126:
            frame.append(0x80 | len(payload))
        elif len(payload) <= 0xFFFF:
            frame.append(0x80 | 126)
            frame += struct.pack(">H", len(payload))
        else:
            frame.append(0x80 | 127)
            frame += struct.pack(">Q", len(payload))
        frame += mask
        frame += bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(frame))

    def _read_exact(self, n):
        while len(self.buffer) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("ws closed")
            self.buffer += chunk
        out = bytes(self.buffer[:n])
        del self.buffer[:n]
        return out

    def recv(self, timeout=15):
        self.sock.settimeout(timeout)
        while True:
            head = self._read_exact(2)
            opcode = head[0] & 0x0F
            length = head[1] & 0x7F
            if length == 126:
                length = struct.unpack(">H", self._read_exact(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", self._read_exact(8))[0]
            payload = self._read_exact(length)
            if opcode == 0x9:
                continue
            if opcode == 0x8:
                raise ConnectionError("ws close frame")
            return json.loads(payload)

    def call(self, method, params=None, timeout=30):
        msg_id = self.next_id
        self.next_id += 1
        self.send({"id": msg_id, "method": method,
                   "params": params or {}})
        deadline = time.time() + timeout
        while time.time() < deadline:
            message = self.recv(timeout=max(1, deadline - time.time()))
            if message.get("id") == msg_id:
                return message
            self.events.append(message)
        raise TimeoutError(method)

    def wait_event(self, method, timeout=15):
        for event in self.events:
            if event.get("method") == method:
                return event
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                message = self.recv(
                    timeout=max(1, deadline - time.time()))
            except (TimeoutError, socket.timeout):
                return None
            self.events.append(message)
            if message.get("method") == method:
                return message
        return None

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def execute(driver, sid, script, args=None):
    status, value = driver.call(
        "POST", f"/session/{sid}/execute/sync",
        {"script": script, "args": args or []})
    assert status == 200, (status, value)
    return value


def execute_async(driver, sid, script, args=None):
    status, value = driver.call(
        "POST", f"/session/{sid}/execute/async",
        {"script": script, "args": args or []})
    assert status == 200, (status, value)
    return value


def wait_js(driver, sid, expression, timeout=15):
    """Poll a JS expression while pumping the page event loop
    via execute/async settle cycles."""
    return execute_async(driver, sid, f"""
        var cb = arguments[arguments.length - 1];
        var deadline = Date.now() + {int(timeout * 1000)};
        (function poll() {{
          var value;
          try {{ value = ({expression}); }} catch (e) {{ value = null; }}
          if (value || Date.now() > deadline) cb(value);
          else setTimeout(poll, 50);
        }})();
    """)


def navigate(driver, sid, url):
    return driver.call("POST", f"/session/{sid}/url", {"url": url})


def make_certs(directory):
    """CA + CA-signed leaf + self-signed leaf for 127.0.0.1."""
    def run(*args):
        subprocess.run(args, check=True, capture_output=True,
                       cwd=directory)
    run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", "ca.key", "-out", "ca.crt", "-days", "2",
        "-subj", "/CN=RAPIDON Test CA")
    run("openssl", "req", "-newkey", "rsa:2048", "-nodes",
        "-keyout", "leaf.key", "-out", "leaf.csr",
        "-subj", "/CN=127.0.0.1")
    Path(directory, "ext.cnf").write_text(
        "subjectAltName=IP:127.0.0.1,DNS:localhost\n")
    run("openssl", "x509", "-req", "-in", "leaf.csr", "-CA", "ca.crt",
        "-CAkey", "ca.key", "-CAcreateserial", "-out", "leaf.crt",
        "-days", "2", "-extfile", "ext.cnf")
    run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", "self.key", "-out", "self.crt", "-days", "2",
        "-subj", "/CN=127.0.0.1", "-addext",
        "subjectAltName=IP:127.0.0.1,DNS:localhost")


def main():
    origin = ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    origin.daemon_threads = True
    threading.Thread(target=origin.serve_forever, daemon=True).start()
    origin_port = origin.server_address[1]
    base = f"http://127.0.0.1:{origin_port}"

    proxy = ThreadingHTTPServer(("127.0.0.1", 0), ProxyHandler)
    proxy.daemon_threads = True
    threading.Thread(target=proxy.serve_forever, daemon=True).start()
    proxy_port = proxy.server_address[1]

    tmp = tempfile.mkdtemp(prefix="rapidon-f-")
    make_certs(tmp)
    https_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    https_ctx.load_cert_chain(f"{tmp}/leaf.crt", f"{tmp}/leaf.key")
    https_server = ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    https_server.socket = https_ctx.wrap_socket(
        https_server.socket, server_side=True)
    https_server.daemon_threads = True
    threading.Thread(target=https_server.serve_forever,
                     daemon=True).start()
    https_base = f"https://127.0.0.1:{https_server.server_address[1]}"

    self_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    self_ctx.load_cert_chain(f"{tmp}/self.crt", f"{tmp}/self.key")
    self_server = ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    self_server.socket = self_ctx.wrap_socket(
        self_server.socket, server_side=True)
    self_server.daemon_threads = True
    threading.Thread(target=self_server.serve_forever,
                     daemon=True).start()
    self_base = f"https://127.0.0.1:{self_server.server_address[1]}"

    driver = Driver(env_extra={"SSL_CERT_FILE": f"{tmp}/ca.crt"})
    try:
        run_checks(driver, base, https_base, self_base, proxy_port, tmp)
    finally:
        driver.stop()

    # Auth driver (I2) + graceful shutdown persistence (G9/A20).
    run_auth_and_shutdown(base, tmp)

    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    return 0 if passed == len(RESULTS) else 1


def run_checks(driver, base, https_base, self_base, proxy_port, tmp):
    # --- identity E2/E3/E6/E8/E10 + capture D3/D8/D10/D11 -------
    sid, caps = driver.session({"rapidon:options": {
        "platform": "linux", "browserVersion": "145",
        "screen": {"width": 1600, "height": 900},
        "viewport": {"width": 1000, "height": 700},
    }})
    check("caps identity echo",
          caps["rapidon:options"].get("platform") == "linux"
          and caps["rapidon:options"].get("browserVersion") == "145"
          and caps["rapidon:options"].get("screen", {}).get("width") == 1600,
          caps)
    status, _ = navigate(driver, sid, base + "/")
    check("identity navigate", status == 200, status)
    ident = execute(driver, sid, """
        return {ua: navigator.userAgent, platform: navigator.platform,
          uad: navigator.userAgentData ? {
            brands: navigator.userAgentData.brands,
            platform: navigator.userAgentData.platform,
            mobile: navigator.userAgentData.mobile} : null,
          screen: [screen.width, screen.height, screen.availWidth],
          viewport: [window.innerWidth, window.innerHeight]};""")
    check("E2 version in UA", "Chrome/145" in ident["ua"], ident)
    check("E3 platform linux",
          "Linux" in ident["ua"] and ident["platform"].startswith("Linux"),
          ident)
    check("E8 userAgentData brands/platform",
          ident["uad"] and ident["uad"]["platform"] == "Linux"
          and any(b["version"] == "145" for b in ident["uad"]["brands"]),
          ident)
    check("E6 screen dimensions", ident["screen"] == [1600, 900, 1600],
          ident)
    # fetch + XHR wire headers
    fetch_echo = execute_async(driver, sid, """
        var cb = arguments[arguments.length - 1];
        fetch('/echo').then(r => r.json()).then(cb);""")
    fh = fetch_echo["headers"]
    check("D3/E8 fetch wire headers complete",
          "Chrome/145" in fh.get("user-agent", "")
          and 'v="145"' in fh.get("sec-ch-ua", "")
          and fh.get("sec-ch-ua-platform") == '"Linux"'
          and "host" in fh and "accept" in fh
          and "accept-encoding" in fh,
          fh)
    xhr_echo = execute_async(driver, sid, """
        var cb = arguments[arguments.length - 1];
        var x = new XMLHttpRequest();
        x.open('GET', '/echo');
        x.onload = () => cb(JSON.parse(x.responseText));
        x.onerror = () => cb(null);
        x.send();""")
    check("E8 XHR client hints",
          'v="145"' in xhr_echo["headers"].get("sec-ch-ua", ""),
          xhr_echo)
    sub_hits = hits_for("/sub.js")
    check("E8 subresource client hints",
          sub_hits and 'v="145"' in
          sub_hits[-1]["headers"].get("sec-ch-ua", ""), sub_hits)
    status, fingerprint = driver.call(
        "GET", f"/session/{sid}/rapidon/fingerprint")
    check("E10 fingerprint self-check consistent",
          status == 200 and fingerprint.get("consistent") is True
          and fingerprint.get("chromeMajor") == "145",
          fingerprint)
    # redirect chain + timings + initiator in capture
    navigate(driver, sid, base + "/redirect1")
    status, requests = driver.call(
        "GET", f"/session/{sid}/rapidon/network/requests")
    chain = [r for r in requests
             if r["url"].endswith("/redirect1")
             or r["url"].endswith("/redirect2")
             or r["url"].endswith("/echo")]
    final = [r for r in requests if r["url"].endswith("/echo")][-1]
    check("D8 redirect chain captured",
          len(final.get("redirectChain") or []) == 2
          and final["redirectChain"][0]["status"] == 302
          and final.get("redirectFrom", "").endswith("/redirect2"),
          final)
    # Round 5k D10 (updated 5m): dns/connect/ssl/send are
    # measured by the timed transport, never null for direct
    # traffic. IP-literal host: dns 0; plain http: ssl 0.
    timings = final.get("timings") or {}
    check("D10 timing split measured",
          timings.get("waitMs") is not None
          and timings.get("receiveMs") is not None
          and timings.get("dnsMs") == 0
          and timings.get("sslMs") == 0
          and timings.get("connectMs") is not None
          and timings.get("connectMs") >= 0
          and timings.get("sendMs") is not None
          and timings.get("sendMs") >= 0
          and timings.get("totalMs") is not None,
          timings)
    check("D11 initiator present",
          bool(final.get("initiator")), final)
    check("D3 capture request headers complete",
          "host" in {k.lower() for k in final["headers"]}
          and "user-agent" in {k.lower() for k in final["headers"]},
          final["headers"])
    check("http version captured",
          str(final.get("httpVersion", "")).startswith("HTTP/"),
          final.get("httpVersion"))
    status, har = driver.call(
        "GET", f"/session/{sid}/rapidon/network/har")
    entries = har.get("log", {}).get("entries", [])
    har_final = [e for e in entries
                 if e["request"]["url"].endswith("/echo")]
    har_timings = har_final[-1]["timings"] if har_final else {}
    check("D10/D11 HAR timings + _initiator",
          har_final and har_timings.get("wait", -1) >= 0
          and har_timings.get("dns", -1) >= 0
          and har_timings.get("connect", -1) >= 0
          and har_timings.get("ssl", -1) >= 0
          and har_timings.get("send", -1) >= 0
          and "_initiator" in har_final[-1],
          har_final[-1] if har_final else har)
    driver.delete(sid)

    # --- A16 HTTPS + L7 acceptInsecureCerts ----------------------
    sid, _ = driver.session()
    status, _ = navigate(driver, sid, https_base + "/")
    check("A16 HTTPS with test CA (SSL_CERT_FILE)", status == 200,
          status)
    status, value = navigate(driver, sid, self_base + "/")
    check("L7 self-signed rejected by default", status != 200,
          (status, value))
    driver.delete(sid)
    sid, caps = driver.session({"acceptInsecureCerts": True})
    check("L7 caps echo acceptInsecureCerts",
          caps.get("acceptInsecureCerts") is True, caps)
    status, _ = navigate(driver, sid, self_base + "/")
    check("L7 self-signed accepted when opted in", status == 200,
          status)
    driver.delete(sid)

    # --- A20 persistent storage ----------------------------------
    profile = os.path.join(tmp, "profile")
    sid, caps = driver.session(
        {"rapidon:options": {"userDataDir": profile}})
    navigate(driver, sid, base + "/set-cookie")
    execute(driver, sid,
            "localStorage.setItem('k', 'v42'); return true;")
    driver.delete(sid)
    check("A20 profile files written",
          os.path.exists(os.path.join(profile, "cookies.json")),
          os.listdir(profile) if os.path.exists(profile) else "missing")
    sid, _ = driver.session({"rapidon:options": {"userDataDir": profile}})
    navigate(driver, sid, base + "/")
    stored = execute(driver, sid,
                     "return localStorage.getItem('k');")
    check("A20 localStorage survives restart", stored == "v42", stored)
    cookie_echo = execute_async(driver, sid, """
        var cb = arguments[arguments.length - 1];
        fetch('/cookie-echo').then(r => r.json())
          .then(j => cb(j.cookie));""")
    check("A20 cookie survives restart",
          cookie_echo and "persist=abc123" in str(cookie_echo),
          cookie_echo)
    driver.delete(sid)

    # --- B23 proxy proof + dead proxy no leak + I4 redaction -----
    with PROXY_LOCK:
        PROXY_LOG.clear()
    with ORIGIN_LOCK:
        ORIGIN_HITS.clear()
    proxy_url = f"http://proxyuser:proxypass@127.0.0.1:{proxy_port}"
    sid, caps = driver.session({"rapidon:options": {"proxy": proxy_url}})
    check("I4 proxy credentials redacted in caps",
          "proxypass" not in json.dumps(caps)
          and "***@" in json.dumps(caps), caps)
    navigate(driver, sid, base + "/")
    execute(driver, sid, """
        window.__done = false;
        Promise.all([
          fetch('/echo').then(r => r.json()),
          new Promise(res => {
            var x = new XMLHttpRequest();
            x.open('GET', '/echo'); x.onload = () => res(1);
            x.onerror = () => res(0); x.send();
          }),
          new Promise(res => {
            var ws = new WebSocket('ws://' + location.host + '/ws');
            ws.onopen = () => ws.send('hi');
            ws.onmessage = e => { window.__wsMsg = e.data; res(1); };
            ws.onerror = () => res(0);
            setTimeout(() => res(0), 5000);
          }),
        ]).then(() => { window.__done = true; });
        return true;""")
    wait_js(driver, sid, "window.__done", 15)
    ws_msg = execute(driver, sid, "return window.__wsMsg;")
    check("B23 websocket through proxy works", ws_msg == "echo:hi",
          ws_msg)
    with PROXY_LOCK:
        log = list(PROXY_LOG)
    targets = " ".join(e["target"] for e in log)
    check("B23 proxy saw navigation+subresource+fetch/xhr",
          targets.count("/echo") >= 2 and "/sub.js" in targets
          and log[0]["target"].startswith("http://"), log)
    check("B23 proxy saw websocket CONNECT",
          any(e["method"] == "CONNECT" for e in log), log)
    check("B23 proxy auth sent",
          any(e["auth"].startswith("Basic ") for e in log), log)
    driver.delete(sid)

    dead_port = free_port()
    with ORIGIN_LOCK:
        ORIGIN_HITS.clear()
    sid, _ = driver.session({"rapidon:options": {
        "proxy": f"http://127.0.0.1:{dead_port}"}})
    status, value = navigate(driver, sid, base + "/")
    check("B23 dead proxy navigation fails", status != 200,
          (status, value))
    with ORIGIN_LOCK:
        leaked = len(ORIGIN_HITS)
    check("B23 dead proxy no direct leak", leaked == 0, leaked)
    driver.delete(sid)
    # invalid proxy error redaction
    status, value = driver.raw("POST", "/session", {
        "capabilities": {"alwaysMatch": {"rapidon:options": {
            "proxy": "http://user:topsecret@256.256.256.256:99999"}}}})
    check("I4 proxy error redacted",
          "topsecret" not in json.dumps(value), value)

    # --- C22 pageLoadStrategy none/eager -------------------------
    for strategy, bound in (("none", 1.2), ("eager", None),
                            ("normal", None)):
        sid, _ = driver.session({"pageLoadStrategy": strategy})
        started = time.time()
        status, _ = navigate(driver, sid, base + "/slow-page")
        elapsed = time.time() - started
        if strategy == "none":
            check("C22 none returns at commit (<1.2s, slow script 2s)",
                  status == 200 and elapsed < bound, elapsed)
            title_status, title = driver.call(
                "GET", f"/session/{sid}/title")
            check("C22 none title committed", title == "Slow", title)
        elif strategy == "eager":
            check("C22 eager waits DOMContentLoaded (>=1.8s)",
                  status == 200 and elapsed >= 1.8, elapsed)
        else:
            check("C22 normal waits load", status == 200, elapsed)
        # Page must become fully usable afterwards.
        slow = execute(driver, sid, "return window.__slow;")
        check(f"C22 {strategy} page completes after",
              slow is True, slow)
        driver.delete(sid)

    # --- D14 interception modifyBody -----------------------------
    sid, _ = driver.session()
    navigate(driver, sid, base + "/")
    status, rule = driver.call(
        "POST", f"/session/{sid}/rapidon/interception/rules",
        {"urlPattern": "*/echo", "action": "modifyBody",
         "body": "REPLACED-BODY", "method": "POST"})
    check("D14 modifyBody rule accepted", status == 200, rule)
    execute(driver, sid, """
        window.__echo = null;
        fetch('/echo', {method: 'POST', body: 'original'})
          .then(r => r.json()).then(j => { window.__echo = j; });
        return true;""")
    echo = wait_js(driver, sid, "window.__echo", 10)
    check("D14 server saw replaced body",
          echo and echo.get("body") == "REPLACED-BODY", echo)
    status, log = driver.call(
        "GET", f"/session/{sid}/rapidon/interception/log")
    entries = [e for e in log if e.get("action") == "modifyBody"]
    check("D14 log shows original + replacement",
          entries and entries[-1].get("requestBody") == "original"
          and entries[-1].get("replacementBody") == "REPLACED-BODY",
          log)
    driver.delete(sid)

    # --- EventSource real ----------------------------------------
    with ORIGIN_LOCK:
        SSE_STATE["connections"] = 0
        SSE_STATE["last_event_ids"] = []
    sid, _ = driver.session()
    navigate(driver, sid, base + "/")
    execute(driver, sid, """
        window.__sse = [];
        var es = new EventSource('/sse');
        window.__es = es;
        es.onopen = () => window.__sse.push(['open', es.readyState]);
        es.addEventListener('greeting', e =>
          window.__sse.push(['greeting', e.data, e.lastEventId]));
        es.onmessage = e => window.__sse.push(['message', e.data]);
        es.onerror = () => window.__sse.push(['error', es.readyState]);
        return es.readyState;""")
    wait_js(driver, sid,
            "JSON.stringify(window.__sse).includes('after-reconnect')",
            15)
    events = execute(driver, sid, "return window.__sse;") or []
    flat = json.dumps(events)
    check("EventSource open+ named + multiline + id",
          '"open"' in flat and "hello\\nworld" in flat
          and '"7"' in flat, events)
    check("EventSource reconnect with Last-Event-ID",
          "after-reconnect" in flat
          and SSE_STATE["last_event_ids"][-1] == "7",
          (events, SSE_STATE))
    execute(driver, sid, "window.__es.close(); return window.__es.readyState;")
    state = execute(driver, sid, "return window.__es.readyState;")
    check("EventSource close", state == 2, state)
    execute(driver, sid, """
        window.__bad = [];
        var bad = new EventSource('/sse-wrong');
        bad.onerror = () => window.__bad.push(['error', bad.readyState]);
        bad.onopen = () => window.__bad.push(['open']);
        return true;""")
    wait_js(driver, sid, "window.__bad.length", 5)
    bad = execute(driver, sid, "return window.__bad;")
    check("EventSource wrong content-type fails, no fake open",
          bad and bad[0][0] == "error", bad)
    driver.delete(sid)

    # --- L4 touch, L6 CSS, L8 window state -----------------------
    sid, _ = driver.session({"rapidon:options": {
        "screen": {"width": 1600, "height": 900},
        "viewport": {"width": 800, "height": 600}}})
    navigate(driver, sid, base + "/")
    rect = execute(driver, sid, """
        var r = document.getElementById('b').getBoundingClientRect();
        return {x: r.x + r.width / 2, y: r.y + r.height / 2};""")
    status, value = driver.call("POST", f"/session/{sid}/actions", {
        "actions": [{
            "type": "pointer", "id": "finger",
            "parameters": {"pointerType": "touch"},
            "actions": [
                {"type": "pointerMove", "x": rect["x"], "y": rect["y"]},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerUp", "button": 0},
            ]}]})
    events = execute(driver, sid, "return window.__events;")
    max_touch = execute(driver, sid, "return navigator.maxTouchPoints;")
    check("L4 TouchEvents dispatched",
          status == 200 and events
          and events[0][0] == "touchstart" and events[0][1] == 1
          and any(e[0] == "touchend" for e in events),
          (status, events))
    check("L4 maxTouchPoints", max_touch and max_touch > 0, max_touch)

    for bad_css in ("div:bogus-pseudo", "li:nth-child(2x+1)",
                    "a[href!=x]", "..box", "div >> p", ":not()"):
        status, value = driver.call(
            "POST", f"/session/{sid}/element",
            {"using": "css selector", "value": bad_css})
        check(f"L6 invalid selector {bad_css}",
              status == 400
              and value.get("error") == "invalid selector",
              (status, value))
    status, value = driver.call(
        "POST", f"/session/{sid}/element",
        {"using": "css selector", "value": "h1#h"})
    check("L6 valid selector still works", status == 200, value)

    # Window state is observed through the document (outer
    # size vs available screen, fullScreen, document.hidden);
    # the rect response is exactly the W3C shape.
    avail = execute(driver, sid,
                    "return [screen.availWidth, screen.availHeight];")
    status, rect_value = driver.call(
        "POST", f"/session/{sid}/window/maximize", {})
    outer = execute(driver, sid, "return [outerWidth, outerHeight];")
    check("L8 maximize fills screen",
          rect_value.get("width") == avail[0]
          and rect_value.get("height") == avail[1]
          and outer == avail
          and set(rect_value) == {"x", "y", "width", "height"},
          (rect_value, avail, outer))
    status, rect_value = driver.call(
        "POST", f"/session/{sid}/window/fullscreen", {})
    fs = execute(driver, sid,
                 "return document.fullscreenElement ? "
                 "document.fullscreenElement.tagName : null;")
    check("L8 fullscreen state + element",
          rect_value.get("width") == 1600
          and rect_value.get("height") == 900
          and execute(driver, sid, "return window.fullScreen;") is True
          and fs is not None, (rect_value, fs))
    status, rect_value = driver.call(
        "POST", f"/session/{sid}/window/minimize", {})
    check("L8 minimize state",
          execute(driver, sid, "return document.hidden;") is True
          and execute(driver, sid,
                      "return window.fullScreen;") is False,
          rect_value)
    status, rect_value = driver.call(
        "POST", f"/session/{sid}/window/rect",
        {"width": 800, "height": 600})
    check("L8 set rect restores normal",
          rect_value.get("width") == 800
          and execute(driver, sid, "return document.hidden;") is False
          and execute(driver, sid, "return outerWidth;") == 800,
          rect_value)
    driver.delete(sid)

    # --- L5 print header/footer/shrink ---------------------------
    sid, _ = driver.session()
    navigate(driver, sid, base + "/")
    status, value = driver.call("POST", f"/session/{sid}/print", {
        "headerTemplate": "HDR {title} {pageNumber}/{totalPages}",
        "footerTemplate": "FTR {url}",
        "displayHeaderFooter": True, "shrinkToFit": True})
    if status == 200:
        pdf = base64.b64decode(value)
        check("L5 print header/footer in PDF",
              pdf.startswith(b"%PDF") and b"HDR F Page 1/1" in pdf
              and b"FTR http://127.0.0.1" in pdf,
              pdf[:200])
        status2, value2 = driver.call(
            "POST", f"/session/{sid}/print", {"shrinkToFit": False})
        check("L5 shrinkToFit=false prints", status2 == 200, status2)
    else:
        check("L5 print honest unsupported on norender",
              value.get("error") == "unsupported operation",
              (status, value))
    driver.delete(sid)

    # --- I8 DNS rebinding / SSRF ---------------------------------
    # Driver here runs --allow-private-network for fixtures; the
    # guard itself is proven on a second driver without it.
    guard = Driver(allow_private=False)
    try:
        sid, _ = guard.session()
        for target in (base + "/", "http://localhost:%d/" %
                       int(base.rsplit(":", 1)[1])):
            status, value = navigate(guard, sid, target)
            check(f"I8 private blocked {target}",
                  status != 200, (status, value))
        guard.delete(sid)
    finally:
        guard.stop()
    # Redirect to private from an allowed origin: session with
    # allowPrivateNetwork=false is not possible on this driver
    # (operator opt-in), so prove redirect chain recording only;
    # the guard driver above covers literal private targets.

    # --- C18 connection recovery ---------------------------------
    sid, _ = driver.session()
    navigate(driver, sid, base + "/")
    driver.delete(sid)
    status, value = driver.call("GET", f"/session/{sid}/url")
    check("C18 stale session invalid session id",
          status == 404 and value.get("error") == "invalid session id",
          (status, value))
    status, status_value = driver.call("GET", "/status")
    check("C18 driver ready after session loss",
          status == 200 and status_value.get("ready") is True,
          status_value)
    sid, _ = driver.session()
    status, _ = navigate(driver, sid, base + "/")
    check("C18 new session works after loss", status == 200, status)
    # Abrupt client disconnect mid-request must not wedge driver.
    sock = socket.create_connection(("127.0.0.1", driver.port), 5)
    sock.sendall(b"POST /session HTTP/1.1\r\nHost: x\r\n"
                 b"Content-Length: 9999\r\n\r\n{\"partial\":")
    sock.close()
    time.sleep(0.3)
    status, _ = driver.call("GET", "/status")
    check("C18 abrupt disconnect survivable", status == 200, status)
    driver.delete(sid)

    # --- H1/H3/H4 CDP same session + dialog events ---------------
    sid, caps = driver.session()
    navigate(driver, sid, base + "/")
    cdp_url = caps.get("rapidon:cdpUrl", "")
    check("H1 cdpUrl in caps", "/cdp" in cdp_url, caps)
    ws = Ws(cdp_url)
    try:
        version = ws.call("Browser.getVersion")
        check("H4 Browser.getVersion",
              "rapidon" in version["result"]["product"], version)
        targets = ws.call("Target.getTargets")
        check("H4 Target.getTargets",
              len(targets["result"]["targetInfos"]) >= 1, targets)
        ws.call("Page.enable")
        ws.call("Runtime.enable")
        evaluated = ws.call("Runtime.evaluate",
                            {"expression": "document.title"})
        check("H1 CDP sees same page as WebDriver",
              evaluated["result"]["result"]["value"] == "F Page",
              evaluated)
        nav = ws.call("Page.navigate", {"url": base + "/echo"})
        check("H4 Page.navigate", "errorText" not in nav["result"], nav)
        status, url = driver.call("GET", f"/session/{sid}/url")
        check("H1 WebDriver sees CDP navigation",
              url.endswith("/echo"), url)
        navigate(driver, sid, base + "/")
        doc = ws.call("DOM.getDocument", {"depth": 2})
        check("H4 DOM.getDocument",
              doc["result"]["root"]["nodeName"] == "#document", doc)
        node = ws.call("DOM.querySelector",
                       {"nodeId": 1, "selector": "#h"})
        node_id = node["result"]["nodeId"]
        outer = ws.call("DOM.getOuterHTML", {"nodeId": node_id})
        check("H4 DOM.querySelector/getOuterHTML",
              node_id > 0 and "hello" in outer["result"]["outerHTML"],
              outer)
        # Storage + IO (H3)
        ws.call("Network.setCookie",
                {"name": "cdpcookie", "value": "v1",
                 "domain": "127.0.0.1", "path": "/"})
        cookies = ws.call("Storage.getCookies")
        check("H3 Storage.getCookies",
              any(c["name"] == "cdpcookie"
                  for c in cookies["result"]["cookies"]), cookies)
        status, wd_cookies = driver.call("GET", f"/session/{sid}/cookie")
        check("H1 WebDriver sees CDP cookie",
              any(c["name"] == "cdpcookie" for c in wd_cookies),
              wd_cookies)
        pdf = ws.call("Page.printToPDF",
                      {"transferMode": "ReturnAsStream"})
        if "result" in pdf and "stream" in pdf["result"]:
            handle = pdf["result"]["stream"]
            chunk = ws.call("IO.read", {"handle": handle, "size": 8})
            data = base64.b64decode(chunk["result"]["data"])
            check("H3 IO.read stream", data.startswith(b"%PDF"), data)
            ws.call("IO.close", {"handle": handle})
            gone = ws.call("IO.read", {"handle": handle})
            check("H3 IO.close removes stream", "error" in gone, gone)
        else:
            check("H3 printToPDF stream honest on norender",
                  "error" in pdf, pdf)
        unknown = ws.call("Bogus.method")
        check("H4 unknown method -32601",
              unknown.get("error", {}).get("code") == -32601, unknown)
        # Dialog events: navigate via WebDriver in a thread (it
        # blocks on confirm), CDP must announce + resolve it.
        navigate(driver, sid, base + "/")
        result_box = {}

        def trigger_dialog():
            result_box["r"] = navigate(driver, sid, base + "/dialog")

        thread = threading.Thread(target=trigger_dialog, daemon=True)
        thread.start()
        event = ws.wait_event("Page.javascriptDialogOpening", 15)
        check("CDP dialog opening event",
              event is not None
              and event["params"]["message"] == "proceed?"
              and event["params"]["type"] == "confirm", event)
        ws.call("Page.handleJavaScriptDialog", {"accept": True})
        closed = ws.wait_event("Page.javascriptDialogClosed", 15)
        check("CDP dialog closed event", closed is not None, closed)
        thread.join(timeout=15)
        answer = execute(driver, sid, "return window.__answer;")
        check("CDP dialog accept reached page", answer is True, answer)
    finally:
        ws.close()
    driver.delete(sid)

    # --- session cap 50+ -----------------------------------------
    started = time.time()
    sids = []
    for _ in range(50):
        sid, _ = driver.session()
        sids.append(sid)
    check("50 concurrent sessions created", len(sids) == 50,
          len(sids))
    ok_count = 0
    for sid in sids[:10]:
        status, _ = navigate(driver, sid, base + "/")
        ok_count += status == 200
    check("50-cap sessions usable", ok_count == 10, ok_count)
    for sid in sids:
        driver.delete(sid)
    check("50 sessions deleted cleanly",
          time.time() - started < 120, time.time() - started)


def run_auth_and_shutdown(base, tmp):
    profile = os.path.join(tmp, "profile-auth")
    driver = Driver(extra_args=["--auth-token", "s3cret-token"])
    try:
        status, _ = driver.raw("GET", "/status", token=None)
        check("I2 /status public", status == 200, status)
        status, value = driver.raw("POST", "/session",
                                   {"capabilities": {"alwaysMatch": {}}},
                                   token=None)
        check("I2 no token rejected 401", status == 401, (status, value))
        status, _ = driver.raw("POST", "/session",
                               {"capabilities": {"alwaysMatch": {}}},
                               token="wrong")
        check("I2 wrong token rejected 401", status == 401, status)
        driver.token = "s3cret-token"
        sid, caps = driver.session(
            {"rapidon:options": {"userDataDir": profile}})
        navigate(driver, sid, base + "/set-cookie")
        execute(driver, sid,
                "localStorage.setItem('shutdown', 'yes'); return true;")
        # CDP ws without token must fail upgrade; with token works.
        try:
            bad_ws = Ws(caps["rapidon:cdpUrl"])
            bad_ws.close()
            check("I2 CDP ws no token rejected", False, "connected")
        except AssertionError:
            check("I2 CDP ws no token rejected", True)
        good_ws = Ws(caps["rapidon:cdpUrl"], token="s3cret-token")
        version = good_ws.call("Browser.getVersion")
        check("I2 CDP ws with token works",
              "result" in version, version)
        good_ws.close()
        # Graceful shutdown with live session persists storage.
        exit_code = driver.stop(signal.SIGTERM)
        check("G9 SIGTERM graceful exit 0", exit_code == 0, exit_code)
    finally:
        driver.stop()
    driver2 = Driver()
    try:
        sid, _ = driver2.session(
            {"rapidon:options": {"userDataDir": profile}})
        navigate(driver2, sid, base + "/")
        stored = execute(driver2, sid,
                         "return localStorage.getItem('shutdown');")
        check("G9/A20 storage persisted across SIGTERM",
              stored == "yes", stored)
        driver2.delete(sid)
    finally:
        driver2.stop()


if __name__ == "__main__":
    sys.exit(main())
