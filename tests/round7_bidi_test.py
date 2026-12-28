#!/usr/bin/env python3
"""Round 7 (task 11) BiDi checks: close the unsupported-operation
list. One check per command implemented or re-proven:

  priority list (already working, re-proven here):
    network.addIntercept/continueRequest/continueResponse/
    continueWithAuth/failRequest/provideResponse,
    network.setExtraHeaders reaching JS fetch,
    network.setCacheBehavior, browser.createUserContext/
    removeUserContext, browsingContext.setBypassCSP
  implemented in round 7:
    browsingContext.captureScreenshot clip box/element +
    origin document, includeShadowTree "open" + maxDomDepth,
    locateNodes startNodes/accessibility/innerText options,
    script channel values + script.message, reload
    ignoreCache, emulation.setTouchOverride, screencast
    resize, print shrinkToFit
  still unsupported, asserted explicit (never fake success):
    sandboxed realm, DPR != 1, bluetooth (jpeg screenshot and
    mid-session UA override were implemented in round 100% C1;
    includeShadowTree "all", promptUnload and the context locator
    were implemented in the final-8 waves and are now asserted by
    their real values below, not as unsupported)

    cargo build --profile release-dist -p rapidon-webdriver
    ulimit -v unlimited
    python3 tests/round7_bidi_test.py ./target/release-dist/rapidon-driver

Screenshot/print checks need a render build. Exit code is
non-zero if any check fails.
"""
import base64
import json
import os
import struct
import subprocess
import sys
import threading
import time
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
from round5_b_driver_test import Http, Ws, free_port  # noqa: E402

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' ' + str(detail)[:300]}")
    return bool(condition)


PAGE = """<!doctype html><html><head><title>r7</title></head><body>
<h1 id="h">Round7</h1>
<div id="box" style="width:120px;height:40px;background:#00ff00"></div>
<div id="scope-a"><span class="item">Alpha Item</span></div>
<div id="scope-b"><span class="item">Beta Item</span></div>
<button id="save-btn" aria-label="Save document">Save</button>
<div id="shadow-host"></div>
<div id="closed-host"></div>
<iframe id="child-frame" srcdoc="<p id='inner'>Inner</p>"></iframe>
<div style="height:1400px"></div>
<div id="deep" style="width:80px;height:60px;background:#ff0000"></div>
<script>
var root = document.getElementById('shadow-host')
  .attachShadow({mode: 'open'});
root.innerHTML = '<button id="shadow-btn">Shadow Button</button>';
var closedRoot = document.getElementById('closed-host')
  .attachShadow({mode: 'closed'});
closedRoot.innerHTML = '<span id="closed-span">Closed Text</span>';
</script></body></html>"""

CSP_PAGE = """<!doctype html><html><head><title>csp</title></head><body>
<h1>csp</h1><script>window.__cspRan = 'inline-ran';</script>
</body></html>"""

CACHE_PAGE = """<!doctype html><html><head><title>cache</title></head>
<body><h1>cache</h1></body></html>"""

DOC_REQUESTS = []  # (path, cache-control) for document loads


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, code, body, ctype="text/html", extra=None):
        data = body.encode() if isinstance(body, str) else body
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        for key, value in (extra or []):
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/page":
            self._send(200, PAGE)
        elif path == "/csp":
            self._send(200, CSP_PAGE, extra=[
                ("Content-Security-Policy", "script-src 'self'")])
        elif path == "/cache-page":
            DOC_REQUESTS.append(
                (path, self.headers.get("Cache-Control", "")))
            self._send(200, CACHE_PAGE)
        elif path == "/hdr":
            self._send(200, json.dumps(
                {"headers": {k.lower(): v
                             for k, v in self.headers.items()}}),
                "application/json")
        elif path == "/api/items":
            self._send(200, json.dumps({"items": ["real"]}),
                       "application/json")
        elif path == "/auth-basic":
            want = "Basic " + base64.b64encode(b"u:p").decode()
            if self.headers.get("Authorization") == want:
                self._send(200, "auth-ok", "text/plain")
            else:
                self._send(401, "auth required", "text/plain", [
                    ("WWW-Authenticate", 'Basic realm="r7"')])
        else:
            self._send(404, "nope", "text/plain")


def png_size(data_b64):
    raw = base64.b64decode(data_b64)
    assert raw[:8] == b"\x89PNG\r\n\x1a\n", raw[:16]
    width, height = struct.unpack(">II", raw[16:24])
    return width, height


def png_pixel(data_b64, x, y):
    """Decode an 8-bit RGB/RGBA PNG far enough for one pixel."""
    raw = base64.b64decode(data_b64)
    pos, idat, width, height, color = 8, b"", 0, 0, 6
    while pos < len(raw):
        length = struct.unpack(">I", raw[pos:pos + 4])[0]
        kind = raw[pos + 4:pos + 8]
        data = raw[pos + 8:pos + 8 + length]
        if kind == b"IHDR":
            width, height = struct.unpack(">II", data[:8])
            color = data[9]
        elif kind == b"IDAT":
            idat += data
        pos += 12 + length
    channels = {0: 1, 2: 3, 4: 2, 6: 4}[color]
    stride = width * channels
    pixels = zlib.decompress(idat)
    rows, prev = [], bytearray(stride)
    for row_i in range(height):
        start = row_i * (stride + 1)
        filt, line = pixels[start], bytearray(pixels[start + 1:
                                                      start + 1 + stride])
        for i in range(stride):
            left = line[i - channels] if i >= channels else 0
            up = prev[i]
            up_left = prev[i - channels] if i >= channels else 0
            if filt == 1:
                line[i] = (line[i] + left) & 0xFF
            elif filt == 2:
                line[i] = (line[i] + up) & 0xFF
            elif filt == 3:
                line[i] = (line[i] + (left + up) // 2) & 0xFF
            elif filt == 4:
                p = left + up - up_left
                pa, pb, pc = abs(p - left), abs(p - up), abs(p - up_left)
                pred = left if pa <= pb and pa <= pc else (
                    up if pb <= pc else up_left)
                line[i] = (line[i] + pred) & 0xFF
        rows.append(bytes(line))
        prev = line
    off = x * channels
    return tuple(rows[y][off:off + channels])


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release-dist" / "rapidon-driver")
    srv = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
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
        for _ in range(200):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)
        status, body = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"webSocketUrl": True}}})
        sid = body["value"]["sessionId"]
        ws = Ws(body["value"]["capabilities"]["webSocketUrl"])

        def cmd(method, params=None, timeout=25):
            return ws.command(method, params or {}, timeout)

        def ok(method, params=None, timeout=25):
            msg = cmd(method, params, timeout)
            assert msg.get("type") == "success", (method, msg)
            return msg["result"]

        def evaluate(expression, **extra):
            params = {"expression": expression,
                      "target": {"context": ctx},
                      "awaitPromise": extra.pop("awaitPromise", False)}
            params.update(extra)
            return ok("script.evaluate", params)

        def value(expression, **extra):
            result = evaluate(expression, **extra)
            assert result["type"] == "success", result
            return result["result"].get("value")

        def fetch_async(url, store):
            script = (
                "const cb = arguments[arguments.length - 1];"
                f"fetch({json.dumps(url)})"
                ".then(r => r.text().then(t => cb(r.status + ':' + t)))"
                ".catch(e => cb('error:' + e));")
            status, body = http(
                "POST", f"/session/{sid}/execute/async",
                {"script": script, "args": []})
            store["value"] = body.get("value")

        def fetch_and_wait(url, timeout=15):
            store = {}
            fetch_async(url, store)
            return store.get("value")

        def start_fetch(url):
            store = {}
            thread = threading.Thread(
                target=fetch_async, args=(url, store), daemon=True)
            thread.start()
            return thread, store

        def join_fetch(thread, store, timeout=25):
            thread.join(timeout=timeout)
            return store.get("value", "timeout")

        def blocked(method, needle, timeout=15):
            deadline = time.time() + timeout
            while time.time() < deadline:
                try:
                    event = ws.wait_event(method, timeout=2)
                except (TimeoutError, OSError):
                    continue
                if event and event["params"].get("isBlocked") and \
                        needle in event["params"]["request"]["url"]:
                    return event
            return None

        ctx = ok("browsingContext.getTree")["contexts"][0]["context"]
        ok("session.subscribe", {"events": [
            "network.beforeRequestSent", "network.responseStarted",
            "network.authRequired", "script.message",
            "browsingContext.screencastFrame"]})
        ok("browsingContext.navigate",
           {"context": ctx, "url": base + "/page", "wait": "complete"})

        # ---- priority: intercept pause/continue family ----
        iid = ok("network.addIntercept", {
            "phases": ["beforeRequestSent"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/api/items"}]})["intercept"]
        thread, store = start_fetch("/api/items")
        event = blocked("network.beforeRequestSent", "/api/items")
        check("addIntercept pauses fetch (beforeRequestSent)",
              event is not None)
        ok("network.provideResponse", {
            "request": event["params"]["request"]["request"],
            "statusCode": 200,
            "headers": [{"name": "content-type", "value": {
                "type": "string", "value": "application/json"}}],
            "body": {"type": "string",
                     "value": json.dumps({"items": ["provided"]})}})
        got = join_fetch(thread, store)
        check("provideResponse delivers mocked body",
              got == '200:{"items": ["provided"]}', got)
        ok("network.removeIntercept", {"intercept": iid})

        iid = ok("network.addIntercept", {
            "phases": ["beforeRequestSent"],
            "urlPatterns": [{"type": "string", "pattern": "/hdr"}]}
        )["intercept"]
        thread, store = start_fetch("/hdr")
        event = blocked("network.beforeRequestSent", "/hdr")
        ok("network.continueRequest", {
            "request": event["params"]["request"]["request"],
            "headers": [{"name": "x-continued", "value": {
                "type": "string", "value": "yes"}}]})
        got = join_fetch(thread, store)
        check("continueRequest reaches server with new header",
              '"x-continued": "yes"' in str(got), got)
        ok("network.removeIntercept", {"intercept": iid})

        iid = ok("network.addIntercept", {
            "phases": ["beforeRequestSent"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/api/items"}]})["intercept"]
        thread, store = start_fetch("/api/items")
        event = blocked("network.beforeRequestSent", "/api/items")
        ok("network.failRequest", {
            "request": event["params"]["request"]["request"]})
        got = join_fetch(thread, store)
        check("failRequest rejects fetch",
              str(got).startswith("error:"), got)
        ok("network.removeIntercept", {"intercept": iid})

        iid = ok("network.addIntercept", {
            "phases": ["responseStarted"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/api/items"}]})["intercept"]
        thread, store = start_fetch("/api/items")
        event = blocked("network.responseStarted", "/api/items")
        ok("network.continueResponse", {
            "request": event["params"]["request"]["request"],
            "statusCode": 299})
        got = join_fetch(thread, store)
        check("continueResponse overrides status",
              str(got).startswith("299:"), got)
        ok("network.removeIntercept", {"intercept": iid})

        iid = ok("network.addIntercept", {
            "phases": ["authRequired"],
            "urlPatterns": [{"type": "string",
                             "pattern": "/auth-basic"}]})["intercept"]
        thread, store = start_fetch("/auth-basic")
        event = blocked("network.authRequired", "/auth-basic")
        check("authRequired pauses with challenge", event is not None)
        ok("network.continueWithAuth", {
            "request": event["params"]["request"]["request"],
            "action": "provideCredentials",
            "credentials": {"type": "password",
                            "username": "u", "password": "p"}})
        got = join_fetch(thread, store)
        check("continueWithAuth delivers 200", got == "200:auth-ok", got)
        ok("network.removeIntercept", {"intercept": iid})

        # ---- priority: extra headers / cache / contexts / CSP ----
        ok("network.setExtraHeaders", {"headers": [
            {"name": "X-R7", "value": {"type": "string",
                                       "value": "yes"}}]})
        got = fetch_and_wait("/hdr")
        check("setExtraHeaders reaches JS fetch",
              '"x-r7": "yes"' in str(got), got)
        ok("network.setExtraHeaders", {"headers": []})

        ok("network.setCacheBehavior", {"cacheBehavior": "bypass"})
        got = fetch_and_wait("/hdr")
        check("setCacheBehavior bypass sends no-cache",
              "no-cache" in str(got), got)
        ok("network.setCacheBehavior", {"cacheBehavior": "default"})

        uc = ok("browser.createUserContext", {})["userContext"]
        contexts = ok("browser.getUserContexts")["userContexts"]
        check("createUserContext listed",
              any(c["userContext"] == uc for c in contexts), contexts)
        ok("browser.removeUserContext", {"userContext": uc})
        contexts = ok("browser.getUserContexts")["userContexts"]
        check("removeUserContext unlisted",
              all(c["userContext"] != uc for c in contexts), contexts)

        ok("browsingContext.navigate",
           {"context": ctx, "url": base + "/csp", "wait": "complete"})
        check("CSP blocks inline script by default",
              value("window.__cspRan || null") is None)
        ok("browsingContext.setBypassCSP", {"bypass": True})
        ok("browsingContext.reload", {"context": ctx})
        check("setBypassCSP true lets inline script run",
              value("window.__cspRan || null") == "inline-ran")
        ok("browsingContext.setBypassCSP", {"bypass": False})
        ok("browsingContext.reload", {"context": ctx})
        check("setBypassCSP false restores the gate",
              value("window.__cspRan || null") is None)

        ok("browsingContext.navigate",
           {"context": ctx, "url": base + "/page", "wait": "complete"})

        # ---- round 7: screenshot clip / document origin ----
        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx,
            "clip": {"type": "box", "x": 0, "y": 0,
                     "width": 100, "height": 50}})["data"]
        check("screenshot clip box is 100x50",
              png_size(shot) == (100, 50), png_size(shot))

        box_node = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": "#box"}})["nodes"][0]
        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx,
            "clip": {"type": "element",
                     "element": {"sharedId": box_node["sharedId"]}}
        })["data"]
        check("screenshot clip element is element size 120x40",
              png_size(shot) == (120, 40), png_size(shot))
        check("screenshot clip element pixels are the element",
              png_pixel(shot, 60, 20)[:3] == (0, 255, 0),
              png_pixel(shot, 60, 20))

        deep_node = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": "#deep"}})["nodes"][0]
        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx,
            "clip": {"type": "element",
                     "element": {"sharedId": deep_node["sharedId"]}}
        })["data"]
        check("screenshot clip below-fold element 80x60 red",
              png_size(shot) == (80, 60)
              and png_pixel(shot, 40, 30)[:3] == (255, 0, 0),
              (png_size(shot), png_pixel(shot, 40, 30)))
        check("scroll restored after element clip",
              value("window.scrollY") == 0, value("window.scrollY"))

        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx, "origin": "document",
            "clip": {"type": "box", "x": 0, "y": 1500,
                     "width": 50, "height": 50}})["data"]
        check("screenshot document-origin box below fold",
              png_size(shot) == (50, 50), png_size(shot))

        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx, "origin": "document"})["data"]
        width, height = png_size(shot)
        check("screenshot origin document is full height",
              height > 1400, (width, height))

        # Round-100% C1 implemented jpeg screenshots; the old
        # "explicit unsupported" expectation is obsolete. Verify real
        # JPEG bytes (SOI marker) instead of weakening the check.
        msg = cmd("browsingContext.captureScreenshot", {
            "context": ctx, "format": {"type": "image/jpeg"}})
        jpeg = base64.b64decode(msg.get("result", {}).get("data", ""))
        check("screenshot jpeg returns real JPEG bytes",
              jpeg[:2] == b"\xff\xd8" and len(jpeg) > 100,
              (msg.get("error"), len(jpeg)))

        # ---- round 7: shadow serialization ----
        result = evaluate(
            "document.getElementById('shadow-host')",
            serializationOptions={"includeShadowTree": "open",
                                  "maxDomDepth": 3})
        node = result["result"]
        shadow = node["value"].get("shadowRoot") or {}
        shadow_children = (shadow.get("value") or {}).get("children") or []
        check("includeShadowTree open returns shadow root",
              shadow.get("value", {}).get("nodeType") == 11
              and len(shadow_children) == 1, node)
        btn_attrs = dict(
            shadow_children[0]["value"].get("attributes") or [])
        check("shadow child serialized with attributes",
              btn_attrs.get("id") == "shadow-btn", shadow_children)

        # Final-8: "none" still serializes the shadow-root node itself
        # (nodeType 11 + childNodeCount, per WPT serialization_options)
        # but with no children; the old "no shadowRoot key" expectation
        # predated spec-shaped node serialization.
        result = evaluate(
            "document.getElementById('shadow-host')",
            serializationOptions={"includeShadowTree": "none",
                                  "maxDomDepth": 1})
        none_shadow = (result["result"]["value"].get("shadowRoot")
                       or {}).get("value") or {}
        check("includeShadowTree none: shadow node without children",
              none_shadow.get("nodeType") == 11
              and none_shadow.get("childNodeCount") == 1
              and none_shadow.get("mode") == "open"
              and "children" not in none_shadow, result)

        # Final-8: "all" is implemented, including closed roots; assert
        # the real serialized closed tree instead of unsupported.
        result = evaluate(
            "document.getElementById('closed-host')",
            serializationOptions={"includeShadowTree": "all",
                                  "maxDomDepth": 3})
        all_shadow = (result["result"]["value"].get("shadowRoot")
                      or {}).get("value") or {}
        all_children = all_shadow.get("children") or []
        raw_attrs = (all_children[0]["value"].get("attributes")
                     if all_children else None) or []
        all_attrs = raw_attrs if isinstance(raw_attrs, dict) \
            else dict(raw_attrs)
        check("includeShadowTree all serializes closed shadow tree",
              all_shadow.get("nodeType") == 11
              and all_shadow.get("mode") == "closed"
              and len(all_children) == 1
              and all_attrs.get("id") == "closed-span", result)

        result = evaluate(
            "document.getElementById('scope-a')",
            serializationOptions={"maxDomDepth": 0})
        check("maxDomDepth 0 has no children",
              "children" not in result["result"]["value"], result)
        result = evaluate(
            "document.getElementById('scope-a')",
            serializationOptions={"maxDomDepth": 1})
        children = result["result"]["value"].get("children") or []
        check("maxDomDepth 1 expands one level",
              len(children) == 1
              and children[0]["value"]["localName"] == "span"
              and "children" not in children[0]["value"], result)

        # ---- round 7: locateNodes ----
        scope = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": "#scope-b"}})["nodes"][0]
        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": ".item"},
            "startNodes": [{"sharedId": scope["sharedId"]}]})["nodes"]
        check("locateNodes startNodes scopes css",
              len(nodes) == 1, nodes)
        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": ".item"}})["nodes"]
        check("locateNodes unscoped finds both",
              len(nodes) == 2, nodes)
        check("locateNodes childNodeCount is real",
              nodes[0]["value"]["childNodeCount"] == 1, nodes[0])

        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "accessibility", "value": {
                "name": "Save document", "role": "button"}}})["nodes"]
        check("locateNodes accessibility name+role",
              len(nodes) == 1
              and nodes[0]["value"]["localName"] == "button", nodes)
        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "accessibility",
                        "value": {"role": "heading"}}})["nodes"]
        check("locateNodes accessibility role only",
              len(nodes) == 1, nodes)

        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "innerText", "value": "alpha",
                        "matchType": "partial",
                        "ignoreCase": True}})["nodes"]
        check("locateNodes innerText partial+ignoreCase",
              any(n["value"]["localName"] == "span" for n in nodes),
              nodes)

        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "xpath",
                        "value": "//span[@class='item']"}})["nodes"]
        check("locateNodes xpath", len(nodes) == 2, nodes)
        msg = cmd("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "css", "value": "div["}})
        check("locateNodes invalid css is invalid selector",
              msg.get("error") == "invalid selector", msg)
        msg = cmd("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "xpath", "value": "//div["}})
        check("locateNodes invalid xpath is invalid selector",
              msg.get("error") == "invalid selector", msg)

        # ---- round 7: print / reload / touch / screencast ----
        pdf = ok("browsingContext.print", {
            "context": ctx, "shrinkToFit": False})["data"]
        check("print shrinkToFit false returns PDF",
              base64.b64decode(pdf)[:4] == b"%PDF")
        pdf = ok("browsingContext.print", {
            "context": ctx, "shrinkToFit": True})["data"]
        check("print shrinkToFit true returns PDF",
              base64.b64decode(pdf)[:4] == b"%PDF")

        ok("browsingContext.navigate", {
            "context": ctx, "url": base + "/cache-page",
            "wait": "complete"})
        DOC_REQUESTS.clear()
        ok("browsingContext.reload",
           {"context": ctx, "ignoreCache": True})
        check("reload ignoreCache sends no-cache",
              DOC_REQUESTS
              and "no-cache" in DOC_REQUESTS[-1][1], DOC_REQUESTS)
        DOC_REQUESTS.clear()
        ok("browsingContext.reload", {"context": ctx})
        check("reload after ignoreCache restores cache behavior",
              DOC_REQUESTS
              and "no-cache" not in DOC_REQUESTS[-1][1], DOC_REQUESTS)
        ok("browsingContext.navigate",
           {"context": ctx, "url": base + "/page", "wait": "complete"})

        ok("emulation.setTouchOverride", {"maxTouchPoints": 5})
        check("setTouchOverride sets navigator.maxTouchPoints",
              value("navigator.maxTouchPoints") == 5,
              value("navigator.maxTouchPoints"))
        ok("emulation.setTouchOverride", {"maxTouchPoints": None})
        check("setTouchOverride null clears",
              value("navigator.maxTouchPoints") != 5,
              value("navigator.maxTouchPoints"))

        ws.events.clear()
        screencast = ok("browsingContext.startScreencast", {
            "context": ctx,
            "resize": {"width": 320, "height": 200}})["screencast"]
        event = ws.wait_event("browsingContext.screencastFrame",
                              timeout=15)
        check("screencast resize frame is 320x200",
              event is not None
              and png_size(event["params"]["frame"]) == (320, 200),
              event and png_size(event["params"]["frame"]))
        ok("browsingContext.stopScreencast",
           {"screencast": screencast})

        # ---- round 7: script channel ----
        preload = ok("script.addPreloadScript", {
            "functionDeclaration":
                "(ch) => ch.sendMessage({hello: 'preload'})",
            "arguments": [{"type": "channel",
                           "value": {"channel": "r7-preload"}}],
        })["script"]
        ws.events.clear()
        ok("browsingContext.navigate",
           {"context": ctx, "url": base + "/page", "wait": "complete"})
        event = ws.wait_event("script.message", timeout=15)
        data = (event or {}).get("params", {}).get("data", {})
        pairs = dict(data.get("value") or [])
        check("preload channel sends script.message",
              event is not None
              and event["params"]["channel"] == "r7-preload"
              and pairs.get("hello", {}).get("value") == "preload",
              event)
        ok("script.removePreloadScript", {"script": preload})

        ws.events.clear()
        ok("script.callFunction", {
            "functionDeclaration":
                "(ch) => { ch.sendMessage('direct'); return 1; }",
            "arguments": [{"type": "channel",
                           "value": {"channel": "r7-direct"}}],
            "target": {"context": ctx}, "awaitPromise": False})
        event = ws.wait_event("script.message", timeout=15)
        check("callFunction channel sends script.message",
              event is not None
              and event["params"]["channel"] == "r7-direct"
              and event["params"]["data"] == {
                  "type": "string", "value": "direct"}, event)

        # ---- still unsupported: explicit, never fake ----
        for name, method, params in [
            ("sandboxed realm", "script.evaluate", {
                "expression": "1", "awaitPromise": False,
                "target": {"context": ctx, "sandbox": "s1"}}),
            ("DPR 2", "browsingContext.setViewport", {
                "context": ctx,
                "viewport": {"width": 800, "height": 600},
                "devicePixelRatio": 2}),
            # UA override + jpeg screenshot: implemented in the
            # round-100% C1 work (tests/round100_c1_test.py).
            # Bluetooth: out of scope by owner decision, explicit
            # unsupported is the asserted behavior.
            ("bluetooth module", "bluetooth.simulateAdapter",
             {"context": ctx, "state": "powered-on"}),
        ]:
            msg = cmd(method, params)
            check(f"{name} stays explicit unsupported",
                  msg.get("error") == "unsupported operation", msg)

        # Final-8: context locator is implemented via iframe child
        # contexts; assert it returns the child frame's windowproxy.
        tree = ok("browsingContext.getTree", {})["contexts"]
        top = next((c for c in tree if c["context"] == ctx), {})
        children = top.get("children") or []
        nodes = ok("browsingContext.locateNodes", {
            "context": ctx,
            "locator": {"type": "context",
                        "value": {"context":
                                  children[0]["context"]}}})["nodes"] \
            if children else []
        check("context locator returns child frame windowproxy",
              len(children) == 1 and len(nodes) == 1
              and nodes[0].get("type") == "windowproxy"
              and nodes[0].get("value", {}).get("context")
              == children[0]["context"], (tree, nodes))

        # Final-8: promptUnload close is implemented (real beforeunload
        # gate); closing the last context ends the session. Assert the
        # success and the session actually being gone. Runs last.
        msg = cmd("browsingContext.close",
                  {"context": ctx, "promptUnload": True})
        after = cmd("browsingContext.getTree", {})
        check("promptUnload close succeeds and ends session",
              msg.get("type") == "success"
              and after.get("error") == "invalid session id",
              (msg, after))

        http("DELETE", f"/session/{sid}")
    finally:
        proc.terminate()
        srv.shutdown()
    failed = [name for name, ok_ in RESULTS if not ok_]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} checks passed")
    if failed:
        print("FAILED:", ", ".join(failed))
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
