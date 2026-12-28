#!/usr/bin/env python3
"""Accuracy-audit regression checks (silent approximations).

    python3 tests/accuracy_audit_test.py [path-to-rapidon-driver]

Each check pins a value/shape that was measurably wrong against
the spec while the command itself returned 200:

- get element text returned the text of display:none / hidden /
  visibility:hidden elements (and of elements under a
  display:none ancestor, and <script>/<style>), where rendered
  text is ""; a visibility:visible child of a hidden parent was
  reported not-displayed and its parent's text included the
  hidden text.
- computedlabel returned text content for a generic <div>
  (accName prohibits naming for generic; name-from-content only
  applies to specific roles).
- execute/sync `return document` must carry the legacy-unforgeable
  own enumerable `location` key (WPT execute_script/node
  test_node_type[document]); pinned as {location: <href>}.
- HAR entries carried postData {mimeType: octet-stream, text: ""}
  on bodyless GETs, entry `time` was an integer-rounded duration
  unrelated to the timings split, and a 400ms server delay was
  attributed to timings.send with wait == 0.
- BiDi network.responseStarted/responseCompleted carried the
  request-start timestamp copied from beforeRequestSent.

They fail on the pre-fix binary and pass after the fix.
"""
import json
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIVER = sys.argv[1] if len(sys.argv) > 1 else str(
    ROOT / "target" / "classic-verify" / "render-build"
    / "release-dist" / "rapidon-driver")
sys.path.insert(0, str(ROOT / "tests"))
from round5_b_driver_test import Ws  # noqa: E402

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' ' + str(detail)[:300]}")
    return bool(condition)


PAGE = """<!doctype html><title>Accuracy</title><body>
<div id="vis">visible <span style="display:none">gone</span> end</div>
<div id="dn" style="display:none">secret-dn</div>
<div id="ha" hidden>secret-ha</div>
<div id="vh" style="visibility:hidden">secret-vh</div>
<div style="display:none"><div id="anc">secret-anc</div></div>
<div id="vparent" style="visibility:hidden"><span id="vchild"
  style="visibility:visible">seen</span>hidden-text</div>
<script id="scr">var x = 1;</script>
<style id="sty">#vis { color: red; }</style>
<div id="generic">generic text</div>
<button id="btn">Button text</button>
<div id="aria" aria-label="Aria name">inner</div>
<script>
fetch('/slow', {method: 'POST',
  headers: {'Content-Type': 'application/json'},
  body: '{"k":1}'}).then(r => r.text())
  .then(t => { window.slowDone = t; });
fetch('/slowget').then(r => r.text())
  .then(t => { window.slowGetDone = t; });
</script></body>"""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/slowget":
            time.sleep(0.4)
            body = b"slow-get"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        body = PAGE.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        self.rfile.read(n)
        time.sleep(0.4)
        body = b'{"ok":true}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    port = free_port()
    proc = subprocess.Popen(
        [DRIVER, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    origin = f"http://127.0.0.1:{port}"

    def req(method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(
            origin + path, data=data, method=method,
            headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(request, timeout=30) as resp:
                return resp.status, json.loads(resp.read() or b"null")
        except urllib.error.HTTPError as e:
            return e.code, json.loads(e.read() or b"null")

    try:
        for _ in range(100):
            try:
                status, _ = req("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)
        _, session = req("POST", "/session", {"capabilities": {
            "alwaysMatch": {"webSocketUrl": True,
                            "rapidon:options":
                                {"captureNetwork": True}}}})
        sid = session["value"]["sessionId"]
        caps = session["value"]["capabilities"]
        s = f"/session/{sid}"

        def cmd(method, path, body=None):
            status, value = req(method, s + path, body)
            assert status == 200, (method, path, status, value)
            return value["value"]

        def find(selector):
            value = cmd("POST", "/element",
                        {"using": "css selector", "value": selector})
            return list(value.values())[0]

        cmd("POST", "/url", {"url": base + "/"})
        # Wait for the delayed fetch to land in capture.
        for _ in range(100):
            done = cmd("POST", "/execute/sync",
                       {"script": "return window.slowDone && "
                                  "window.slowGetDone || null",
                        "args": []})
            if done:
                break
            time.sleep(0.1)

        # --- rendered text / displayed -------------------------
        check("visible text excludes hidden descendants",
              cmd("GET", f"/element/{find('#vis')}/text")
              == "visible end")
        for selector in ("#dn", "#ha", "#vh", "#anc", "#scr",
                         "#sty"):
            eid = find(selector)
            check(f"hidden {selector} text is empty",
                  cmd("GET", f"/element/{eid}/text") == "",
                  repr(cmd("GET", f"/element/{eid}/text")))
            check(f"hidden {selector} not displayed",
                  cmd("GET", f"/element/{eid}/displayed") is False)
        vchild = find("#vchild")
        check("visibility:visible child is displayed",
              cmd("GET", f"/element/{vchild}/displayed") is True)
        check("visibility:visible child text",
              cmd("GET", f"/element/{vchild}/text") == "seen")
        check("hidden parent text is only the visible child",
              cmd("GET", f"/element/{find('#vparent')}/text")
              == "seen",
              repr(cmd("GET", f"/element/{find('#vparent')}/text")))

        # --- computed label ------------------------------------
        check("generic div has no computed label",
              cmd("GET", f"/element/{find('#generic')}/computedlabel")
              == "",
              repr(cmd("GET",
                       f"/element/{find('#generic')}/computedlabel")))
        check("button label from content",
              cmd("GET", f"/element/{find('#btn')}/computedlabel")
              == "Button text")
        check("aria-label wins",
              cmd("GET", f"/element/{find('#aria')}/computedlabel")
              == "Aria name")

        # --- execute serialization -----------------------------
        doc_result = cmd("POST", "/execute/sync",
                         {"script": "return document", "args": []})
        check("return document serializes with location href",
              isinstance(doc_result, dict)
              and doc_result.get("location") == base + "/",
              repr(doc_result))

        # --- capture / HAR -------------------------------------
        har = cmd("GET", "/rapidon/network/har")
        entries = har["log"]["entries"]
        get_entry = next(e for e in entries
                         if e["request"]["method"] == "GET")
        post_entry = next(e for e in entries
                          if e["request"]["method"] == "POST")
        check("HAR bodyless GET has no postData",
              "postData" not in get_entry["request"],
              json.dumps(get_entry["request"].get("postData")))
        check("HAR POST postData mimeType is the real one",
              post_entry["request"]["postData"]["mimeType"]
              == "application/json",
              json.dumps(post_entry["request"].get("postData")))
        for label, entry in (("GET", get_entry),
                             ("POST", post_entry)):
            timings = entry["timings"]
            total = sum(v for k, v in timings.items()
                        if k != "ssl" and v >= 0)
            check(f"HAR {label} time equals timings sum",
                  abs(entry["time"] - total) < 1.0,
                  f"time={entry['time']} sum={total} {timings}")
        timings = post_entry["timings"]
        check("HAR server delay is wait, not send",
              timings["wait"] > 300 and timings["send"] < 100,
              json.dumps(timings))
        slow_get = next(e for e in entries
                        if e["request"]["url"].endswith("/slowget"))
        timings = slow_get["timings"]
        check("HAR bodyless GET delay is wait, not send",
              timings["wait"] > 300 and timings["send"] < 100,
              json.dumps(timings))
        check("HAR bodyless slow GET has no postData",
              "postData" not in slow_get["request"])

        # --- BiDi network event timestamps ---------------------
        ws = Ws(caps["webSocketUrl"])

        def bidi(method, params=None):
            reply = ws.command(method, params or {})
            assert reply.get("type") == "success", (method, reply)
            return reply["result"]

        bidi("session.subscribe", {"events": [
            "network.beforeRequestSent",
            "network.responseStarted",
            "network.responseCompleted"]})
        tree = bidi("browsingContext.getTree")
        ctx = tree["contexts"][0]["context"]
        ws.events.clear()
        bidi("browsingContext.navigate",
             {"context": ctx, "url": base + "/", "wait": "complete"})
        time.sleep(0.8)
        bidi("browsingContext.getTree")  # flush pending events
        slow = {}
        for event in ws.events:
            params = event.get("params", {})
            url = (params.get("request") or {}).get("url", "")
            if url.endswith("/slow"):
                slow[event["method"]] = params["timestamp"]
        check("BiDi slow fetch produced all three network events",
              len(slow) == 3, json.dumps(slow))
        if len(slow) == 3:
            before = slow["network.beforeRequestSent"]
            started = slow["network.responseStarted"]
            completed = slow["network.responseCompleted"]
            check("BiDi responseStarted after request sent "
                  "(server delay visible)",
                  started - before > 300,
                  f"before={before} started={started}")
            check("BiDi responseCompleted >= responseStarted",
                  completed >= started,
                  f"started={started} completed={completed}")

        req("DELETE", s)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
        server.shutdown()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
