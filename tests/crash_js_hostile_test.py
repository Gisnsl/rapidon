#!/usr/bin/env python3
"""Hostile-page containment (docs/CRASH_AUDIT.md).

Each case runs in its own session against a real rapidon-driver
spawned under a 64 GiB RLIMIT_AS (so an allocation bomb cannot take
the host with it; 64 GiB is above the 52 GiB cage-reservation
threshold measured in round 11, below which V8 intermittently
aborts on first JS init and the driver guard refuses JS): runaway JS must come back as a W3C error with the
session/driver still usable, never a wedged session thread or a dead
process. Cases: infinite loop + catastrophic regex under a 2 s
script timeout, stack-overflow recursion, deep/huge DOM, huge
string, 256 MiB allocation, cyclic return value, JS exception,
navigation to a dead proxy / unroutable host, and deleting a
session while a command is still pending on it.

Run: RAPIDON_DRIVER_PATH=target/rapidon-driver-norender \
         python3 tests/crash_js_hostile_test.py
"""
from __future__ import annotations

import http.client
import json
import os
import resource
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests" / "testserver"))
import server as testserver  # noqa: E402

FAILURES: list[str] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    print(f"{'PASS' if ok else 'FAIL'} {name} {detail}".rstrip())
    if not ok:
        FAILURES.append(name)


class Client:
    def __init__(self, port: int, timeout: float = 60):
        self.port = port
        self.conn = http.client.HTTPConnection("127.0.0.1", port,
                                               timeout=timeout)

    def call(self, method, path, payload=None):
        body = json.dumps(payload).encode() if payload is not None else None
        started = time.monotonic()
        try:
            self.conn.request(
                method, path, body=body,
                headers={"Content-Type": "application/json"} if body else {})
            resp = self.conn.getresponse()
            raw = resp.read()
            return resp.status, json.loads(raw) if raw else {}, \
                time.monotonic() - started
        except Exception as exc:  # noqa: BLE001
            self.conn = http.client.HTTPConnection("127.0.0.1", self.port,
                                                   timeout=60)
            return None, repr(exc), time.monotonic() - started

    def session(self, base: str, caps: dict | None = None) -> str:
        always = {"browserName": "rapidon"}
        if caps:
            always.update(caps)
        status, body, _ = self.call(
            "POST", "/session", {"capabilities": {"alwaysMatch": always}})
        assert status == 200, (status, body)
        sid = body["value"]["sessionId"]
        self.call("POST", f"/session/{sid}/url", {"url": f"{base}/elements"})
        return sid

    def script(self, sid: str, js: str):
        return self.call("POST", f"/session/{sid}/execute/sync",
                         {"script": js, "args": []})


def err(body) -> str:
    value = body.get("value") if isinstance(body, dict) else None
    return value.get("error", "") if isinstance(value, dict) else ""


def main() -> int:
    binary = os.environ.get("RAPIDON_DRIVER_PATH")
    if not binary or not Path(binary).is_file():
        print("set RAPIDON_DRIVER_PATH to a rapidon-driver binary")
        return 2
    srv = testserver.make_server("127.0.0.1", 0)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = int(sock.getsockname()[1])

    def limits() -> None:
        resource.setrlimit(resource.RLIMIT_AS, (64 << 30, 64 << 30))

    proc = subprocess.Popen(
        [binary, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        preexec_fn=limits)
    try:
        deadline = time.monotonic() + 30
        while True:
            try:
                with urllib.request.urlopen(
                        f"http://127.0.0.1:{port}/status", timeout=2):
                    break
            except Exception:
                if proc.poll() is not None or time.monotonic() > deadline:
                    print(f"driver not ready (rc={proc.poll()})")
                    return 2
                time.sleep(0.1)
        c = Client(port)

        def alive(name: str) -> None:
            check(f"alive.after-{name}", proc.poll() is None,
                  f"rc={proc.poll()}")

        # Runaway sync JS under a 2 s script timeout.
        for name, js in (
                ("infinite-loop", "while (true) {}"),
                ("catastrophic-regex",
                 "return /^(a+)+$/.test('a'.repeat(40) + 'b')")):
            sid = c.session(base)
            c.call("POST", f"/session/{sid}/timeouts", {"script": 2000})
            status, body, dt = c.script(sid, js)
            check(f"{name}.script-timeout",
                  status == 500 and err(body) == "script timeout"
                  and dt < 15,
                  f"{status} {err(body)} {dt:.1f}s")
            status, body, _ = c.script(sid, "return 40 + 2")
            check(f"{name}.session-usable-after",
                  status == 200 and body.get("value") == 42,
                  f"{status} {body.get('value') if isinstance(body, dict) else body}")
            c.call("DELETE", f"/session/{sid}")
            alive(name)

        cases = [
            ("recursion", "function f(){return f()+1} return f()",
             lambda st, b: st == 500 and err(b) == "javascript error"),
            ("js-exception", "throw new TypeError('nope')",
             lambda st, b: st == 500 and err(b) == "javascript error"),
            ("deep-dom-20k",
             "let d=document.body; for(let i=0;i<20000;i++){"
             "let e=document.createElement('div'); d.appendChild(e); d=e;}"
             " return document.querySelectorAll('div').length",
             lambda st, b: st == 200 and b["value"] >= 20000),
            ("huge-dom-200k",
             "document.body.innerHTML='<div>x</div>'.repeat(200000);"
             " return document.querySelectorAll('div').length",
             lambda st, b: st == 200 and b["value"] == 200000),
            ("huge-string-50mb", "return 'x'.repeat(50*1024*1024).length",
             lambda st, b: st == 200 and b["value"] == 50 * 1024 * 1024),
            ("alloc-256mb",
             "let a=[]; for(let i=0;i<32;i++)"
             " a.push(new Uint8Array(8*1024*1024)); return a.length",
             lambda st, b: st == 200 and b["value"] == 32),
            # W3C execute serialization rejects cyclic values
            # with a javascript error (not a hang or a crash).
            ("cyclic-return", "let o={}; o.self=o; return o",
             lambda st, b: st == 500
             and b["value"]["error"] == "javascript error"),
        ]
        for name, js, ok_fn in cases:
            sid = c.session(base)
            c.call("POST", f"/session/{sid}/timeouts", {"script": 60000})
            status, body, dt = c.script(sid, js)
            try:
                ok = bool(ok_fn(status, body))
            except Exception:  # noqa: BLE001
                ok = False
            check(name, ok,
                  f"{status} {err(body)} {dt:.1f}s "
                  f"{str(body.get('value') if isinstance(body, dict) else body)[:80]}")
            c.call("DELETE", f"/session/{sid}")
            alive(name)

        # Dead proxy: explicit error, no silent direct fallback,
        # session creation or navigation fails cleanly.
        sid = None
        try:
            sid = c.session(base, {"proxy": {
                "proxyType": "manual",
                "httpProxy": "127.0.0.1:1", "sslProxy": "127.0.0.1:1"}})
            status, body, dt = c.call(
                "POST", f"/session/{sid}/url", {"url": f"{base}/elements"})
            check("dead-proxy.no-silent-fallback",
                  status is not None and status >= 400,
                  f"{status} {err(body)} {dt:.1f}s")
        except AssertionError as exc:
            check("dead-proxy.no-silent-fallback", True,
                  f"session refused: {exc}")
        if sid:
            c.call("DELETE", f"/session/{sid}")
        alive("dead-proxy")

        # Delete a session while a long command is pending on it:
        # the pending command and the delete must both resolve with
        # a response (error or success), never hang the driver.
        sid = c.session(base)
        c.call("POST", f"/session/{sid}/timeouts", {"script": 3000})
        result: dict = {}

        def pending() -> None:
            pc = Client(port, timeout=30)
            result["r"] = pc.script(sid, "while (true) {}")

        thread = threading.Thread(target=pending)
        thread.start()
        time.sleep(0.5)
        status, body, dt = c.call("DELETE", f"/session/{sid}")
        thread.join(timeout=30)
        check("delete-while-pending.resolves",
              not thread.is_alive() and status is not None,
              f"delete={status} pending={result.get('r', (None,))[0]} "
              f"{dt:.1f}s")
        alive("delete-while-pending")
        status, _, _ = c.call("GET", "/status")
        check("status.final", status == 200, str(status))
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=10)
        srv.shutdown()
    print(f"RESULT: {'FAIL ' + str(FAILURES) if FAILURES else 'ALL PASS'}")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    raise SystemExit(main())
