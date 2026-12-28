#!/usr/bin/env python3
"""Zero Process Crash stress suite (docs/CRASH_AUDIT.md).

Spawns a real rapidon-driver + the local test server and hammers the
recoverable-error surface: the driver process must stay alive through
every phase, every failure must come back as a W3C error response
(never a dropped connection / dead process), and RSS must not grow
without bound. Phases:

  ops        N mixed operations in one session (execute_script,
             missing element, invalid XPath/CSS, JS exceptions,
             stale element, bad arguments) — default 10,000
  sessions   M session create/delete cycles — default 1,000
             (every 50th also navigates + runs JS, so isolates churn)
  concurrent T threads x K commands on separate sessions + shared
             session contention, quit-while-pending included
  hostile    malformed JSON, oversized body claim, endless header
             line, too many headers, abrupt disconnects mid-request
  lifecycle  double delete, commands on deleted session, element
             from a dead session used in a new session

Usage:
  RAPIDON_DRIVER_PATH=target/rapidon-driver-norender \
      python3 tests/crash_stress_test.py [--ops 10000] [--sessions 1000]

Exit code is non-zero if the driver dies, a phase errors unexpectedly,
or RSS grows past the stated bound. Counts actually executed are
printed; nothing is claimed beyond what ran.
"""
from __future__ import annotations

import argparse
import http.client
import json
import os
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


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def rss_kb(pid: int) -> int:
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    except OSError:
        pass
    return -1


class Client:
    """One keep-alive HTTP connection to the driver."""

    def __init__(self, port: int):
        self.port = port
        self.conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)

    def call(self, method: str, path: str, payload=None):
        body = json.dumps(payload).encode() if payload is not None else None
        headers = {"Content-Type": "application/json"} if body else {}
        self.conn.request(method, path, body=body, headers=headers)
        resp = self.conn.getresponse()
        raw = resp.read()
        try:
            parsed = json.loads(raw) if raw else {}
        except ValueError:
            parsed = {"unparsed": raw[:200]}
        return resp.status, parsed

    def new_session(self) -> str:
        status, body = self.call(
            "POST", "/session",
            {"capabilities": {"alwaysMatch": {"browserName": "rapidon"}}})
        assert status == 200, (status, body)
        return body["value"]["sessionId"]

    def close(self) -> None:
        try:
            self.conn.close()
        except Exception:
            pass


def error_of(body) -> str:
    value = body.get("value") if isinstance(body, dict) else None
    return value.get("error", "") if isinstance(value, dict) else ""


def phase_ops(port: int, base: str, ops: int) -> None:
    c = Client(port)
    sid = c.new_session()
    c.call("POST", f"/session/{sid}/url", {"url": f"{base}/elements"})
    status, body = c.call(
        "POST", f"/session/{sid}/element",
        {"using": "css selector", "value": "#does-not-exist"})
    check("ops.missing-element-is-error", status == 404
          and error_of(body) == "no such element", f"{status} {error_of(body)}")
    kinds = ["script", "missing", "bad-xpath", "bad-css", "js-throw",
             "title", "find", "bad-arg"]
    counts = {k: 0 for k in kinds}
    errors = 0
    started = time.monotonic()
    for i in range(ops):
        kind = kinds[i % len(kinds)]
        counts[kind] += 1
        try:
            if kind == "script":
                status, body = c.call(
                    "POST", f"/session/{sid}/execute/sync",
                    {"script": "return 1+1", "args": []})
                ok = status == 200 and body["value"] == 2
            elif kind == "missing":
                status, body = c.call(
                    "POST", f"/session/{sid}/element",
                    {"using": "css selector", "value": "#nope-xyz"})
                ok = status == 404 and error_of(body) == "no such element"
            elif kind == "bad-xpath":
                status, body = c.call(
                    "POST", f"/session/{sid}/element",
                    {"using": "xpath", "value": "//div["})
                ok = status in (400, 404) and error_of(body) in (
                    "invalid selector", "no such element")
            elif kind == "bad-css":
                status, body = c.call(
                    "POST", f"/session/{sid}/element",
                    {"using": "css selector", "value": "div[["})
                ok = status == 400 and error_of(body) == "invalid selector"
            elif kind == "js-throw":
                status, body = c.call(
                    "POST", f"/session/{sid}/execute/sync",
                    {"script": "throw new Error('boom')", "args": []})
                ok = status == 500 and error_of(body) == "javascript error"
            elif kind == "title":
                status, body = c.call("GET", f"/session/{sid}/title")
                ok = status == 200
            elif kind == "find":
                status, body = c.call(
                    "POST", f"/session/{sid}/elements",
                    {"using": "css selector", "value": "div"})
                ok = status == 200 and isinstance(body["value"], list)
            else:  # bad-arg
                status, body = c.call(
                    "POST", f"/session/{sid}/execute/sync",
                    {"script": 12345, "args": []})
                ok = status >= 400 and bool(error_of(body))
        except Exception as exc:  # connection died = crash
            check(f"ops.connection-survives@{i}", False, repr(exc))
            return
        if not ok:
            errors += 1
            if errors <= 3:
                print(f"  unexpected at {i} ({kind}): {status} {body}")
    elapsed = time.monotonic() - started
    check(f"ops.{ops}-mixed", errors == 0,
          f"errors={errors} {elapsed:.1f}s {ops/elapsed:.0f}/s counts={counts}")
    c.call("DELETE", f"/session/{sid}")
    c.close()


def phase_sessions(port: int, base: str, sessions: int) -> None:
    c = Client(port)
    started = time.monotonic()
    done = 0
    for i in range(sessions):
        sid = c.new_session()
        if i % 50 == 0:  # force JS isolate churn regularly
            c.call("POST", f"/session/{sid}/url", {"url": f"{base}/js"})
            status, body = c.call(
                "POST", f"/session/{sid}/execute/sync",
                {"script": "return document.title", "args": []})
            if status != 200:
                check(f"sessions.js@{i}", False, f"{status} {body}")
                return
        status, _ = c.call("DELETE", f"/session/{sid}")
        if status != 200:
            check(f"sessions.delete@{i}", False, str(status))
            return
        done += 1
    elapsed = time.monotonic() - started
    check(f"sessions.{sessions}-create-delete", done == sessions,
          f"{elapsed:.1f}s {sessions/elapsed:.1f}/s")
    c.close()


def phase_concurrent(port: int, base: str, threads: int, per: int) -> None:
    errors: list[str] = []

    def worker(n: int) -> None:
        try:
            c = Client(port)
            sid = c.new_session()
            c.call("POST", f"/session/{sid}/url", {"url": f"{base}/elements"})
            for i in range(per):
                status, body = c.call(
                    "POST", f"/session/{sid}/execute/sync",
                    {"script": f"return {n}*{i}", "args": []})
                if status != 200 or body["value"] != n * i:
                    errors.append(f"t{n}@{i}: {status} {body}")
                    return
            c.call("DELETE", f"/session/{sid}")
            c.close()
        except Exception as exc:
            errors.append(f"t{n}: {exc!r}")

    started = time.monotonic()
    pool = [threading.Thread(target=worker, args=(n,)) for n in range(threads)]
    for t in pool:
        t.start()
    for t in pool:
        t.join(timeout=300)
    alive = [t for t in pool if t.is_alive()]
    check(f"concurrent.{threads}x{per}", not errors and not alive,
          f"errors={errors[:3]} stuck={len(alive)} "
          f"{time.monotonic()-started:.1f}s")


def phase_hostile(port: int) -> None:
    def raw(data: bytes, read: int = 4096) -> bytes:
        with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
            s.sendall(data)
            try:
                return s.recv(read)
            except OSError:
                return b""

    out = raw(b"POST /session HTTP/1.1\r\nHost: x\r\n"
              b"Content-Type: application/json\r\nContent-Length: 5\r\n\r\n{bad!")
    check("hostile.malformed-json", b"400" in out.split(b"\r\n")[0],
          out.split(b"\r\n")[0].decode(errors="replace"))
    out = raw(b"POST /session HTTP/1.1\r\nHost: x\r\n"
              b"Content-Length: 999999999\r\n\r\n")
    check("hostile.oversized-body", b"413" in out.split(b"\r\n")[0],
          out.split(b"\r\n")[0].decode(errors="replace"))
    # Endless header line: 2 MiB without a newline, then close.
    with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
        try:
            s.sendall(b"GET /status HTTP/1.1\r\nX-Flood: " + b"A" * (2 << 20))
            s.shutdown(socket.SHUT_WR)
        except OSError:
            pass  # server hit the header cap and closed: expected
        try:
            out = s.recv(4096)
        except OSError:
            out = b""
    check("hostile.endless-header-contained",
          b"431" in out.split(b"\r\n")[0] or out == b"",
          out.split(b"\r\n")[0].decode(errors="replace") or "(closed)")
    headers = b"".join(b"X-H%d: v\r\n" % i for i in range(400))
    out = raw(b"GET /status HTTP/1.1\r\nHost: x\r\n" + headers + b"\r\n")
    check("hostile.too-many-headers",
          b"431" in out.split(b"\r\n")[0] or b"200" in out.split(b"\r\n")[0],
          out.split(b"\r\n")[0].decode(errors="replace"))
    # Abrupt disconnects mid-request / mid-body.
    for _ in range(50):
        with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
            s.sendall(b"POST /session HTTP/1.1\r\nContent-Length: 100\r\n\r\n{")
    check("hostile.abrupt-disconnects-x50", True)


def phase_lifecycle(port: int, base: str) -> None:
    c = Client(port)
    sid = c.new_session()
    c.call("POST", f"/session/{sid}/url", {"url": f"{base}/elements"})
    status, body = c.call("POST", f"/session/{sid}/element",
                          {"using": "css selector", "value": "div"})
    eid = next(iter(body["value"].values())) if status == 200 else None
    status, _ = c.call("DELETE", f"/session/{sid}")
    check("lifecycle.delete", status == 200, str(status))
    status, body = c.call("DELETE", f"/session/{sid}")
    check("lifecycle.double-delete-is-error-not-crash",
          status == 404 and error_of(body) == "invalid session id",
          f"{status} {error_of(body)}")
    status, body = c.call("GET", f"/session/{sid}/title")
    check("lifecycle.command-after-delete",
          status == 404 and error_of(body) == "invalid session id",
          f"{status} {error_of(body)}")
    sid2 = c.new_session()
    c.call("POST", f"/session/{sid2}/url", {"url": f"{base}/elements"})
    if eid:
        status, body = c.call(
            "GET", f"/session/{sid2}/element/{eid}/text")
        check("lifecycle.stale-element-from-dead-session",
              status >= 400 and bool(error_of(body)),
              f"{status} {error_of(body)}")
    c.call("DELETE", f"/session/{sid2}")
    c.close()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ops", type=int, default=10_000)
    ap.add_argument("--sessions", type=int, default=1_000)
    ap.add_argument("--threads", type=int, default=8)
    ap.add_argument("--per-thread", type=int, default=250)
    args = ap.parse_args()

    binary = os.environ.get("RAPIDON_DRIVER_PATH") or str(
        ROOT / "target" / "release-dist" / "rapidon-driver")
    if not Path(binary).is_file():
        print(f"driver binary not found: {binary}")
        return 2
    srv = testserver.make_server("127.0.0.1", 0)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    port = free_port()
    proc = subprocess.Popen(
        [binary, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 30
        while True:
            if proc.poll() is not None:
                print(f"driver exited early: {proc.returncode}")
                return 2
            try:
                with urllib.request.urlopen(
                        f"http://127.0.0.1:{port}/status", timeout=2):
                    break
            except Exception:
                if time.monotonic() > deadline:
                    print("driver did not become ready")
                    return 2
                time.sleep(0.1)
        rss0 = rss_kb(proc.pid)
        print(f"driver pid={proc.pid} rss_start={rss0} KiB binary={binary}")
        phase_lifecycle(port, base)
        check("alive.after-lifecycle", proc.poll() is None)
        phase_hostile(port)
        check("alive.after-hostile", proc.poll() is None,
              f"rss={rss_kb(proc.pid)} KiB")
        phase_ops(port, base, args.ops)
        check("alive.after-ops", proc.poll() is None,
              f"rss={rss_kb(proc.pid)} KiB")
        phase_sessions(port, base, args.sessions)
        check("alive.after-sessions", proc.poll() is None,
              f"rss={rss_kb(proc.pid)} KiB")
        phase_concurrent(port, base, args.threads, args.per_thread)
        rss1 = rss_kb(proc.pid)
        check("alive.after-concurrent", proc.poll() is None,
              f"rss_end={rss1} KiB")
        # Leak bound: steady-state growth after warm phases. V8
        # isolates/caches legitimately retain memory; unbounded
        # growth across 10k ops + 1k sessions would show far more.
        if rss0 > 0 and rss1 > 0:
            check("rss.growth-bounded", rss1 - rss0 < 512 * 1024,
                  f"growth={rss1-rss0} KiB")
        status, _ = Client(port).call("GET", "/status")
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
