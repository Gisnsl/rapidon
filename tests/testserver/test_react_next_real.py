#!/usr/bin/env python3
"""K2 closure: real React + real Next.js fixtures driven end to end.

Fixtures (all local files, no CDN at test time):
- /react-real — actual React 18.3.1 + ReactDOM 18.3.1 vendored UMD
  builds (fixtures/react/), hooks/controlled-input/pushState/fetch.
- /next-real — actual Next.js 14.2.35 static export
  (fixtures/next-real/, source in next-fixture/), getStaticProps
  SSG + hydration + <Link> client navigation + __NEXT_DATA__.

Usage:
    python3 tests/testserver/test_react_next_real.py [driver-binary]

Spawns the testserver and rapidon-driver itself. Every check is
named; exit code is non-zero if any check fails. Prints
REACT-NEXT-REAL-OK only when all checks pass.
"""
import json
import os
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from round5_h_driver_test import Ws  # noqa: E402

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' ' + str(detail)}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Driver:
    def __init__(self, port):
        self.base = f"http://127.0.0.1:{port}"
        self.sid = None

    def req(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(
            self.base + path, data=data, method=method,
            headers={"content-type": "application/json"})
        with urllib.request.urlopen(request, timeout=30) as resp:
            return json.loads(resp.read() or b"{}")

    def start_session(self):
        created = self.req("POST", "/session",
                           {"capabilities": {"alwaysMatch": {}}})
        self.sid = created["value"]["sessionId"]
        self.caps = created["value"]["capabilities"]

    def goto(self, url):
        self.req("POST", f"/session/{self.sid}/url", {"url": url})

    def title(self):
        return self.req("GET", f"/session/{self.sid}/title")["value"]

    def url(self):
        return self.req("GET", f"/session/{self.sid}/url")["value"]

    def execute(self, script):
        return self.req("POST", f"/session/{self.sid}/execute/sync",
                        {"script": script, "args": []})["value"]

    def find(self, css):
        found = self.req("POST", f"/session/{self.sid}/element",
                         {"using": "css selector", "value": css})
        return list(found["value"].values())[0]

    def click(self, css):
        eid = self.find(css)
        self.req("POST", f"/session/{self.sid}/element/{eid}/click", {})

    def type_text(self, css, text):
        eid = self.find(css)
        self.req("POST", f"/session/{self.sid}/element/{eid}/value",
                 {"text": text})

    def clear(self, css):
        eid = self.find(css)
        self.req("POST", f"/session/{self.sid}/element/{eid}/clear", {})

    def actions_type(self, text):
        actions = []
        for char in text:
            actions.append({"type": "keyDown", "value": char})
            actions.append({"type": "keyUp", "value": char})
        self.req("POST", f"/session/{self.sid}/actions",
                 {"actions": [{"type": "key", "id": "keys",
                               "actions": actions}]})

    def cdp_insert_text(self, text):
        ws = Ws(self.caps["rapidon:cdpUrl"])
        try:
            message = ws.command("Input.insertText", {"text": text})
            assert "result" in message, message
        finally:
            ws.sock.close()

    def text(self, css):
        eid = self.find(css)
        return self.req(
            "GET", f"/session/{self.sid}/element/{eid}/text")["value"]

    def wait_js(self, script, timeout=10.0):
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            try:
                last = self.execute(script)
                if last:
                    return last
            except Exception as exc:  # page still navigating
                last = exc
            time.sleep(0.1)
        return last

    def close(self):
        if self.sid:
            try:
                self.req("DELETE", f"/session/{self.sid}")
            except Exception:
                pass


def main():
    driver_bin = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "dist-variants" / "rapidon-driver-round5h-norender")
    server_port = free_port()
    driver_port = free_port()
    env = dict(os.environ)
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    server = subprocess.Popen(
        [sys.executable, str(HERE / "server.py"),
         "--host", "127.0.0.1", "--port", str(server_port)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    driver_proc = subprocess.Popen(
        [driver_bin, "--port", str(driver_port),
         "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    origin = f"http://127.0.0.1:{server_port}"
    driver = Driver(driver_port)
    try:
        for _ in range(200):
            try:
                urllib.request.urlopen(
                    f"http://127.0.0.1:{driver_port}/status", timeout=2)
                urllib.request.urlopen(origin + "/health", timeout=2)
                break
            except Exception:
                time.sleep(0.05)
        driver.start_session()

        # ---- real React -------------------------------------------------
        driver.goto(origin + "/react-real")
        check("react: hydrated flag",
              driver.wait_js("return window.__reactRealHydrated === true"))
        check("react: real React version 18.3.1",
              driver.execute("return window.__reactRealVersion") == "18.3.1",
              driver.execute("return window.__reactRealVersion"))
        check("react: heading", driver.text("#react-real-heading")
              == "React Real App", driver.text("#react-real-heading"))
        check("react: home view", driver.text("#react-real-view")
              == "home view")
        driver.click("#react-real-counter")
        driver.click("#react-real-counter")
        check("react: useState counter x2",
              driver.wait_js(
                  "return document.getElementById('react-real-counter')"
                  ".textContent === 'Count: 2'"))
        # Round 5m: typing must fire React onChange, not just
        # set the DOM value. The engine/CDP input paths write
        # through the native prototype value setter (bypassing
        # React's value tracker, like a real keystroke) before
        # dispatching the input event.
        driver.type_text("#react-real-name", "Ahmed")
        check("react: send_keys sets input value",
              driver.execute(
                  "return document.getElementById('react-real-name')"
                  ".value") == "Ahmed")
        check("react: send_keys fires onChange",
              driver.wait_js(
                  "return document.getElementById('react-real-greeting')"
                  ".textContent === 'Hello, Ahmed'"),
              driver.text("#react-real-greeting"))
        driver.clear("#react-real-name")
        check("react: clear fires onChange",
              driver.wait_js(
                  "return document.getElementById('react-real-greeting')"
                  ".textContent === 'Hello, stranger'"),
              driver.text("#react-real-greeting"))
        driver.click("#react-real-name")
        driver.actions_type("Sara")
        check("react: Actions keys fire onChange",
              driver.wait_js(
                  "return document.getElementById('react-real-greeting')"
                  ".textContent === 'Hello, Sara'"),
              driver.text("#react-real-greeting"))
        driver.clear("#react-real-name")
        driver.click("#react-real-name")
        driver.cdp_insert_text("Omar")
        check("react: CDP Input.insertText fires onChange",
              driver.wait_js(
                  "return document.getElementById('react-real-greeting')"
                  ".textContent === 'Hello, Omar'"),
              driver.text("#react-real-greeting"))
        driver.type_text("#react-real-name", "\ue003")
        check("react: Backspace fires onChange",
              driver.wait_js(
                  "return document.getElementById('react-real-greeting')"
                  ".textContent === 'Hello, Oma'"),
              driver.text("#react-real-greeting"))
        driver.click("#react-real-nav-items")
        check("react: pushState route url",
              driver.wait_js(
                  "return location.pathname === '/react-real/items'"),
              driver.url())
        check("react: items fetch rendered",
              driver.wait_js(
                  "return document.getElementById('react-real-view')"
                  ".textContent.startsWith('items view: ') && "
                  "!document.getElementById('react-real-view')"
                  ".textContent.includes('loading')"),
              driver.text("#react-real-view"))
        driver.click("#react-real-nav-about")
        check("react: about view",
              driver.wait_js(
                  "return document.getElementById('react-real-view')"
                  ".textContent === 'about view'"))

        # ---- real Next.js ----------------------------------------------
        driver.goto(origin + "/next-real/")
        check("next: hydrated flag",
              driver.wait_js("return window.__nextRealHydrated === true"))
        check("next: __NEXT_DATA__ buildId present",
              bool(driver.execute(
                  "var d=document.getElementById('__NEXT_DATA__');"
                  "return d && JSON.parse(d.textContent).buildId")))
        check("next: SSG props rendered",
              driver.text("#next-real-view") == "next-real home props",
              driver.text("#next-real-view"))
        check("next: heading hydrated marker",
              "hydrated" in driver.text("#next-real-heading"),
              driver.text("#next-real-heading"))
        driver.click("#next-real-counter")
        driver.click("#next-real-counter")
        driver.click("#next-real-counter")
        check("next: useState counter x3",
              driver.wait_js(
                  "return document.getElementById('next-real-counter')"
                  ".textContent === 'Count: 3'"))
        driver.type_text("#next-real-name", "Ahmed")
        check("next: send_keys sets input value",
              driver.execute(
                  "return document.getElementById('next-real-name')"
                  ".value") == "Ahmed")
        check("next: send_keys fires onChange",
              driver.wait_js(
                  "return document.getElementById('next-real-greeting')"
                  ".textContent === 'Hello, Ahmed'"),
              driver.text("#next-real-greeting"))
        driver.clear("#next-real-name")
        driver.click("#next-real-name")
        driver.actions_type("Sara")
        check("next: Actions keys fire onChange",
              driver.wait_js(
                  "return document.getElementById('next-real-greeting')"
                  ".textContent === 'Hello, Sara'"),
              driver.text("#next-real-greeting"))
        driver.click("#next-real-nav-items")
        check("next: Link client navigation to items",
              driver.wait_js(
                  "return location.pathname.includes('/next-real/items')"),
              driver.url())
        check("next: items SSG view",
              driver.wait_js(
                  "var v=document.getElementById('next-real-view');"
                  "return v && v.textContent === 'next-real items props'"),
              driver.text("#next-real-view"))
        check("next: items list rendered",
              driver.wait_js(
                  "var ul=document.getElementById('next-real-items');"
                  "return ul && ul.children.length === 3 && "
                  "ul.textContent.includes('alpha')"))
        check("next: client fetch /api/items",
              driver.wait_js(
                  "return !!window.__nextRealFetched"),
              driver.execute("return window.__nextRealFetched"))
        driver.click("#next-real-nav-about")
        check("next: Link client navigation to about",
              driver.wait_js(
                  "var v=document.getElementById('next-real-view');"
                  "return location.pathname.includes('/next-real/about')"
                  " && v && v.textContent === 'next-real about props'"),
              driver.url())
    finally:
        driver.close()
        driver_proc.terminate()
        server.terminate()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"react/next real checks: {passed}/{len(RESULTS)} passed")
    if passed == len(RESULTS) and RESULTS:
        print("REACT-NEXT-REAL-OK")
        return 0
    print("REACT-NEXT-REAL-FAIL")
    return 1


if __name__ == "__main__":
    sys.exit(main())
