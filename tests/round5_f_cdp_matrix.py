#!/usr/bin/env python3
"""H4 CDP method matrix probe: calls a curated method list
against the per-session CDP endpoint and prints a markdown
table (supported / error code). Used to fill docs/round5-f.md;
not a pass/fail gate beyond the endpoint answering."""
import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from round5_f_driver_test import Driver, Ws, free_port  # noqa: E402
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import threading


class Page(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = b"<!doctype html><title>matrix</title><h1 id=h>x</h1>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


METHODS = [
    ("Browser.getVersion", {}),
    ("Browser.getWindowForTarget", {}),
    ("Target.getTargets", {}),
    ("Target.getTargetInfo", {}),
    ("Target.setDiscoverTargets", {"discover": True}),
    ("Target.setAutoAttach", {"autoAttach": True,
                              "waitForDebuggerOnStart": False}),
    ("Page.enable", {}),
    ("Page.getFrameTree", {}),
    ("Page.getLayoutMetrics", {}),
    ("Page.getNavigationHistory", {}),
    ("Page.captureScreenshot", {"format": "png"}),
    ("Page.printToPDF", {}),
    ("Page.addScriptToEvaluateOnNewDocument", {"source": "void 0"}),
    ("Runtime.enable", {}),
    ("Runtime.evaluate", {"expression": "1+1", "returnByValue": True}),
    ("Runtime.callFunctionOn",
     {"functionDeclaration": "function() { return 42; }"}),
    ("Runtime.getIsolateId", {}),
    ("DOM.enable", {}),
    ("DOM.getDocument", {"depth": 1}),
    ("DOM.querySelector", {"nodeId": 1, "selector": "#h"}),
    ("DOM.querySelectorAll", {"nodeId": 1, "selector": "h1"}),
    ("Network.enable", {}),
    ("Network.getCookies", {}),
    ("Network.getAllCookies", {}),
    ("Network.setCookie", {"name": "m", "value": "1",
                           "domain": "127.0.0.1", "path": "/"}),
    ("Network.setExtraHTTPHeaders", {"headers": {"X-Matrix": "1"}}),
    ("Network.emulateNetworkConditions",
     {"offline": False, "latency": 0,
      "downloadThroughput": -1, "uploadThroughput": -1}),
    ("Storage.getCookies", {}),
    ("Storage.setCookies", {"cookies": []}),
    ("Storage.clearCookies", {}),
    ("Storage.getUsageAndQuota", {"origin": "http://127.0.0.1"}),
    ("IO.read", {"handle": "missing"}),
    ("IO.close", {"handle": "missing"}),
    ("Input.dispatchMouseEvent",
     {"type": "mouseMoved", "x": 1, "y": 1}),
    ("Input.dispatchKeyEvent", {"type": "keyDown", "key": "a",
                                "text": "a"}),
    ("Input.dispatchTouchEvent",
     {"type": "touchStart", "touchPoints": [{"x": 1, "y": 1}]}),
    ("Input.insertText", {"text": "x"}),
    ("Emulation.setDeviceMetricsOverride",
     {"width": 800, "height": 600, "deviceScaleFactor": 1,
      "mobile": False}),
    ("Emulation.clearDeviceMetricsOverride", {}),
    ("Emulation.setTouchEmulationEnabled", {"enabled": True}),
    ("Log.enable", {}),
    ("Fetch.enable", {}),
    ("Debugger.enable", {}),
    ("Profiler.enable", {}),
    ("Performance.enable", {}),
    ("CSS.enable", {}),
    ("Overlay.enable", {}),
    ("Accessibility.enable", {}),
    ("ServiceWorker.enable", {}),
    ("Security.enable", {}),
    ("Animation.enable", {}),
    ("HeapProfiler.enable", {}),
    ("Inspector.enable", {}),
    ("Bogus.method", {}),
]


def main():
    origin = ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=origin.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{origin.server_address[1]}"
    driver = Driver()
    try:
        sid, caps = driver.session()
        driver.call("POST", f"/session/{sid}/url", {"url": base + "/"})
        ws = Ws(caps["rapidon:cdpUrl"])
        rows = []
        supported = 0
        for method, params in METHODS:
            reply = ws.call(method, params)
            if "result" in reply:
                status = "supported"
                supported += 1
            else:
                code = reply.get("error", {}).get("code")
                message = reply.get("error", {}).get("message", "")[:80]
                status = f"error {code}: {message}"
            rows.append(f"| {method} | {status} |")
        ws.close()
        driver.delete(sid)
        print("| CDP method | result |")
        print("|---|---|")
        print("\n".join(rows))
        print(f"\n{supported}/{len(METHODS)} supported")
        return 0
    finally:
        driver.stop()


if __name__ == "__main__":
    sys.exit(main())
