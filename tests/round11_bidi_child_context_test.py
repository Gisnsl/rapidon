#!/usr/bin/env python3
"""Round 11 BiDi child-context regressions (the six deterministic
regressions declared after the classic round):

  * browsingContext.captureScreenshot on a child navigable
    returned the top-level raster, so document-origin clips
    read parent pixels (WPT child_navigable_tentative
    test_child_document_origin x4). A child capture is now the
    child's own viewport (owner content box), document rects
    stitch in child CSS pixels, and a zoomed ancestor scales
    the raster.
  * Navigating a sibling frame by assigning src emitted a
    spurious browsingContext.load for the intermediate
    about:blank realm before the real load (WPT
    session/subscribe/contexts
    test_subscribe_to_child_context_and_navigate_sibling_frame
    x2). The old document now stays until the new one commits.

    cargo build --profile release-dist -p rapidon-webdriver
    ulimit -v unlimited
    python3 tests/round11_bidi_child_context_test.py \\
        ./target/release-dist/rapidon-driver

Screenshot checks need a render build; on norender they assert
the declared unsupported error instead. Exit code is non-zero
if any check fails.
"""
import os
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
from round5_b_driver_test import Http, Ws, free_port  # noqa: E402
from round7_bidi_test import png_pixel, png_size  # noqa: E402

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' ' + str(detail)[:300]}")
    return bool(condition)


def page(body):
    return f"<!doctype html><html><body>{body}</body></html>"


INNER = page(
    "<style>body{margin:0}div{width:100px;height:100px;"
    "background:green}</style><div>Lorem</div>")
MIDDLE = page(
    "<style>html{background:white}body{margin:0}"
    "iframe{display:block;margin:20px;border:0;width:150px;"
    "height:150px}</style><iframe src='/inner'></iframe>")
TOP = page(
    "<style>body{margin:0}iframe{display:block;margin:30px;"
    "border:0;width:100px;height:100px}</style>"
    "<iframe src='/middle'></iframe>")
QUAD = ("<div style='display:grid;"
        "grid-template:100px 100px/100px 100px'>"
        "<div style='background:red'></div>"
        "<div style='background:lime'></div>"
        "<div style='background:blue'></div>"
        "<div style='background:yellow'></div></div>")
ZOOM = page(
    "<style>body{margin:0}iframe{display:block;margin:30px;"
    "border:0;width:200px;height:200px}</style>"
    "<div style='zoom:2'><iframe src='/quad'></iframe></div>")
SIB = page("<iframe src='/a'></iframe><iframe src='/b'></iframe>")
ROUTES = {
    "/inner": INNER,
    "/middle": MIDDLE,
    "/top": TOP,
    "/quad": page(f"<style>body{{margin:0}}</style>{QUAD}"),
    "/zoom": ZOOM,
    "/sib": SIB,
    "/a": page("<div>A</div>"),
    "/b": page("<div>B</div>"),
    "/foo": page("<div>foo</div>"),
}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = ROUTES.get(self.path.split("?")[0])
        if body is None:
            self.send_response(404)
            self.end_headers()
            return
        data = body.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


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
        ws = Ws(body["value"]["capabilities"]["webSocketUrl"])

        def cmd(method, params=None, timeout=25):
            return ws.command(method, params or {}, timeout)

        def ok(method, params=None, timeout=25):
            msg = cmd(method, params, timeout)
            assert msg.get("type") == "success", (method, msg)
            return msg["result"]

        tree = ok("browsingContext.getTree", {})
        ctx = tree["contexts"][0]["context"]

        def nav(context, url):
            return ok("browsingContext.navigate", {
                "context": context, "url": url, "wait": "complete"})

        def children(context):
            tree = ok("browsingContext.getTree", {"root": context})
            return tree["contexts"][0]["children"]

        def evaluate(context, expression):
            result = ok("script.evaluate", {
                "expression": expression,
                "target": {"context": context},
                "awaitPromise": False})
            assert result["type"] == "success", result
            return result["result"].get("value")

        def shot(context, **extra):
            params = {"context": context}
            params.update(extra)
            return cmd("browsingContext.captureScreenshot", params)

        # -- child capture: own viewport, document origin -------
        nav(ctx, base + "/top")
        child = children(ctx)[0]["context"]
        msg = shot(child)
        if msg.get("type") != "success":
            # norender: declared unsupported, nothing else to prove
            check("child capture unsupported on norender",
                  "render" in str(msg), msg)
        else:
            data = msg["result"]["data"]
            check("child capture is the child viewport 100x100",
                  png_size(data) == (100, 100), png_size(data))
            check("child capture white margin / green grandchild",
                  png_pixel(data, 5, 5)[:3] == (255, 255, 255)
                  and png_pixel(data, 25, 25)[:3] == (0, 128, 0),
                  (png_pixel(data, 5, 5), png_pixel(data, 25, 25)))
            msg = shot(child, origin="document", clip={
                "type": "box", "x": 100, "y": 100,
                "width": 60, "height": 60})
            assert msg.get("type") == "success", msg
            data = msg["result"]["data"]
            # Child document clip 100..160: green box ends at
            # 120 in child coords, so 20px green then white.
            check("child document-origin clip size 60x60",
                  png_size(data) == (60, 60), png_size(data))
            check("child document-origin clip content",
                  png_pixel(data, 19, 19)[:3] == (0, 128, 0)
                  and png_pixel(data, 20, 20)[:3] == (255, 255, 255)
                  and png_pixel(data, 59, 59)[:3] == (255, 255, 255),
                  (png_pixel(data, 19, 19), png_pixel(data, 20, 20)))
            # Zoomed ancestor scales the child raster.
            nav(ctx, base + "/zoom")
            child = children(ctx)[0]["context"]
            msg = shot(child)
            assert msg.get("type") == "success", msg
            data = msg["result"]["data"]
            check("zoomed child capture is 400x400",
                  png_size(data) == (400, 400), png_size(data))
            check("zoomed child quadrants scaled",
                  png_pixel(data, 100, 100)[:3] == (255, 0, 0)
                  and png_pixel(data, 300, 100)[:3] == (0, 255, 0)
                  and png_pixel(data, 100, 300)[:3] == (0, 0, 255)
                  and png_pixel(data, 300, 300)[:3] == (255, 255, 0),
                  (png_pixel(data, 100, 100),
                   png_pixel(data, 300, 100)))

        # -- sibling frame navigation: one real load ------------
        nav(ctx, base + "/sib")
        kids = children(ctx)
        check("two sibling frames", len(kids) == 2, kids)
        ok("session.subscribe", {
            "events": ["browsingContext.load"],
            "contexts": [kids[0]["context"]]})
        time.sleep(0.5)
        ws.events.clear()
        url = base + "/foo"
        evaluate(ctx, "document.querySelectorAll('iframe')[1].src"
                      f" = '{url}'; 'set'")
        event = ws.wait_event("browsingContext.load", timeout=10)
        check("sibling load event received", event is not None)
        params = event["params"] if event else {}
        check("sibling load is for the sibling context",
              params.get("context") == kids[1]["context"], params)
        check("sibling load url is the navigated url",
              params.get("url") == url, params)
        time.sleep(1.0)
        # Drain anything else that arrived meanwhile.
        try:
            extra = ws.wait_event("browsingContext.load", timeout=1)
        except Exception:
            extra = None
        if extra is not None:
            ws.events.append(extra)
        loads = [params] + [e["params"] for e in ws.events
                            if e.get("method")
                            == "browsingContext.load"]
        check("no spurious about:blank load",
              all(p.get("url") != "about:blank" for p in loads)
              and len(loads) == 1, loads)
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
    failed = [name for name, passed in RESULTS if not passed]
    print(f"{len(RESULTS) - len(failed)}/{len(RESULTS)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
