#!/usr/bin/env python3
"""Round 7 (tasks 4/5/9) closure checks:

4. file:// navigation (read-only): allowed only with an operator
   opt-in (--allow-file-access, or --allow-private-network as the
   local-testing opt-in), `..` traversal (raw or percent-encoded)
   and non-local hosts rejected, JS + page_source + screenshot
   work, a web page still cannot drive itself into file://, and
   the SSRF guard on private http:// is untouched in every mode.
5. POST /session/{id}/element/{eid}/submit: nearest form ancestor
   (or the form itself / form-associated control), one cancelable
   submit event, preventDefault vetoes, no form -> explicit
   W3C error, login form really posts and lands on /protected.
9. Optional /wd/hub prefix on every route (status, session,
   element commands, CDP discovery, auth exemption), unprefixed
   routes unchanged, unknown prefixed route still 404.

    cargo build --profile release-dist -p rapidon-webdriver
    python3 tests/round7_file_submit_hub_test.py [path-to-rapidon-driver]

Self-contained: spawns its own fixture HTTP server, temp files and
three driver instances (allow-private / no-flags+auth-token /
allow-file-access only). PASS/FAIL per check; non-zero exit on
any failure.
"""
import base64
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


LOGIN_PAGE = """<!doctype html><html><head><title>Login</title></head><body>
<h1 id="login-heading">Login</h1>
<form id="login-form" method="post" action="/login">
  <input id="username" name="username" type="text">
  <input id="password" name="password" type="password">
  <button id="login-btn" type="submit">Sign in</button>
</form>
<div id="no-form">outside any form</div>
</body></html>"""

COUNT_PAGE = """<!doctype html><html><head><title>Count</title></head><body>
<form id="count-form" method="post" action="/protected">
  <input id="q" name="q" type="text" value="x">
  <button id="go" type="submit">Go</button>
</form>
<script>
window.__submitCount = 0;
document.getElementById('count-form').addEventListener('submit', (e) => {
  window.__submitCount += 1;
  e.preventDefault();
});
</script>
</body></html>"""

PROTECTED_PAGE = """<!doctype html><html><head><title>Protected</title></head>
<body><h1 id="protected-heading">Protected area</h1></body></html>"""


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, status, body, extra=None):
        if isinstance(body, str):
            body = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        for key, value in (extra or {}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/login":
            self._send(200, LOGIN_PAGE)
        elif path == "/count":
            self._send(200, COUNT_PAGE)
        elif path == "/protected":
            self._send(200, PROTECTED_PAGE)
        else:
            self._send(404, "nope")

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length).decode() if length else ""
        form = {k: v[0] for k, v in urllib.parse.parse_qs(raw).items()}
        if self.path.split("?")[0] == "/login":
            if form.get("username") == "demo" and \
                    form.get("password") == "rapidon":
                self._send(302, "", {"Location": "/protected"})
            else:
                self._send(401, LOGIN_PAGE)
        else:
            self._send(404, "nope")


class Driver:
    def __init__(self, binary, args):
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        self.proc = subprocess.Popen(
            [binary, "--port", str(self.port), *args],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.started = self._wait_ready()

    def _wait_ready(self):
        deadline = time.time() + 30
        while time.time() < deadline:
            if self.proc.poll() is not None:
                return False
            try:
                status, _ = self.raw("GET", "/status")
                if status == 200:
                    return True
            except Exception:
                pass
            time.sleep(0.1)
        return False

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()

    def raw(self, method, path, body=None, token=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.base + path, data=data,
                                     method=method)
        if data is not None:
            req.add_header("Content-Type", "application/json")
        if token:
            req.add_header("Authorization", f"Bearer {token}")
        try:
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.status, json.loads(resp.read() or b"{}")
        except urllib.error.HTTPError as e:
            payload = e.read()
            try:
                return e.code, json.loads(payload or b"{}")
            except json.JSONDecodeError:
                return e.code, {"raw": payload.decode(errors="replace")}

    def session(self, prefix="", caps=None, token=None):
        body = {"capabilities": {"alwaysMatch": caps or {}}}
        status, payload = self.raw("POST", f"{prefix}/session", body,
                                   token=token)
        value = payload.get("value") or {}
        return status, value.get("sessionId"), value.get("capabilities") or {}, payload

    def cmd(self, method, sid, rest, body=None, prefix="", token=None):
        return self.raw(method, f"{prefix}/session/{sid}{rest}", body,
                        token=token)

    def navigate(self, sid, url, prefix="", token=None):
        return self.cmd("POST", sid, "/url", {"url": url},
                        prefix=prefix, token=token)

    def find(self, sid, css, prefix="", token=None):
        status, payload = self.cmd(
            "POST", sid, "/element",
            {"using": "css selector", "value": css},
            prefix=prefix, token=token)
        value = payload.get("value") or {}
        return status, value.get(ELEMENT_KEY), payload

    def value(self, method, sid, rest, body=None, prefix="", token=None):
        status, payload = self.cmd(method, sid, rest, body,
                                   prefix=prefix, token=token)
        return status, payload.get("value"), payload

    def script(self, sid, script, prefix="", token=None):
        return self.value("POST", sid, "/execute/sync",
                          {"script": script, "args": []},
                          prefix=prefix, token=token)


def error_of(payload):
    value = payload.get("value") or {}
    return value.get("error", ""), value.get("message", "")


def main():
    binary = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target/release-dist/rapidon-driver")

    fixture = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    fixture_port = fixture.server_address[1]
    threading.Thread(target=fixture.serve_forever, daemon=True).start()
    origin = f"http://127.0.0.1:{fixture_port}"

    tmp = tempfile.TemporaryDirectory()
    local_html = Path(tmp.name) / "local.html"
    local_html.write_text(
        "<!doctype html><html><head><title>Local File</title></head><body>"
        "<h1 id=\"local-h\">from disk</h1>"
        "<script>window.__fileJs = 42;</script>"
        "<script src=\"extra.js\"></script>"
        "</body></html>")
    (Path(tmp.name) / "extra.js").write_text(
        "window.__extraJs = 'loaded';")
    sub = Path(tmp.name) / "sub"
    sub.mkdir()
    (sub / "inner.html").write_text(
        "<!doctype html><title>Inner</title><h1 id=\"i\">inner</h1>")
    file_url = local_html.as_uri()

    drivers = []
    try:
        # --- Driver A: --allow-private-network (prompt test env) ---
        a = Driver(binary, ["--allow-private-network"])
        drivers.append(a)
        if not check("driver A starts (--allow-private-network)", a.started):
            return finish()
        status, sid, caps, _ = a.session()
        check("A session created", status == 200 and sid, f"{status}")
        check("A capability echo allowFileAccess=true (via private opt-in)",
              (caps.get("rapidon:options") or {}).get("allowFileAccess")
              is True, f"{caps.get('rapidon:options')}")

        # Task 4: file:// happy path.
        status, payload = a.navigate(sid, file_url)
        check("file:// navigate succeeds with --allow-private-network",
              status == 200, f"{status} {payload}")
        _, title, _ = a.value("GET", sid, "/title")
        check("file:// title == 'Local File'", title == "Local File",
              f"{title!r}")
        _, url_now, _ = a.value("GET", sid, "/url")
        check("file:// current URL is the file URL",
              url_now == file_url, f"{url_now!r}")
        fstatus, eid, _ = a.find(sid, "#local-h")
        check("file:// element findable", fstatus == 200 and eid)
        _, text, _ = a.value("GET", sid, f"/element/{eid}/text")
        check("file:// element text", text == "from disk", f"{text!r}")
        _, js, _ = a.script(sid, "return window.__fileJs")
        check("file:// inline JS ran", js == 42, f"{js!r}")
        _, extra, _ = a.script(sid, "return window.__extraJs")
        check("file:// relative subresource script loaded",
              extra == "loaded", f"{extra!r}")
        _, source, _ = a.value("GET", sid, "/source")
        check("file:// page_source contains heading",
              isinstance(source, str) and "from disk" in source)
        sstatus, shot, spayload = a.value("GET", sid, "/screenshot")
        png_ok = False
        if isinstance(shot, str) and shot:
            try:
                png_ok = base64.b64decode(shot)[:8] == b"\x89PNG\r\n\x1a\n"
            except Exception:
                png_ok = False
        if os.environ.get("RAPIDON_EXPECT_RENDER") == "0":
            # Declared norender limit: screenshot is an explicit
            # unsupported operation, never a fake image.
            err, _ = error_of(spayload)
            check("file:// screenshot explicit unsupported (norender)",
                  sstatus >= 400 and err == "unsupported operation",
                  f"{sstatus} {spayload}")
        else:
            check("file:// screenshot is a PNG",
                  sstatus == 200 and png_ok,
                  f"{sstatus} {spayload if not png_ok else ''}")

        # Task 4: traversal / host / missing / directory rejected.
        traversal = f"file://{tmp.name}/sub/../local.html"
        status, payload = a.navigate(sid, traversal)
        err, msg = error_of(payload)
        check("file:// raw .. traversal rejected (invalid argument)",
              status == 400 and err == "invalid argument",
              f"{status} {err} {msg}")
        encoded = f"file://{tmp.name}/sub/%2e%2e/local.html"
        status, payload = a.navigate(sid, encoded)
        err, msg = error_of(payload)
        check("file:// %2e%2e traversal rejected (invalid argument)",
              status == 400 and err == "invalid argument",
              f"{status} {err} {msg}")
        status, payload = a.navigate(
            sid, f"file://evil.example{tmp.name}/local.html")
        err, msg = error_of(payload)
        check("file:// non-local host rejected (invalid argument)",
              status == 400 and err == "invalid argument",
              f"{status} {err} {msg}")
        status, payload = a.navigate(
            sid, f"file://{tmp.name}/does-not-exist.html")
        check("file:// missing file is an explicit error, not a crash",
              status >= 400, f"{status} {payload}")
        status, payload = a.navigate(sid, f"file://{tmp.name}")
        check("file:// directory is an explicit error, not a crash",
              status >= 400, f"{status} {payload}")
        # Session still alive after those errors.
        status, _ = a.navigate(sid, file_url)
        check("session alive after file:// errors", status == 200)

        # A web page must not drive itself into file:// (SOP gate),
        # even though this driver allows operator-driven file://.
        a.navigate(sid, f"{origin}/login")
        a.script(sid, f"location.href = {json.dumps(file_url)}; return 1")
        time.sleep(0.5)
        _, url_now, _ = a.value("GET", sid, "/url")
        check("http page cannot JS-navigate into file://",
              url_now == f"{origin}/login", f"{url_now!r}")

        # Session opt-out of private network also drops file access
        # when it was only implied by --allow-private-network.
        status, sid_optout, caps2, payload = a.session(caps={
            "rapidon:options": {"allowPrivateNetwork": False}})
        check("A opt-out session created", status == 200 and sid_optout,
              f"{status} {payload}")
        if sid_optout:
            check("opt-out capability echo allowFileAccess=false",
                  (caps2.get("rapidon:options") or {}).get("allowFileAccess")
                  is False, f"{caps2.get('rapidon:options')}")
            status, payload = a.navigate(sid_optout, file_url)
            err, msg = error_of(payload)
            check("opt-out session file:// blocked",
                  status == 400 and err == "invalid argument",
                  f"{status} {err} {msg}")
            a.cmd("DELETE", sid_optout, "")

        # --- Task 5: element submit ---
        a.navigate(sid, f"{origin}/login")
        _, user_eid, _ = a.find(sid, "#username")
        _, pass_eid, _ = a.find(sid, "#password")
        a.cmd("POST", sid, f"/element/{user_eid}/value", {"text": "demo"})
        a.cmd("POST", sid, f"/element/{pass_eid}/value",
              {"text": "rapidon"})
        status, payload = a.cmd(
            "POST", sid, f"/element/{pass_eid}/submit", {})
        check("submit on field inside form returns 200",
              status == 200, f"{status} {payload}")
        _, url_now, _ = a.value("GET", sid, "/url")
        check("submit posted login form and landed on /protected",
              url_now == f"{origin}/protected", f"{url_now!r}")
        _, heading, _ = a.find(sid, "#protected-heading")
        check("protected page element present after submit", bool(heading))

        # Submit on the <form> element itself.
        a.navigate(sid, f"{origin}/login")
        _, form_eid, _ = a.find(sid, "#login-form")
        _, user_eid, _ = a.find(sid, "#username")
        _, pass_eid, _ = a.find(sid, "#password")
        a.cmd("POST", sid, f"/element/{user_eid}/value", {"text": "demo"})
        a.cmd("POST", sid, f"/element/{pass_eid}/value",
              {"text": "rapidon"})
        status, payload = a.cmd(
            "POST", sid, f"/element/{form_eid}/submit", {})
        _, url_now, _ = a.value("GET", sid, "/url")
        check("submit on the form element itself works",
              status == 200 and url_now == f"{origin}/protected",
              f"{status} {url_now!r} {payload}")

        # Cancelable submit event fires exactly once; preventDefault
        # vetoes the navigation.
        a.navigate(sid, f"{origin}/count")
        _, q_eid, _ = a.find(sid, "#q")
        status, payload = a.cmd("POST", sid, f"/element/{q_eid}/submit", {})
        _, count, _ = a.script(sid, "return window.__submitCount")
        _, url_now, _ = a.value("GET", sid, "/url")
        check("submit event fired exactly once",
              status == 200 and count == 1, f"{status} count={count!r}")
        check("preventDefault vetoed submit navigation",
              url_now == f"{origin}/count", f"{url_now!r}")

        # No form ancestor -> explicit W3C error.
        a.navigate(sid, f"{origin}/login")
        _, div_eid, _ = a.find(sid, "#no-form")
        status, payload = a.cmd(
            "POST", sid, f"/element/{div_eid}/submit", {})
        err, msg = error_of(payload)
        check("submit with no form ancestor -> no such element",
              status == 404 and err == "no such element",
              f"{status} {err} {msg}")
        # Unknown element id -> stale element reference.
        status, payload = a.cmd(
            "POST", sid, "/element/no-such-id/submit", {})
        err, msg = error_of(payload)
        check("submit with unknown element id -> stale element reference",
              status == 404 and err == "stale element reference",
              f"{status} {err} {msg}")

        # --- Task 9: /wd/hub prefix ---
        status, payload = a.raw("GET", "/wd/hub/status")
        check("GET /wd/hub/status -> 200 ready",
              status == 200
              and (payload.get("value") or {}).get("ready") is True,
              f"{status} {payload}")
        status, payload = a.raw("GET", "/status")
        check("GET /status still -> 200 ready (unprefixed unchanged)",
              status == 200
              and (payload.get("value") or {}).get("ready") is True,
              f"{status} {payload}")
        status, hub_sid, _, payload = a.session(prefix="/wd/hub")
        check("POST /wd/hub/session creates a session",
              status == 200 and bool(hub_sid), f"{status} {payload}")
        if hub_sid:
            status, payload = a.navigate(
                hub_sid, f"{origin}/login", prefix="/wd/hub")
            check("POST /wd/hub/session/{id}/url navigates",
                  status == 200, f"{status} {payload}")
            _, title, _ = a.value("GET", hub_sid, "/title",
                                  prefix="/wd/hub")
            check("GET /wd/hub/session/{id}/title", title == "Login",
                  f"{title!r}")
            fstatus, hub_eid, _ = a.find(hub_sid, "#username",
                                         prefix="/wd/hub")
            check("POST /wd/hub/session/{id}/element finds",
                  fstatus == 200 and bool(hub_eid))
            # Prefixed session is the same session unprefixed.
            _, title2, _ = a.value("GET", hub_sid, "/title")
            check("prefixed session reachable unprefixed too",
                  title2 == "Login", f"{title2!r}")
            status, payload = a.cmd("DELETE", hub_sid, "",
                                    prefix="/wd/hub")
            check("DELETE /wd/hub/session/{id} ends session",
                  status == 200, f"{status} {payload}")
        status, payload = a.raw("GET", "/wd/hub/json/version")
        check("GET /wd/hub/json/version unwrapped like /json/version",
              status == 200 and "Browser" in payload,
              f"{status} {payload}")
        status, payload = a.raw("GET", "/wd/hub/no-such-route")
        err, msg = error_of(payload)
        check("unknown /wd/hub route still 404 unknown command",
              status == 404 and err == "unknown command",
              f"{status} {err} {msg}")
        a.cmd("DELETE", sid, "")

        # --- Driver B: no opt-ins, auth token on ---
        b = Driver(binary, ["--auth-token", "round7-token"])
        drivers.append(b)
        if check("driver B starts (no opt-ins, auth token)", b.started):
            status, payload = b.raw("GET", "/wd/hub/status")
            check("GET /wd/hub/status is public under auth (like /status)",
                  status == 200, f"{status} {payload}")
            status, payload = b.raw(
                "POST", "/wd/hub/session",
                {"capabilities": {"alwaysMatch": {}}})
            check("POST /wd/hub/session without token -> 401",
                  status == 401, f"{status} {payload}")
            status, b_sid, b_caps, payload = b.session(
                token="round7-token")
            check("B session created with token",
                  status == 200 and bool(b_sid), f"{status} {payload}")
            check("B capability echo allowFileAccess=false",
                  (b_caps.get("rapidon:options") or {}).get("allowFileAccess")
                  is False, f"{b_caps.get('rapidon:options')}")
            if b_sid:
                status, payload = b.navigate(b_sid, file_url,
                                             token="round7-token")
                err, msg = error_of(payload)
                check("file:// blocked without operator opt-in",
                      status == 400 and err == "invalid argument"
                      and "--allow-file-access" in msg,
                      f"{status} {err} {msg}")
                status, payload = b.navigate(
                    b_sid, f"{origin}/login", token="round7-token")
                check("private http:// still SSRF-blocked without opt-in",
                      status >= 400, f"{status} {payload}")
                b.cmd("DELETE", b_sid, "", token="round7-token")

        # --- Driver C: --allow-file-access only ---
        c = Driver(binary, ["--allow-file-access"])
        drivers.append(c)
        if check("driver C starts (--allow-file-access only)", c.started):
            status, c_sid, c_caps, payload = c.session()
            check("C session created", status == 200 and bool(c_sid),
                  f"{status} {payload}")
            check("C capability echo allowFileAccess=true, "
                  "allowPrivateNetwork=false",
                  (c_caps.get("rapidon:options") or {}).get("allowFileAccess")
                  is True
                  and (c_caps.get("rapidon:options") or {})
                  .get("allowPrivateNetwork") is False,
                  f"{c_caps.get('rapidon:options')}")
            if c_sid:
                status, payload = c.navigate(c_sid, file_url)
                _, title, _ = c.value("GET", c_sid, "/title")
                check("file:// works with --allow-file-access alone",
                      status == 200 and title == "Local File",
                      f"{status} {title!r} {payload}")
                status, payload = c.navigate(c_sid, f"{origin}/login")
                check("private http:// still SSRF-blocked with "
                      "--allow-file-access alone",
                      status >= 400, f"{status} {payload}")
                c.cmd("DELETE", c_sid, "")
    finally:
        for d in drivers:
            d.stop()
        fixture.shutdown()
        tmp.cleanup()
    return finish()


def finish():
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
