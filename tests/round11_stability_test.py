#!/usr/bin/env python3
"""Round 11 stability regressions.

1. perform_actions pointer_pause_dblclick::test_no_dblclick flake:
   the first mousemove intermittently never reached the page's
   window listener (registered in DOMContentLoaded), so WPT saw
   6 events instead of 7. Root cause was window listeners living
   in the bootstrap WeakMap registry; they now live in a dedicated
   strong map (vendor bootstrap.js). This test repeats the exact
   WPT sequence (same session, navigate to the same page, move,
   click, pause 650 ms, click) and requires the exact 7 events
   every time. Pre-fix failure rate measured ~5% per iteration.

2. crash_js_hostile driver death (SIGTRAP, Oilpan CagedHeap
   reservation) under a finite RLIMIT_AS in the 38-48 GiB range:
   covered by tests/round7_address_space_test.py (guard) and
   tests/crash_js_hostile_test.py (48 GiB limit); see
   docs/round11-stability.md for the measured model.

Run: RAPIDON_DRIVER_PATH=target/.../rapidon-driver \
         python3 tests/round11_stability_test.py [--iterations 60]
"""
from __future__ import annotations

import argparse
import http.client
import json
import os
import socket
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PAGE = (ROOT / "target" / "wpt" / "wpt" / "webdriver" / "tests" /
        "support" / "html" / "test_actions.html")
EXPECTED = ["mousemove", "mousedown", "mouseup", "click",
            "mousedown", "mouseup", "click"]


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


class Client:
    def __init__(self, port: int):
        self.conn = http.client.HTTPConnection("127.0.0.1", port,
                                               timeout=60)

    def call(self, method, path, payload=None):
        body = json.dumps(payload).encode() if payload is not None else None
        self.conn.request(
            method, path, body=body,
            headers={"Content-Type": "application/json"} if body else {})
        resp = self.conn.getresponse()
        raw = resp.read()
        return resp.status, json.loads(raw) if raw else {}


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--iterations", type=int, default=60)
    args = ap.parse_args()
    binary = os.environ.get("RAPIDON_DRIVER_PATH")
    if not binary or not Path(binary).is_file():
        print("set RAPIDON_DRIVER_PATH to a rapidon-driver binary")
        return 2
    if not PAGE.is_file():
        print(f"WPT page not found: {PAGE}")
        return 2
    page = PAGE.read_bytes()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)

        def log_message(self, *a):
            pass

    srv = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}/test_actions.html"
    port = free_port()
    proc = subprocess.Popen(
        [binary, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    fails = 0
    try:
        client = None
        for _ in range(300):
            try:
                client = Client(port)
                status, _ = client.call("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)
        status, body = client.call(
            "POST", "/session",
            {"capabilities": {"alwaysMatch": {"browserName": "rapidon"}}})
        assert status == 200, (status, body)
        sid = body["value"]["sessionId"]

        def js(script):
            _, body = client.call(
                "POST", f"/session/{sid}/execute/sync",
                {"script": script, "args": []})
            return body.get("value")

        for i in range(args.iterations):
            client.call("POST", f"/session/{sid}/url", {"url": base})
            center = js(
                "var r=document.getElementById('outer')"
                ".getBoundingClientRect();"
                "return {x:Math.floor(r.x+r.width/2),"
                "y:Math.floor(r.y+r.height/2)};")
            acts = [{"type": "pointer", "id": "mouse",
                     "parameters": {"pointerType": "mouse"},
                     "actions": [
                         {"type": "pointerMove", "x": center["x"],
                          "y": center["y"], "duration": 0},
                         {"type": "pointerDown", "button": 0},
                         {"type": "pointerUp", "button": 0},
                         {"type": "pause", "duration": 650},
                         {"type": "pointerDown", "button": 0},
                         {"type": "pointerUp", "button": 0}]}]
            client.call("POST", f"/session/{sid}/actions",
                        {"actions": acts})
            types = js("return allEvents.events.map(e=>e.type);")
            if types != EXPECTED:
                fails += 1
                print(f"FAIL iter={i} types={types}")
        client.call("DELETE", f"/session/{sid}")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=10)
        srv.shutdown()
    print(f"no_dblclick sequence: {args.iterations - fails}/"
          f"{args.iterations} exact, driver rc={proc.returncode}")
    print(f"RESULT: {'FAIL' if fails else 'ALL PASS'}")
    return 1 if fails else 0


if __name__ == "__main__":
    raise SystemExit(main())
