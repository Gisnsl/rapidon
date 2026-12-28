#!/usr/bin/env python3
"""Round 5 (agent B) driver checks: BiDi, virtual authenticator,
remaining Selenium classic endpoints. Raw HTTP + stdlib WebSocket
client against a real rapidon-driver + local testserver.

    cargo build --release -p rapidon-webdriver
    python3 tests/round5_b_driver_test.py [path-to-rapidon-driver]

Every check is named; exit code is non-zero if any fails. The
WebAuthn assertion signature is verified cryptographically in pure
Python (P-256 ECDSA verify) — no mocks, no fabricated values.
"""
import base64
import hashlib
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
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests" / "testserver"))
import server as testserver  # noqa: E402

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} {detail if not condition else ''}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Http:
    def __init__(self, base):
        self.base = base

    def __call__(self, method, path, body=None):
        req = urllib.request.Request(
            self.base + path, method=method,
            data=json.dumps(body or {}).encode() if method != "GET" else None,
            headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                return resp.status, json.load(resp)
        except urllib.error.HTTPError as exc:
            return exc.code, json.load(exc)


class Ws:
    """Minimal RFC 6455 client (masked frames)."""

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

    def command(self, method, params=None, timeout=15):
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
            assert message.get("id") == message_id, message
            return message
        raise TimeoutError(method)

    def wait_event(self, method, timeout=10):
        for event in self.events:
            if event["method"] == method:
                self.events.remove(event)
                return event
        deadline = time.time() + timeout
        while time.time() < deadline:
            message = self._recv_message(timeout=max(1, deadline - time.time()))
            if message.get("type") == "event":
                if message["method"] == method:
                    return message
                self.events.append(message)
        return None

    def close(self):
        try:
            self.sock.close()
        except Exception:
            pass


# --- P-256 ECDSA verify (pure Python) --------------------------------
P = 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF
A = P - 3
B = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
GX = 0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296
GY = 0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5
N = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551


def point_add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    x1, y1 = p1
    x2, y2 = p2
    if x1 == x2 and (y1 + y2) % P == 0:
        return None
    if p1 == p2:
        lam = (3 * x1 * x1 + A) * pow(2 * y1, -1, P) % P
    else:
        lam = (y2 - y1) * pow(x2 - x1, -1, P) % P
    x = (lam * lam - x1 - x2) % P
    return x, (lam * (x1 - x) - y1) % P


def point_mul(k, point=(GX, GY)):
    result = None
    while k:
        if k & 1:
            result = point_add(result, point)
        point = point_add(point, point)
        k >>= 1
    return result


def ecdsa_verify(q, message_hash, der_sig):
    assert der_sig[0] == 0x30
    pos = 2
    assert der_sig[pos] == 0x02
    r_len = der_sig[pos + 1]
    r = int.from_bytes(der_sig[pos + 2:pos + 2 + r_len], "big")
    pos += 2 + r_len
    assert der_sig[pos] == 0x02
    s_len = der_sig[pos + 1]
    s = int.from_bytes(der_sig[pos + 2:pos + 2 + s_len], "big")
    if not (1 <= r < N and 1 <= s < N):
        return False
    z = int.from_bytes(message_hash, "big")
    w = pow(s, -1, N)
    point = point_add(point_mul(z * w % N), point_mul(r * w % N, q))
    return point is not None and point[0] % N == r


def b64url_decode(text):
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release" / "rapidon-driver")
    srv = testserver.make_server("127.0.0.1", 0)
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    port = free_port()
    proc = subprocess.Popen(
        [driver, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        env={k: v for k, v in os.environ.items()
             if k not in ("DISPLAY", "WAYLAND_DISPLAY")})
    http = Http(f"http://127.0.0.1:{port}")
    try:
        for _ in range(100):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)

        # --- session with BiDi capability ---
        status, body = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"webSocketUrl": True}}})
        value = body["value"]
        sid = value["sessionId"]
        ws_url = value["capabilities"].get("webSocketUrl", "")
        # W3C shape: session id is the last segment (the official
        # WPT BiDi client rejects /session/{id}/bidi).
        check("webSocketUrl capability returned",
              ws_url == f"ws://127.0.0.1:{port}/session/{sid}", ws_url)

        ws = Ws(ws_url)
        msg = ws.command("session.status")
        check("bidi session.status", msg["result"]["ready"] is True, msg)
        msg = ws.command("session.subscribe", {"events": [
            "browsingContext.load", "browsingContext.navigationStarted",
            "log.entryAdded", "network.responseCompleted",
            "browsingContext.contextCreated"]})
        check("bidi session.subscribe",
              msg["type"] == "success" and "subscription" in msg["result"], msg)
        msg = ws.command("session.subscribe",
                         {"events": ["bluetooth.gattConnectionAttempted"]})
        check("bidi subscribe unknown event rejected",
              msg["type"] == "error" and msg["error"] == "invalid argument", msg)

        msg = ws.command("browsingContext.getTree")
        contexts = msg["result"]["contexts"]
        check("bidi getTree", len(contexts) == 1, msg)
        ctx = contexts[0]["context"]

        msg = ws.command("browsingContext.navigate",
                         {"context": ctx, "url": base + "/js",
                          "wait": "complete"})
        check("bidi navigate", msg["result"]["url"].endswith("/js")
              and msg["result"]["navigation"], msg)
        event = ws.wait_event("browsingContext.load")
        check("bidi load event", event is not None
              and event["params"]["url"].endswith("/js"), event)
        event = ws.wait_event("network.responseCompleted")
        check("bidi network.responseCompleted event",
              event is not None
              and event["params"]["response"]["status"] == 200, event)

        # script.evaluate remote values
        msg = ws.command("script.evaluate", {
            "expression": "({a: [1, 'x', null, undefined], b: 10n, "
                          "c: new Date(0), d: /ab/gi, e: NaN})",
            "target": {"context": ctx}, "awaitPromise": False})
        result = msg["result"]["result"]
        pairs = dict(result["value"])
        check("bidi evaluate object/array/undefined",
              result["type"] == "object"
              and pairs["a"]["value"][3] == {"type": "undefined"}, result)
        check("bidi evaluate bigint/date/regexp/NaN",
              pairs["b"] == {"type": "bigint", "value": "10"}
              and pairs["c"]["type"] == "date"
              and pairs["d"]["value"]["pattern"] == "ab"
              and pairs["e"] == {"type": "number", "value": "NaN"}, result)
        msg = ws.command("script.evaluate", {
            "expression": "document.querySelector('h1')",
            "target": {"context": ctx}, "awaitPromise": False})
        node = msg["result"]["result"]
        check("bidi evaluate node sharedId",
              node["type"] == "node" and node.get("sharedId")
              and node["value"]["localName"] == "h1", node)
        msg = ws.command("script.evaluate", {
            "expression": "Promise.resolve(41 + 1)",
            "target": {"context": ctx}, "awaitPromise": True})
        check("bidi evaluate awaitPromise",
              msg["result"]["result"] == {"type": "number", "value": 42}, msg)
        msg = ws.command("script.evaluate", {
            "expression": "(() => { throw new TypeError('bidi-boom'); })()",
            "target": {"context": ctx}, "awaitPromise": False})
        check("bidi evaluate exception",
              msg["result"]["type"] == "exception"
              and "bidi-boom" in msg["result"]["exceptionDetails"]["text"], msg)

        # script.callFunction with local values + node argument
        msg = ws.command("script.callFunction", {
            "functionDeclaration": "(a, b, el) => a + b + el.tagName",
            "arguments": [{"type": "number", "value": 1},
                          {"type": "number", "value": 2},
                          {"type": "node", "sharedId": node["sharedId"]}],
            "target": {"context": ctx}, "awaitPromise": False})
        check("bidi callFunction",
              msg["result"]["result"] == {"type": "string", "value": "3H1"}, msg)

        # log.entryAdded via console hook
        http("POST", f"/session/{sid}/execute/sync",
             {"script": "console.log('bidi-log-marker', 7); "
                        "console.error('bidi-log-error'); return 1",
              "args": []})
        event = ws.wait_event("log.entryAdded")
        check("bidi log.entryAdded",
              event is not None and "bidi-log-marker" in event["params"]["text"],
              event)

        # preload script applied after driver navigation
        msg = ws.command("script.addPreloadScript", {
            "functionDeclaration": "() => { window.__preloaded = 123; }"})
        preload_id = msg["result"]["script"]
        check("bidi addPreloadScript", bool(preload_id), msg)
        http("POST", f"/session/{sid}/url", {"url": base + "/elements"})
        _, body = http("POST", f"/session/{sid}/execute/sync",
                       {"script": "return window.__preloaded", "args": []})
        check("bidi preload ran after navigation", body["value"] == 123, body)
        msg = ws.command("script.removePreloadScript",
                         {"script": preload_id})
        check("bidi removePreloadScript", msg["type"] == "success", msg)
        msg = ws.command("script.getRealms")
        check("bidi getRealms",
              len(msg["result"]["realms"]) == 1
              and msg["result"]["realms"][0]["type"] == "window", msg)

        # locateNodes / setViewport / create+close context
        msg = ws.command("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": "input"}})
        check("bidi locateNodes", len(msg["result"]["nodes"]) >= 1
              and msg["result"]["nodes"][0].get("sharedId"), msg)
        msg = ws.command("browsingContext.setViewport", {
            "context": ctx, "viewport": {"width": 800, "height": 600}})
        _, body = http("POST", f"/session/{sid}/execute/sync",
                       {"script": "return window.innerWidth", "args": []})
        check("bidi setViewport", body["value"] == 800, body)
        msg = ws.command("browsingContext.create", {"type": "tab"})
        ctx2 = msg["result"]["context"]
        check("bidi create context", bool(ctx2) and ctx2 != ctx, msg)
        event = ws.wait_event("browsingContext.contextCreated")
        check("bidi contextCreated event", event is not None, event)
        msg = ws.command("browsingContext.close", {"context": ctx2})
        check("bidi close context", msg["type"] == "success", msg)

        # storage cookies via BiDi
        http("POST", f"/session/{sid}/url", {"url": base + "/"})
        msg = ws.command("storage.setCookie", {"cookie": {
            "name": "bidi_cookie",
            "value": {"type": "string", "value": "v1"},
            "domain": "127.0.0.1", "path": "/"}})
        check("bidi storage.setCookie", msg["type"] == "success", msg)
        msg = ws.command("storage.getCookies", {})
        names = [c["name"] for c in msg["result"]["cookies"]]
        check("bidi storage.getCookies", "bidi_cookie" in names, msg)
        msg = ws.command("storage.deleteCookies",
                         {"filter": {"name": "bidi_cookie"}})
        msg = ws.command("storage.getCookies", {})
        names = [c["name"] for c in msg["result"]["cookies"]]
        check("bidi storage.deleteCookies", "bidi_cookie" not in names, msg)

        # emulation + permissions + browser + input
        msg = ws.command("emulation.setGeolocationOverride", {
            "coordinates": {"latitude": 24.7, "longitude": 46.7,
                            "accuracy": 5}})
        _, body = http("POST", f"/session/{sid}/execute/async", {
            "script": "const cb=arguments[arguments.length-1];"
                      "navigator.geolocation.getCurrentPosition("
                      "p=>cb([p.coords.latitude,p.coords.longitude]),"
                      "e=>cb('ERR '+e.message))",
            "args": []})
        check("bidi emulation geolocation",
              body["value"] == [24.7, 46.7], body)
        msg = ws.command("browser.getClientWindows")
        check("bidi browser.getClientWindows",
              len(msg["result"]["clientWindows"]) >= 1, msg)
        # network interception (round 5h: implemented, request phase).
        # A matching fetch pauses before it is sent; provideResponse
        # answers it without the origin ever seeing the request.
        ws.command("session.subscribe",
                   {"events": ["network.beforeRequestSent"]})
        msg = ws.command("network.addIntercept", {
            "phases": ["beforeRequestSent"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/bidi-intercepted"}]})
        intercept_id = msg.get("result", {}).get("intercept")
        check("bidi network.addIntercept", bool(intercept_id), msg)
        fetch_result = {}

        def do_fetch():
            _, body = http("POST", f"/session/{sid}/execute/async", {
                "script": "const cb=arguments[arguments.length-1];"
                          "fetch('/bidi-intercepted').then(r=>r.text())"
                          ".then(t=>cb(t))"
                          ".catch(e=>cb('ERR '+e.message))",
                "args": []})
            fetch_result["value"] = body.get("value")

        fetch_thread = threading.Thread(target=do_fetch)
        fetch_thread.start()
        # Buffered events from earlier in the session are
        # delivered on subscribe (round 9); wait for the
        # blocked one specifically.
        event = ws.wait_event("network.beforeRequestSent", timeout=15)
        while event is not None and not event["params"].get("isBlocked"):
            event = ws.wait_event("network.beforeRequestSent", timeout=15)
        check("bidi intercept pauses fetch (isBlocked)",
              event is not None
              and event["params"].get("isBlocked") is True
              and event["params"].get("intercepts") == [intercept_id],
              event)
        paused_id = event["params"]["request"]["request"]
        msg = ws.command("network.provideResponse", {
            "request": paused_id, "statusCode": 200,
            "headers": [{"name": "content-type",
                         "value": {"type": "string",
                                   "value": "text/plain"}}],
            "body": {"type": "string", "value": "provided-by-bidi"}})
        check("bidi network.provideResponse",
              msg["type"] == "success", msg)
        fetch_thread.join(timeout=20)
        check("bidi provided response reaches fetch",
              fetch_result.get("value") == "provided-by-bidi",
              fetch_result)
        msg = ws.command("network.removeIntercept",
                         {"intercept": intercept_id})
        check("bidi network.removeIntercept",
              msg["type"] == "success", msg)
        # Response-phase pause (round 5k N2, updated round 5m):
        # a real fetch pauses at responseStarted and
        # continueResponse overrides status/headers the page sees.
        ws.command("session.subscribe",
                   {"events": ["network.responseStarted"]})
        msg = ws.command("network.addIntercept", {
            "phases": ["responseStarted"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/api/items"}]})
        resp_intercept_id = msg.get("result", {}).get("intercept")
        check("bidi responseStarted addIntercept",
              bool(resp_intercept_id), msg)
        fetch_result.clear()

        def do_fetch_status():
            _, body = http("POST", f"/session/{sid}/execute/async", {
                "script": "const cb=arguments[arguments.length-1];"
                          "fetch('/api/items').then(async r=>cb({"
                          "status:r.status,"
                          "modified:r.headers.get('x-modified')}))"
                          ".catch(e=>cb({error:String(e)}))",
                "args": []})
            fetch_result["value"] = body.get("value")

        fetch_thread = threading.Thread(target=do_fetch_status)
        fetch_thread.start()
        event = ws.wait_event("network.responseStarted", timeout=15)
        while event is not None and not event["params"].get("isBlocked"):
            event = ws.wait_event("network.responseStarted", timeout=15)
        check("bidi responseStarted pauses fetch (isBlocked)",
              event is not None
              and event["params"].get("isBlocked") is True
              and event["params"].get("intercepts")
              == [resp_intercept_id]
              and event["params"]["response"]["status"] == 200,
              event)
        paused_id = event["params"]["request"]["request"]
        msg = ws.command("network.continueResponse", {
            "request": paused_id, "statusCode": 299,
            "headers": [{"name": "x-modified",
                         "value": {"type": "string", "value": "yes"}},
                        {"name": "content-type",
                         "value": {"type": "string",
                                   "value": "application/json"}}]})
        check("bidi network.continueResponse",
              msg["type"] == "success", msg)
        fetch_thread.join(timeout=20)
        check("bidi continued response seen by fetch",
              fetch_result.get("value") == {"status": 299,
                                            "modified": "yes"},
              fetch_result)
        msg = ws.command("network.removeIntercept",
                         {"intercept": resp_intercept_id})
        check("bidi responseStarted removeIntercept",
              msg["type"] == "success", msg)
        msg = ws.command("definitely.notAMethod")
        check("bidi unknown method",
              msg["type"] == "error" and msg["error"] == "unknown command", msg)
        ws.close()

        # standalone BiDi session.new
        ws2 = Ws(f"ws://127.0.0.1:{port}/bidi")
        msg = ws2.command("session.new", {"capabilities": {
            "alwaysMatch": {"rapidon:options": {
                "allowPrivateNetwork": True}}}})
        check("bidi standalone session.new",
              bool(msg["result"].get("sessionId")), msg)
        msg = ws2.command("browsingContext.getTree")
        check("bidi standalone getTree",
              len(msg["result"]["contexts"]) == 1, msg)
        ws2.command("session.end")
        ws2.close()

        # --- classic remaining endpoints ---
        _, body = http("GET", f"/session/{sid}/se/log/types")
        check("classic se/log/types", body["value"] == ["browser"], body)
        http("POST", f"/session/{sid}/url", {"url": base + "/elements"})
        http("POST", f"/session/{sid}/execute/sync",
             {"script": "console.warn('classic-log-marker'); return 1",
              "args": []})
        _, body = http("POST", f"/session/{sid}/se/log", {"type": "browser"})
        messages = [e["message"] for e in body["value"]]
        check("classic get_log browser",
              any("classic-log-marker" in m for m in messages), body)
        _, body = http("POST", f"/session/{sid}/element",
                       {"using": "css selector", "value": "button, input"})
        eid = list(body["value"].values())[0]
        _, role = http("GET", f"/session/{sid}/element/{eid}/computedrole")
        _, label = http("GET", f"/session/{sid}/element/{eid}/computedlabel")
        check("classic computedrole/label",
              isinstance(role["value"], str) and role["value"]
              and isinstance(label["value"], str), (role, label))
        _, body = http("GET", f"/session/{sid}/network_connection")
        check("classic network_connection get", body["value"] == 6, body)
        http("POST", f"/session/{sid}/network_connection",
             {"parameters": {"type": 1}})
        _, body = http("GET", f"/session/{sid}/network_connection")
        check("classic network_connection offline", body["value"] == 1, body)
        http("POST", f"/session/{sid}/network_connection",
             {"parameters": {"type": 6}})
        _, body = http("GET", f"/session/{sid}/orientation")
        check("classic orientation get",
              body["value"] in ("portrait-primary", "landscape-primary"), body)
        http("POST", f"/session/{sid}/orientation",
             {"orientation": "portrait"})
        _, body = http("GET", f"/session/{sid}/orientation")
        check("classic orientation set portrait",
              body["value"] == "portrait-primary", body)
        _, body = http("GET", f"/session/{sid}/contexts")
        check("classic contexts", len(body["value"]) >= 1, body)
        status, body = http("POST", f"/session/{sid}/fedcm/canceldialog", {})
        check("classic fedcm explicit unsupported",
              status == 500
              and body["value"]["error"] == "unsupported operation", body)
        status, body = http("POST", f"/session/{sid}/se/event",
                            {"eventType": "test:event", "payload": {}})
        check("classic se/event", status == 200, body)

        # --- modal dialogs freeze JS (engine round 5) ---
        http("POST", f"/session/{sid}/url", {"url": base + "/alerts"})
        _, body = http("POST", f"/session/{sid}/element",
                       {"using": "id", "value": "alert-btn"})
        eid = list(body["value"].values())[0]
        status, _ = http("POST", f"/session/{sid}/element/{eid}/click", {})
        check("dialog click returns with dialog open", status == 200)
        _, body = http("GET", f"/session/{sid}/alert/text")
        check("dialog alert text off-thread", body["value"] == "Hello Alert",
              body)
        # Default unhandledPromptBehavior is "dismiss and notify":
        # the next command dismisses the dialog and fails with
        # unexpected alert open carrying data.text (W3C handle
        # user prompts), it does not leave the dialog open.
        status, body = http("GET", f"/session/{sid}/title")
        check("dialog blocks other commands (unexpected alert open)",
              status == 500 and
              body["value"]["error"] == "unexpected alert open" and
              body["value"].get("data") == {"text": "Hello Alert"}, body)
        _, body = http("POST", f"/session/{sid}/execute/sync", {
            "script": "return document.getElementById('result').textContent",
            "args": []})
        check("dialog dismiss-and-notify resumes frozen JS",
              body["value"] == "alert done", body)

        # --- virtual authenticator ---
        status, body = http("POST", f"/session/{sid}/webauthn/authenticator", {
            "protocol": "ctap2", "transport": "internal",
            "hasResidentKey": True, "hasUserVerification": True,
            "isUserConsenting": True, "isUserVerified": True})
        auth_id = body["value"]
        check("webauthn add authenticator", status == 200 and auth_id, body)
        http("POST", f"/session/{sid}/url", {"url": base + "/"})
        create_js = """
        const cb = arguments[arguments.length - 1];
        const challenge = new Uint8Array(32);
        crypto.getRandomValues(challenge);
        window.__challenge = challenge;
        navigator.credentials.create({publicKey: {
          challenge,
          rp: {name: "RAPIDON Test", id: location.hostname},
          user: {id: new TextEncoder().encode("user-1"),
                 name: "ahmed", displayName: "Ahmed"},
          pubKeyCredParams: [{type: "public-key", alg: -7}],
          authenticatorSelection: {residentKey: "preferred",
                                   userVerification: "required"},
          timeout: 60000,
        }}).then(cred => {
          window.__credId = cred.id;
          const att = new Uint8Array(cred.response.attestationObject);
          const cdj = new TextDecoder().decode(cred.response.clientDataJSON);
          cb({id: cred.id, type: cred.type,
              attLen: att.length, clientData: cdj,
              hasPkc: typeof PublicKeyCredential});
        }).catch(e => cb("ERR " + e.name + ": " + e.message));
        """
        _, body = http("POST", f"/session/{sid}/execute/async",
                       {"script": create_js, "args": []})
        created = body["value"]
        check("webauthn credentials.create",
              isinstance(created, dict) and created.get("type") == "public-key"
              and created.get("attLen", 0) > 100, created)
        client_data = json.loads(created["clientData"])
        check("webauthn clientDataJSON",
              client_data["type"] == "webauthn.create"
              and client_data["origin"] == base, client_data)
        _, body = http(
            "GET", f"/session/{sid}/webauthn/authenticator/{auth_id}/credentials")
        credentials = body["value"]
        check("webauthn get_credentials",
              len(credentials) == 1
              and credentials[0]["rpId"] == "127.0.0.1", body)

        get_js = """
        const cb = arguments[arguments.length - 1];
        const challenge = new Uint8Array(32);
        crypto.getRandomValues(challenge);
        const b64 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf)));
        navigator.credentials.get({publicKey: {
          challenge,
          rpId: location.hostname,
          userVerification: "required",
          timeout: 60000,
        }}).then(cred => {
          cb({id: cred.id,
              authData: b64(cred.response.authenticatorData),
              signature: b64(cred.response.signature),
              clientData: new TextDecoder().decode(
                cred.response.clientDataJSON),
              userHandle: cred.response.userHandle
                ? new TextDecoder().decode(cred.response.userHandle)
                : null});
        }).catch(e => cb("ERR " + e.name + ": " + e.message));
        """
        _, body = http("POST", f"/session/{sid}/execute/async",
                       {"script": get_js, "args": []})
        assertion = body["value"]
        check("webauthn credentials.get",
              isinstance(assertion, dict)
              and assertion.get("userHandle") == "user-1", assertion)
        # Verify the assertion signature cryptographically: public
        # key from the stored PKCS#8 private key scalar.
        private_key = b64url_decode(credentials[0]["privateKey"])
        # scalar is the 32 bytes after the ECPrivateKey octet header
        marker = private_key.find(b"\x04\x20")
        scalar = int.from_bytes(private_key[marker + 2:marker + 34], "big")
        public = point_mul(scalar)
        auth_data = base64.b64decode(assertion["authData"])
        signature = base64.b64decode(assertion["signature"])
        signed = auth_data + hashlib.sha256(
            assertion["clientData"].encode()).digest()
        check("webauthn assertion signature verifies (P-256)",
              ecdsa_verify(public, hashlib.sha256(signed).digest(), signature))
        check("webauthn authData rpIdHash+flags+count",
              auth_data[:32] == hashlib.sha256(b"127.0.0.1").digest()
              and auth_data[32] & 0x01 and auth_data[32] & 0x04
              and int.from_bytes(auth_data[33:37], "big") == 1,
              auth_data.hex())
        _, body = http(
            "GET", f"/session/{sid}/webauthn/authenticator/{auth_id}/credentials")
        check("webauthn signCount incremented",
              body["value"][0]["signCount"] == 1, body)

        # remove credential / authenticator
        cred_id = credentials[0]["credentialId"]
        status, _ = http(
            "DELETE",
            f"/session/{sid}/webauthn/authenticator/{auth_id}"
            f"/credentials/{cred_id}")
        _, body = http(
            "GET", f"/session/{sid}/webauthn/authenticator/{auth_id}/credentials")
        check("webauthn remove credential",
              status == 200 and body["value"] == [], body)
        status, body = http(
            "POST", f"/session/{sid}/webauthn/authenticator/{auth_id}/credential",
            {"credentialId": "AAEC", "isResidentCredential": False,
             "rpId": "127.0.0.1", "privateKey": "bm90LWRlcg==",
             "signCount": 0})
        check("webauthn add credential rejects non-PKCS8 key",
              status == 400, body)
        status, _ = http(
            "DELETE", f"/session/{sid}/webauthn/authenticator/{auth_id}")
        check("webauthn remove authenticator", status == 200)

        http("DELETE", f"/session/{sid}")
    finally:
        proc.terminate()
        srv.shutdown()
    failed = [name for name, ok, _ in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} checks passed")
    if failed:
        print("FAILED:", ", ".join(failed))
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
