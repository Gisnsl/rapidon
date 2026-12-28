#!/usr/bin/env python3
"""Round 10 execute_script/execute_async_script regression checks.

    python3 tests/round10_execute_test.py [path-to-rapidon-driver]

Each check pins a real WPT Classic failure from the round9 raw run
(docs/wpt-raw-2026-12-28-round9, render classic 3861/3954):
execute_script 5 + execute_async_script 2 failures --
modified_builtins (page deletes JSON.stringify, replacements of
built-ins must not be called by the driver), global_object_tentative
(script commands add no global properties), arguments
test_element_reference[frame] (a frame reference must round-trip
after navigations), and execute test_opening_new_window (clicking a
javascript:window.open() link opens a window, current handle kept).
They fail on the round9 binary and pass after the fix.
"""
import base64
import json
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
    ROOT / "target" / "execute-cluster" / "release" / "rapidon-driver")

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


def data(html):
    return "data:text/html;base64," + base64.b64encode(
        html.encode()).decode()


# The WPT replacements script (classic/execute_script/
# modified_builtins.py): record calls to replaced built-ins.
REPLACEMENTS_SCRIPT = """
    window.calledReplacements = [];
    const apply = Reflect.apply;
    const construct = Reflect.construct;
    const defineProperties = Object.defineProperties;
    const getOwnPropertyDescriptors = Object.getOwnPropertyDescriptors;
    const push = Array.prototype.push;
    const record = name => apply(push, window.calledReplacements, [name]);
    const replacements = [
        [window, "Set"], [window, "Map"], [window, "Promise"],
        [window, "setTimeout"], [window, "clearTimeout"],
        [Set.prototype, "add"], [Set.prototype, "has"],
        [Set.prototype, "forEach"],
        [Map.prototype, "get"], [Map.prototype, "set"],
        [Map.prototype, "has"], [Map.prototype, "delete"],
        [Map.prototype, "forEach"],
        [Promise, "race"], [Promise, "resolve"], [Promise, "reject"],
        [Promise.prototype, "then"], [Promise.prototype, "finally"],
        [Reflect, "apply"], [Object, "keys"],
        [Object, "defineProperty"], [Object, "setPrototypeOf"],
        [Object, "fromEntries"],
        [JSON, "parse"], [JSON, "stringify"],
        [Array.prototype, "map"], [Array.prototype, "forEach"],
        [String.prototype, "split"], [String.prototype, "startsWith"],
        [Node.prototype, "getRootNode"],
    ];
    const replaced = [];
    for (const [object, name] of replacements) {
        const original = object[name];
        const replacement = function () {
            record(name);
            return new.target
                ? construct(original, arguments,
                    new.target === replacement ? original : new.target)
                : apply(original, this, arguments);
        };
        object[name] = replacement;
        apply(push, replaced, [[replacement, original]]);
    }
    for (const [replacement, original] of replaced)
        defineProperties(replacement,
            getOwnPropertyDescriptors(original));
"""


def main():
    # Local HTTP origin for the frame-reference check (an http
    # iframe, like the WPT inline fixture).
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/replacements":
                body = ("<!doctype html><p><script>"
                        + REPLACEMENTS_SCRIPT
                        + "</script>").encode()
            elif self.path == "/inner":
                body = (b"<!doctype html><div id='in-frame'>"
                        b"<input type='checkbox'/></div>")
            else:
                body = (b"<!doctype html>"
                        b"<iframe src='/inner'></iframe><div>x</div>")
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    http_port = server.server_address[1]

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
            with urllib.request.urlopen(request, timeout=30) as resp:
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

        def nav(html):
            return req("POST", f"/session/{sid}/url",
                       {"url": data(html)})

        def js(script, args=None):
            status, value = req(
                "POST", f"/session/{sid}/execute/sync",
                {"script": script, "args": args or []})
            return status, value.get("value")

        def jsa(script, args=None):
            status, value = req(
                "POST", f"/session/{sid}/execute/async",
                {"script": script, "args": args or []})
            return status, value.get("value")

        # modified_builtins: page deletes / forges JSON.stringify.
        for modification in ("delete JSON.stringify",
                             "JSON.stringify = () => '\"forged\"'",
                             "Array.prototype.toJSON = () => 'page'"):
            nav(f"<script>{modification}</script><p>hi</p>")
            status, value = js("return [1, {a: 'b'}]")
            check(f"sync modified_by_page [{modification}]",
                  status == 200 and value == [1, {"a": "b"}],
                  f"{status} {value!r}")
            nav(f"<script>{modification}</script><p>hi</p>")
            status, value = jsa("arguments[0]([1, {a: 'b'}])")
            check(f"async modified_by_page [{modification}]",
                  status == 200 and value == [1, {"a": "b"}],
                  f"{status} {value!r}")

        # modified_builtins: driver must not call page replacements.
        # Installed by page script during load (as in WPT), so
        # post-load driver machinery is covered too.
        req("POST", f"/session/{sid}/url",
            {"url": f"http://127.0.0.1:{http_port}/replacements"})
        status, value = js(
            "return [1, {a: 'b'}, document.querySelector('p')]")
        check("replacements exec succeeds", status == 200,
              f"{status} {value!r}")
        status, value = js("return window.calledReplacements")
        check("replacements not called",
              status == 200 and value == [], f"{status} {value!r}")

        # global_object_tentative: no new own keys after script
        # commands (Reflect.ownKeys snapshot taken at load).
        nav("<p>paragraph</p><script>"
            "window.keysAtLoad = Reflect.ownKeys(window);</script>")
        _, element = js("return document.querySelector('p');")
        js("return arguments[0];", [element])
        jsa("arguments[0](document.body);")
        status, added = js(
            "return Reflect.ownKeys(window)"
            ".filter(key => key !== 'keysAtLoad'"
            " && !window.keysAtLoad.includes(key)).map(String);")
        check("script commands add no global properties",
              status == 200 and added == [], f"{status} {added!r}")

        # arguments test_element_reference[frame]: after several
        # navigations the frame reference must still resolve to
        # window.frames[0] itself.
        for _ in range(3):
            req("POST", f"/session/{sid}/url",
                {"url": f"http://127.0.0.1:{http_port}/"})
            js("return window.frames[0]")
        req("POST", f"/session/{sid}/url",
            {"url": f"http://127.0.0.1:{http_port}/"})
        _, reference = js("return window.frames[0]")
        status, value = js(
            "return arguments[0] == window.frames[0]", [reference])
        check("frame reference round-trips (sync)",
              status == 200 and value is True,
              f"{status} {value!r} ref={reference!r}")
        status, value = jsa(
            "arguments[1](arguments[0] == window.frames[0])",
            [reference])
        check("frame reference round-trips (async)",
              status == 200 and value is True,
              f"{status} {value!r} ref={reference!r}")

        # execute test_opening_new_window_keeps_current_window_handle:
        # clicking a javascript:window.open() link opens one new
        # window; the current handle and URL stay.
        _, handles_before = req("GET", f"/session/{sid}/window/handles")
        _, current_before = req("GET", f"/session/{sid}/window")
        nav('<a href="javascript:window.open();">open window</a>')
        _, found = req("POST", f"/session/{sid}/element",
                       {"using": "css selector", "value": "a"})
        anchor = list(found["value"].values())[0]
        req("POST", f"/session/{sid}/element/{anchor}/click", {})
        handles_after = handles_before["value"]
        for _ in range(25):
            _, handles = req("GET", f"/session/{sid}/window/handles")
            handles_after = handles["value"]
            if set(handles_after) != set(handles_before["value"]):
                break
            time.sleep(0.2)
        _, current_after = req("GET", f"/session/{sid}/window")
        check("javascript:window.open() click opens a window",
              len(set(handles_after)
                  - set(handles_before["value"])) == 1,
              f"before={handles_before['value']!r} "
              f"after={handles_after!r}")
        check("current window handle kept after open",
              current_after["value"] == current_before["value"],
              f"{current_before['value']!r} -> "
              f"{current_after['value']!r}")
    finally:
        proc.kill()
        server.shutdown()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"{passed}/{len(RESULTS)} checks passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
