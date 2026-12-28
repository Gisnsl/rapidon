#!/usr/bin/env python3
"""Print + screenshot cluster checks (WPT classic print 17,
take_screenshot 2, take_element_screenshot 7 failures, round9 raw).

    python3 tests/print_screenshot_cluster_test.py [path-to-rapidon-driver]

Pins the real failures: iframe content was not composited into
screenshots at all (white box), and element-screenshot scrolling
used block:center instead of the WebDriver spec's scroll-into-view
(block:end, inline:nearest, only when not already in view), which
clipped the target inside its scroll container. Print checks guard
orientation/background/pageRanges at the PDF level; the pdf.js
rendering checks live in the WPT subset itself (the harness must
serve /print_pdf_runner.html and /_pdf_js/* like wptrunner does).
"""
import base64
import json
import re
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIVER = sys.argv[1] if len(sys.argv) > 1 else str(
    ROOT / "target" / "print-cluster" / "release" / "rapidon-driver")

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


REF_STYLE = """<style>#outer{display:block;margin:0;border:0;width:200px;height:200px}
  #content{display:block;margin:0;border:0;width:100px;height:100px;background:green}</style>"""
INNER = ("<!doctype html><style>body{margin:0}div{display:block;margin:0;border:0;"
         "width:100px;height:100px;background:green}</style>"
         "<div id='content'>Lorem ipsum dolor sit amet.</div>")
OUTER = "<style>iframe{display:block;margin:0;border:0;width:200px;height:200px}</style>"
VM = '<meta name="viewport" content="width=device-width,initial-scale=1">'
QUAD = ("<!doctype html><style>body{margin:0}</style>"
        '<div id="quadrants" style="display:grid;width:200px;'
        'grid-template:100px 100px/100px 100px">'
        '<div style="background:red"></div><div style="background:lime"></div>'
        '<div style="background:blue"></div><div style="background:yellow"></div></div>')


def main():
    pages = {}

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            body = pages.get(self.path, "<!doctype html>404").encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    http_port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    origin = f"http://127.0.0.1:{http_port}"
    pages.update({
        "/inner.html": INNER,
        "/quad.html": QUAD,
        "/ref.html": "<!doctype html>" + VM + REF_STYLE +
                     "<div id='outer'><div id='content'>Lorem ipsum dolor sit amet.</div></div>",
        "/outer.html": "<!doctype html>" + VM + OUTER +
                       f"<iframe src='{origin}/inner.html'></iframe>",
        "/ref2.html": "<!doctype html>" + REF_STYLE +
                      "<div id='outer'><div id='content'>Lorem ipsum dolor sit amet.</div></div>",
        "/outer2.html": "<!doctype html>" + OUTER +
                        f"<iframe src='{origin}/inner.html'></iframe>",
        "/zoomref.html": "<!doctype html><div style='zoom:2'>" + QUAD + "</div>",
        "/zoomouter.html": "<!doctype html>" + OUTER +
                           f"<div style='zoom:2'><iframe src='{origin}/quad.html'></iframe></div>",
        "/scroll.html": """<!doctype html><style>
            .scroll-container{display:block;overflow-y:scroll;scroll-behavior:smooth;height:200px}
            input{margin-top:2000vh}</style>
            <input id="reference" type="text" size="20" value="foo">
            <div class="scroll-container"><input id="target" type="text" size="20" value="foo"></div>""",
        "/print.html": "<!doctype html><style>div{page-break-after:always}</style>" +
                       "".join(f"<div>Page {i}</div>" for i in range(1, 11)),
        "/bg.html": "<!doctype html><style>:root{background-color:black}</style>",
    })

    port = free_port()
    base = f"http://127.0.0.1:{port}"
    proc = subprocess.Popen(
        [DRIVER, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def req(method, path, body=None):
        request = urllib.request.Request(
            base + path, method=method,
            data=json.dumps(body).encode() if body is not None else None,
            headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(request, timeout=60) as resp:
                return resp.status, json.loads(resp.read() or b"{}")
        except urllib.error.HTTPError as err:
            return err.code, json.loads(err.read() or b"{}")

    try:
        for _ in range(150):
            try:
                req("GET", "/status")
                break
            except Exception:
                time.sleep(0.2)
        _, session = req("POST", "/session",
                         {"capabilities": {"alwaysMatch": {}}})
        sid = session["value"]["sessionId"]

        def nav(path):
            req("POST", f"/session/{sid}/url", {"url": origin + path})

        def find(css):
            _, r = req("POST", f"/session/{sid}/element",
                       {"using": "css selector", "value": css})
            return list(r["value"].values())[0]

        def eshot(eid):
            return req("GET", f"/session/{sid}/element/{eid}/screenshot")[1]["value"]

        def shot():
            return req("GET", f"/session/{sid}/screenshot")[1]["value"]

        def script(src):
            return req("POST", f"/session/{sid}/execute/sync",
                       {"script": src, "args": []})[1]["value"]

        def frame(eid):
            _, r = req("POST", f"/session/{sid}/element",
                       {"using": "css selector", "value": "iframe"})
            key = list(r["value"].keys())[0]
            req("POST", f"/session/{sid}/frame",
                {"id": {key: eid} if eid else None})

        # take_element_screenshot/iframe test_frame_element
        nav("/ref.html")
        ref = eshot(find("#content"))
        nav("/outer.html")
        frame(find("iframe"))
        got = eshot(find("div"))
        check("iframe inner element screenshot equals reference", got == ref,
              f"ref {len(ref)}b got {len(got)}b")
        frame(None)

        # take_element_screenshot/iframe test_source_origin
        nav("/ref.html")
        ref = eshot(find("#outer"))
        nav("/outer.html")
        got = eshot(find("iframe"))
        check("iframe element screenshot equals reference", got == ref,
              f"ref {len(ref)}b got {len(got)}b")

        # take_screenshot/iframe test_source_origin
        nav("/ref2.html")
        ref = shot()
        nav("/outer2.html")
        got = shot()
        check("viewport screenshot composites iframe", got == ref,
              f"ref {len(ref)}b got {len(got)}b")

        # take_element_screenshot/iframe test_frame_element_zoomed
        nav("/zoomref.html")
        ref = eshot(find("#quadrants"))
        nav("/zoomouter.html")
        frame(find("iframe"))
        got = eshot(find("#quadrants"))
        check("zoomed iframe element screenshot equals reference", got == ref,
              f"ref {len(ref)}b got {len(got)}b")
        frame(None)

        # take_element_screenshot/scroll_into_view
        nav("/scroll.html")
        ref = eshot(find("#reference"))
        got = eshot(find("#target"))
        in_view = script(
            "var r=document.querySelector('#target').getBoundingClientRect();"
            "return r.top>=0 && r.bottom<=innerHeight && r.left>=0 && r.right<=innerWidth")
        check("scroll_into_view target in viewport", in_view is True)
        check("scroll_into_view screenshot equals reference", got == ref,
              f"ref {len(ref)}b got {len(got)}b")

        # print: orientation / pageRanges / background at PDF level
        def do_print(options):
            _, r = req("POST", f"/session/{sid}/print", options)
            return base64.b64decode(r["value"])

        nav("/print.html")
        pdf = do_print({})
        check("print returns PDF", pdf.startswith(b"%PDF"))
        boxes = re.findall(rb"/MediaBox\s*\[([\d.]+) ([\d.]+) ([\d.]+) ([\d.]+)\]", pdf)
        check("print portrait mediabox", bool(boxes) and
              float(boxes[0][2]) < float(boxes[0][3]), str(boxes[:1]))
        pdf = do_print({"orientation": "landscape"})
        boxes = re.findall(rb"/MediaBox\s*\[([\d.]+) ([\d.]+) ([\d.]+) ([\d.]+)\]", pdf)
        check("print landscape mediabox", bool(boxes) and
              float(boxes[0][2]) > float(boxes[0][3]), str(boxes[:1]))
        for ranges, expected in [(["2-4"], 3), (["9-"], 2), (["-2"], 2),
                                 (["7"], 1), ([], 10)]:
            pdf = do_print({"pageRanges": ranges})
            pages_count = len(re.findall(rb"/Type\s*/Page[^s]", pdf))
            check(f"print pageRanges {ranges} -> {expected} pages",
                  pages_count == expected, f"got {pages_count}")
        nav("/bg.html")
        pdf_bg = do_print({"background": True, "margin": {"top": 0, "bottom": 0,
                           "right": 0, "left": 0},
                           "page": {"width": 0.0353, "height": 0.0353}})
        pdf_no = do_print({"background": False, "margin": {"top": 0, "bottom": 0,
                           "right": 0, "left": 0},
                           "page": {"width": 0.0353, "height": 0.0353}})
        check("print background changes PDF", pdf_bg != pdf_no)

        req("DELETE", f"/session/{sid}")
    finally:
        proc.terminate()
        server.shutdown()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"{passed}/{len(RESULTS)} passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
