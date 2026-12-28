#!/usr/bin/env python3
"""Regression checks for the final-8 declared regressions.

    python3 tests/regression_shadow_dialog_test.py [path-to-rapidon-driver]

Covers, on whichever variant binary is passed (render or norender):
  1. Closed shadow root children created during page load are
     findable through the shadow-root endpoints (the /shadow
     fixture; selenium_remote + SDK shadow steps depend on it).
  2. Clicking an element inside an open shadow root actually
     fires its handler (norender hit-testing used to land on
     <body> and return 200 without firing).
  3. Modal dialogs after a BiDi setViewport to 800x600: clicking
     the alert button must open the dialog (norender synthetic
     geometry used to place the button centre outside an 800px
     viewport, so the click was "element not interactable" and
     round5_b dialogs failed 63/67 in context).
"""
import json
import socket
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
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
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


def find(http, sid, using, value, scope=None):
    path = (f"/session/{sid}/shadow/{scope}/element" if scope
            else f"/session/{sid}/element")
    status, body = http("POST", path, {"using": using, "value": value})
    if status != 200:
        return None, (status, body)
    return list(body["value"].values())[0], None


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release" / "rapidon-driver")
    srv = testserver.make_server("127.0.0.1", 0)
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    port = free_port()
    proc = subprocess.Popen(
        [driver, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    http = Http(f"http://127.0.0.1:{port}")
    try:
        for _ in range(100):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)
        status, body = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"webSocketUrl": True}}})
        sid = body["value"]["sessionId"]

        # 1+2: shadow page (roots created during load)
        http("POST", f"/session/{sid}/url", {"url": base + "/shadow"})
        host, err = find(http, sid, "id", "shadow-host")
        status, body = http("GET", f"/session/{sid}/element/{host}/shadow")
        root = list(body["value"].values())[0] if status == 200 else None
        check("open shadow root reference", root is not None, (status, body))
        button, err = find(http, sid, "id", "shadow-btn", scope=root)
        check("open shadow child findable", button is not None, err)
        status, body = http(
            "POST", f"/session/{sid}/element/{button}/click", {})
        check("shadow button click returns 200", status == 200,
              (status, body))
        result, _ = find(http, sid, "id", "shadow-result")
        _, body = http("GET", f"/session/{sid}/element/{result}/text")
        check("shadow button handler fired",
              body["value"] == "shadow clicked", body)

        closed_host, err = find(http, sid, "id", "closed-host")
        status, body = http(
            "GET", f"/session/{sid}/element/{closed_host}/shadow")
        closed_root = (list(body["value"].values())[0]
                       if status == 200 else None)
        check("closed shadow root reference", closed_root is not None,
              (status, body))
        span, err = find(http, sid, "id", "closed-span", scope=closed_root)
        check("closed shadow load-time child findable", span is not None,
              err)
        if span is not None:
            _, body = http("GET", f"/session/{sid}/element/{span}/text")
            check("closed shadow child text",
                  body["value"] == "Closed Text", body)
        else:
            check("closed shadow child text", False, "no span")

        # 3: dialogs in the round5_b viewport state: BiDi
        # setViewport 800x600, then classic orientation portrait
        # swaps it to 600x800. Classic window rect + orientation
        # drive the same viewport state here.
        http("POST", f"/session/{sid}/window/rect",
             {"width": 800, "height": 600})
        http("POST", f"/session/{sid}/orientation",
             {"orientation": "portrait"})
        http("POST", f"/session/{sid}/url", {"url": base + "/alerts"})
        alert_btn, err = find(http, sid, "id", "alert-btn")
        status, body = http(
            "POST", f"/session/{sid}/element/{alert_btn}/click", {})
        check("dialog click at 600x800 portrait returns with dialog open",
              status == 200, (status, body))
        _, body = http("GET", f"/session/{sid}/alert/text")
        check("dialog alert text at 600x800 portrait",
              body["value"] == "Hello Alert", body)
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

        http("DELETE", f"/session/{sid}")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        srv.shutdown()
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    failed = [name for name, ok, _ in RESULTS if not ok]
    if failed:
        print("FAILED:", ", ".join(failed))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
