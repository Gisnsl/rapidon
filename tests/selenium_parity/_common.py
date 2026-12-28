"""Shared harness for the local selenium_parity substitutes.

IMPORTANT (honesty): the original probe_selenium.py / compare_probe.py /
endpoint_probe.py files named in the v2 prompt never arrived in this
workspace. The three scripts in this directory are LOCAL SUBSTITUTES
written 2026-12-27 from the task 1-10 acceptance criteria in
~/workspace/user/files/RAPIDON_100_prompt_ar__1.md. They are not the
originals, and their counts are not the originals' 85/85 / 22/22.

Each script spawns rapidon-driver (env RAPIDON_DRIVER_PATH, else argv[1],
else target/final-verify/rapidon-driver-render, else
target/release-dist/rapidon-driver) plus a self-contained fixture HTTP
server on loopback free ports. Selenium is imported from the environment,
falling back to the local harness venv (Selenium 4.55) used by the other
measured compatibility checks; Selenium is not a RAPIDON dependency.
"""
import json
import os
import resource
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

try:
    import selenium  # noqa: F401
except ModuleNotFoundError:
    _fallback = (Path.home() / "workspace" / "chromium-termux" /
                 "harness" / "selenium-venv" / "lib" / "python3.12" /
                 "site-packages")
    if _fallback.is_dir():
        sys.path.insert(0, str(_fallback))

LIST_PAGE = """<!doctype html><html><head><title>List Page</title></head>
<body><h1 id="title">Title</h1>
<div id="root"><ul id="x" class="list main">
<li id="i1" class="item first">Alpha</li>
<li id="i2" class="item">Beta</li>
<li id="i3" class="item special">Gamma</li>
<li id="i4" class="item">Delta</li>
<li id="i5" class="item last">Epsilon</li></ul>
<p id="p1">Para <b id="b1">Bold</b> tail</p>
<span id="xpath-target">Target</span><span id="after-target">After</span>
<a id="lnk" href="/form">Go Form</a>
</div></body></html>"""

FORM_PAGE = """<!doctype html><html><head><title>Form Page</title></head>
<body><h1>Form</h1>
<form id="login" action="/login" method="post">
<input id="user" name="user" type="text">
<input id="pass" name="pass" type="password">
<input id="go" type="submit" value="Login">
</form>
<select id="color">
<option value="red">Red</option>
<option value="green" selected>Green</option>
<option value="blue">Blue</option>
</select>
<input id="text1" type="text" value="">
<textarea id="ta"></textarea>
<input id="chk" type="checkbox">
<button id="btn" onclick="document.getElementById('out').textContent='clicked'">Click</button>
<div id="out"></div>
<button id="alertbtn" onclick="alert('hello-alert')">Alert</button>
<div id="hidden" style="display:none">secret</div>
</body></html>"""

PROTECTED_PAGE = ("<!doctype html><html><head><title>Protected</title>"
                  "</head><body><h1 id='ok'>Protected OK</h1></body></html>")

PAGES = {"/": LIST_PAGE, "/list": LIST_PAGE, "/form": FORM_PAGE,
         "/protected": PROTECTED_PAGE}


class _Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = PAGES.get(self.path.split("?")[0])
        if body is None:
            self.send_response(404)
            self.end_headers()
            self.wfile.write(b"not found")
            return
        data = body.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        if self.path.split("?")[0] == "/login":
            self.send_response(302)
            self.send_header("Location", "/protected")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(404)
        self.end_headers()


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def driver_binary():
    env = os.environ.get("RAPIDON_DRIVER_PATH")
    if env:
        return env
    if len(sys.argv) > 1 and not sys.argv[1].startswith("-"):
        return sys.argv[1]
    for cand in (ROOT / "target/final-verify/rapidon-driver-render",
                 ROOT / "target/release-dist/rapidon-driver"):
        if cand.is_file():
            return str(cand)
    raise SystemExit("rapidon-driver binary not found; set "
                     "RAPIDON_DRIVER_PATH")


class Harness:
    def __init__(self):
        self.binary = driver_binary()
        self.driver_port = free_port()
        self.fixture_port = free_port()
        self.driver_url = f"http://127.0.0.1:{self.driver_port}"
        self.base = f"http://127.0.0.1:{self.fixture_port}"
        self.proc = None
        self.server = None

    def __enter__(self):
        try:
            resource.setrlimit(resource.RLIMIT_AS,
                               (resource.RLIM_INFINITY,
                                resource.RLIM_INFINITY))
        except (ValueError, OSError):
            pass
        self.server = ThreadingHTTPServer(("127.0.0.1", self.fixture_port),
                                          _Handler)
        threading.Thread(target=self.server.serve_forever,
                         daemon=True).start()
        self.proc = subprocess.Popen(
            [self.binary, "--port", str(self.driver_port),
             "--allow-private-network"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(
                        self.driver_url + "/status", timeout=2) as resp:
                    if resp.status == 200:
                        return self
            except Exception:
                time.sleep(0.1)
        raise SystemExit("driver did not become ready")

    def __exit__(self, *exc):
        if self.proc is not None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        if self.server is not None:
            self.server.shutdown()
        return False

    def raw(self, method, path, body=None):
        """Raw HTTP -> (status, parsed-json-or-text, headers dict)."""
        data = None
        headers = {}
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(self.driver_url + path, data=data,
                                     headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                text = resp.read().decode("utf-8", "replace")
                return resp.status, _maybe_json(text), dict(resp.headers)
        except urllib.error.HTTPError as err:
            text = err.read().decode("utf-8", "replace")
            return err.code, _maybe_json(text), dict(err.headers)


def _maybe_json(text):
    try:
        return json.loads(text)
    except ValueError:
        return text


class Checks:
    def __init__(self, title):
        self.title = title
        self.results = []

    def check(self, name, fn):
        try:
            detail = fn()
            ok = detail is not False
            self.results.append((name, ok, "" if ok else "returned False"))
            print(f"{'PASS' if ok else 'FAIL'} {name}"
                  f"{(' ' + str(detail)) if detail not in (None, True, False) else ''}")
            return ok
        except Exception as exc:  # noqa: BLE001 - probe reports everything
            self.results.append((name, False, f"{type(exc).__name__}: {exc}"))
            print(f"FAIL {name}: {type(exc).__name__}: {exc}")
            return False

    def summary(self):
        passed = sum(1 for _, ok, _ in self.results if ok)
        total = len(self.results)
        print(f"SUMMARY {self.title}: {passed}/{total} passed")
        for name, ok, detail in self.results:
            if not ok:
                print(f"  FAILED {name}: {detail}")
        return 0 if passed == total else 1
