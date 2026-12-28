#!/usr/bin/env python3
"""RAPIDON Linux ARM64 (aarch64-unknown-linux-gnu) harness test (round 8).

Runs an aarch64 rapidon-driver under qemu-aarch64 with a glibc sysroot
(Debian bookworm arm64 extract) and exercises the WebDriver surface end
to end: --version, /status, session create, goto (project test server),
title, execute JS, find element + send_keys/click, network capture +
HAR 1.2, screenshot (render: valid PNG; norender: explicit unsupported
error), session delete, SIGTERM exit.

qemu-user shares the host network namespace, so the guest driver binds
127.0.0.1:<port> on the host directly. Timings are emulation speed,
never real-device performance.

Usage:
    python3 tests/linux_aarch64_harness_test.py <path-to-rapidon-driver> \
        --sysroot <glibc-sysroot> [--render] [--qemu PATH] [--port N]
"""
from __future__ import annotations

import os
import sys

# This VM's system Python has a stripped stdlib (no json/http/urllib).
# If the restored stdlib is present, re-exec with it on PYTHONPATH.
# No-op on a normal Python install.
try:
    import http.client  # noqa: F401
    import json  # noqa: F401
except ModuleNotFoundError:
    _stdlib = os.path.expanduser(
        "~/workspace/tools/python-stdlib/usr/lib/python3.12")
    if os.path.isdir(_stdlib) and \
            os.environ.get("_RAPIDON_STDLIB_REEXEC") != "1":
        os.environ["PYTHONPATH"] = _stdlib + os.pathsep + os.environ.get(
            "PYTHONPATH", "")
        os.environ["_RAPIDON_STDLIB_REEXEC"] = "1"
        os.execv(sys.executable, [sys.executable] + sys.argv)
    raise

import argparse
import base64
import json
import shutil
import signal
import socket
import subprocess
import time
from pathlib import Path

import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []
TIMINGS = {}


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), str(detail)))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' :: ' + str(detail)[:400]}", flush=True)
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Http:
    def __init__(self, base):
        self.base = base

    def __call__(self, method, path, body=None, timeout=120):
        req = urllib.request.Request(
            self.base + path, method=method,
            data=json.dumps(body or {}).encode() if method != "GET" else None,
            headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, json.load(resp)
        except urllib.error.HTTPError as exc:
            try:
                return exc.code, json.load(exc)
            except Exception:
                return exc.code, {}


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("binary", help="path to aarch64 rapidon-driver binary")
    ap.add_argument("--sysroot", required=True,
                    help="glibc aarch64 sysroot for qemu -L")
    ap.add_argument("--render", action="store_true",
                    help="expect a valid PNG screenshot (render variant); "
                         "without it, expect explicit unsupported error")
    ap.add_argument("--qemu", default="qemu-aarch64")
    ap.add_argument("--qemu-cpu", default="cortex-a76",
                    help="qemu CPU model. Default cortex-a76: V8 is built "
                         "with PAC/BTI and qemu-user's PAC implementation "
                         "SIGILLs at isolate creation on PAC-capable models "
                         "(verified round 7); a76 has no PAC so those "
                         "instructions are NOPs, as on pre-ARMv8.3 hardware.")
    ap.add_argument("--port", type=int, default=0)
    ap.add_argument("--testserver-port", type=int, default=0)
    ap.add_argument("--ready-timeout", type=float, default=180)
    args = ap.parse_args()

    binary = Path(args.binary).expanduser().resolve()
    sysroot = Path(args.sysroot).expanduser().resolve()
    if not binary.is_file() or not sysroot.is_dir():
        print(f"FAIL binary/sysroot missing: {binary} {sysroot}")
        return 2
    qemu = args.qemu
    if not shutil.which(qemu):
        fallback = Path.home() / "workspace/tools/qemu-user/usr/bin/qemu-aarch64"
        if fallback.is_file():
            qemu = str(fallback)
    print(f"binary={binary} sysroot={sysroot} qemu={qemu} "
          f"cpu={args.qemu_cpu} render={args.render}")

    def guest_cmd(*extra):
        return [qemu, "-cpu", args.qemu_cpu, "-L", str(sysroot),
                str(binary), *extra]

    # --- --version (cold, under emulation)
    t0 = time.monotonic()
    proc = subprocess.run(guest_cmd("--version"), capture_output=True,
                          text=True, timeout=120)
    TIMINGS["version_s"] = round(time.monotonic() - t0, 3)
    check("--version prints rapidon-driver",
          proc.returncode == 0 and "rapidon-driver" in proc.stdout,
          f"rc={proc.returncode} out={proc.stdout!r} err={proc.stderr[-300:]!r}")
    print(f"version output: {proc.stdout.strip()!r} "
          f"version_s={TIMINGS['version_s']}")

    driver_port = args.port or free_port()
    ts_port = args.testserver_port or free_port()
    ts_base = f"http://127.0.0.1:{ts_port}"
    ts_proc = subprocess.Popen(
        [sys.executable, str(ROOT / "tests/testserver/server.py"),
         "--port", str(ts_port)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    driver_proc = None
    session = None
    http = Http(f"http://127.0.0.1:{driver_port}")
    sigterm_rc = None
    try:
        ts_http = Http(ts_base)
        deadline = time.monotonic() + 30
        ts_ok = False
        while time.monotonic() < deadline:
            try:
                status, _ = ts_http("GET", "/health", timeout=3)
                if status == 200:
                    ts_ok = True
                    break
            except Exception:
                time.sleep(0.1)
        if not check("testserver ready", ts_ok, f"{ts_base}/health"):
            return 1

        guest_home = Path("/tmp/rapidon-linux-aarch64-test-home")
        guest_home.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ)
        env.pop("DISPLAY", None)
        env.pop("WAYLAND_DISPLAY", None)
        cmd = [qemu, "-cpu", args.qemu_cpu, "-L", str(sysroot),
               "-E", f"HOME={guest_home}", "-E", f"TMPDIR={guest_home}",
               str(binary), "--host", "127.0.0.1",
               "--port", str(driver_port), "--allow-private-network"]
        print("launch:", " ".join(cmd), flush=True)
        spawn_t = time.monotonic()
        driver_proc = subprocess.Popen(
            cmd, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True)
        ready_s = None
        status_body = {}
        deadline = time.monotonic() + args.ready_timeout
        while time.monotonic() < deadline:
            if driver_proc.poll() is not None:
                break
            try:
                status, body = http("GET", "/status", timeout=5)
                if status == 200:
                    ready_s = time.monotonic() - spawn_t
                    status_body = body
                    break
            except Exception:
                pass
            time.sleep(0.1)
        if ready_s is None:
            check("driver /status ready", False,
                  f"rc={driver_proc.poll()}")
            try:
                out, _ = driver_proc.communicate(timeout=5)
                print("driver output:\n", (out or "")[-2000:])
            except Exception:
                pass
            return 1
        TIMINGS["cold_open_s"] = round(ready_s, 3)
        value = status_body.get("value", status_body)
        check("driver /status ready", value.get("ready") is True,
              status_body)
        print(f"status value: {json.dumps(value)[:300]}")
        print(f"cold_open_s={TIMINGS['cold_open_s']}")

        # --- session
        t0 = time.monotonic()
        status, created = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"browserName": "rapidon",
                            "rapidon:options": {"captureNetwork": True}}}})
        TIMINGS["session_create_s"] = round(time.monotonic() - t0, 3)
        if not check("session create", status == 200, created):
            return 1
        session = created["value"]["sessionId"]
        print(f"session={session} "
              f"session_create_s={TIMINGS['session_create_s']}")

        def wd(method, path, body=None, timeout=180):
            return http(method, f"/session/{session}{path}", body, timeout)

        def execute(script):
            status, body = wd("POST", "/execute/sync",
                              {"script": script, "args": []})
            assert status == 200, body
            return body["value"]

        def find(css):
            status, body = wd("POST", "/element",
                              {"using": "css selector", "value": css})
            assert status == 200, body
            return next(iter(body["value"].values()))

        # --- goto + title + JS
        t0 = time.monotonic()
        status, body = wd("POST", "/url", {"url": ts_base + "/js"})
        TIMINGS["goto_js_s"] = round(time.monotonic() - t0, 3)
        check("goto /js", status == 200, body)
        print(f"goto_js_s={TIMINGS['goto_js_s']}")
        status, body = wd("GET", "/title")
        check("title == 'JS DOM Test'",
              status == 200 and body.get("value") == "JS DOM Test", body)
        check("execute JS arithmetic + DOM",
              execute("return 6*7") == 42
              and execute("return document.getElementById('heading')"
                          ".textContent") == "Before JS")
        btn = find("#mutate-btn")
        status, body = wd("POST", f"/element/{btn}/click", {})
        check("click #mutate-btn", status == 200, body)
        check("JS mutated heading after click",
              execute("return document.getElementById('heading')"
                      ".textContent") == "After JS")

        # --- elements: send_keys + click counter
        status, body = wd("POST", "/url", {"url": ts_base + "/elements"})
        check("goto /elements", status == 200, body)
        status, body = wd("GET", "/title")
        check("title == 'Elements Test'",
              status == 200 and body.get("value") == "Elements Test", body)
        field = find("#text-input")
        status, body = wd("POST", f"/element/{field}/clear", {})
        check("clear #text-input", status == 200, body)
        status, body = wd("POST", f"/element/{field}/value",
                          {"text": "rapidon-linux-arm64"})
        check("send_keys #text-input", status == 200, body)
        status, body = wd("GET", f"/element/{field}/property/value")
        check("input value == 'rapidon-linux-arm64'",
              status == 200 and body.get("value") == "rapidon-linux-arm64",
              body)
        counter_btn = find("#counter-btn")
        status, body = wd("POST", f"/element/{counter_btn}/click", {})
        check("click #counter-btn", status == 200, body)
        counter = find("#counter")
        status, body = wd("GET", f"/element/{counter}/text")
        check("counter text == '1'",
              status == 200 and body.get("value") == "1", body)

        # --- screenshot
        status, body = wd("GET", "/screenshot")
        if args.render:
            png = b""
            if status == 200 and isinstance(body.get("value"), str):
                try:
                    png = base64.b64decode(body["value"])
                except Exception:
                    png = b""
            check("screenshot valid PNG",
                  png[:8] == b"\x89PNG\r\n\x1a\n" and len(png) > 100,
                  f"status={status} png_bytes={len(png)}")
            print(f"screenshot_png_bytes={len(png)}")
        else:
            err = json.dumps(body)[:200]
            check("screenshot explicit unsupported (norender)",
                  status != 200 and "unsupported" in err.lower(),
                  f"status={status} body={err}")

        # --- capture + HAR
        status, body = wd("GET", "/rapidon/network/requests")
        urls = [e.get("url", "") for e in body.get("value", [])] \
            if status == 200 else []
        check("capture has /js and /elements requests",
              any(u.endswith("/js") for u in urls)
              and any(u.endswith("/elements") for u in urls), urls)
        status, body = wd("GET", "/rapidon/network/har")
        har = body.get("value", body) if status == 200 else {}
        entries = har.get("log", {}).get("entries", [])
        har_urls = [e.get("request", {}).get("url", "") for e in entries]
        check("HAR 1.2 entries include /js",
              har.get("log", {}).get("version") == "1.2"
              and any(u.endswith("/js") for u in har_urls),
              {"version": har.get("log", {}).get("version"),
               "urls": har_urls})

        # --- delete session
        status, body = http("DELETE", f"/session/{session}")
        check("session delete", status == 200, body)
        session = None
        status, body = http("GET", "/status")
        value = body.get("value", {})
        check("driver still ready after delete",
              status == 200 and value.get("ready") is True, body)
    finally:
        if session and driver_proc and driver_proc.poll() is None:
            try:
                http("DELETE", f"/session/{session}", timeout=10)
            except Exception:
                pass
        if driver_proc and driver_proc.poll() is None:
            driver_proc.send_signal(signal.SIGTERM)
            try:
                sigterm_rc = driver_proc.wait(timeout=60)
                print(f"driver SIGTERM exit rc={sigterm_rc}")
            except subprocess.TimeoutExpired:
                driver_proc.kill()
                print("driver did not exit on SIGTERM; killed")
        if ts_proc.poll() is None:
            ts_proc.terminate()
            try:
                ts_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                ts_proc.kill()

    check("SIGTERM clean exit rc=0", sigterm_rc == 0, f"rc={sigterm_rc}")
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(json.dumps({"passed": passed, "total": len(RESULTS),
                      "timings_s": TIMINGS}, indent=2))
    print(f"RESULT {passed}/{len(RESULTS)} (LINUX-AARCH64/qemu"
          f"{'/render' if args.render else '/norender'})")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
