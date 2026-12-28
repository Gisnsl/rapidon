#!/usr/bin/env python3
"""RAPIDON Windows x86_64 harness test (round 8).

Runs a rapidon-driver.exe (x86_64-pc-windows-msvc) under Wine and
exercises the WebDriver surface end to end: --version, /status,
session create, goto (project test server), title, execute JS,
find element + send_keys/click, network capture + HAR, screenshot
(render variant; honest unsupported error on norender), session
delete.

Wine shares the host network namespace, so the guest driver binds
127.0.0.1:<port> on the host directly -- no port forwarding.

IMPORTANT: passing under Wine is NOT proof of running on real
Windows. It proves the PE loads, its imported DLLs resolve against
Wine's implementations, and the WebDriver surface works through
Wine's Win32 layer. Real-Windows verification (clean machine, real
DLLs, paths, firewall prompts) remains separate. See
docs/round8-windows.md.

Usage:
    python3 tests/windows_wine_test.py <path-to-rapidon-driver.exe>
        [--wine PATH] [--prefix DIR] [--port N]
        [--testserver-port N] [--ready-timeout SECONDS]
        [--expect-screenshot | --expect-no-screenshot]

Exit code is non-zero if any check fails.
"""
from __future__ import annotations

import os
import sys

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

    def __call__(self, method, path, body=None, timeout=60):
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


def wine_env(prefix):
    env = dict(os.environ)
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    env["WINEPREFIX"] = str(prefix)
    env["WINEARCH"] = "win64"
    # Silence Wine's fixme chatter; keep real errors.
    env["WINEDEBUG"] = "err+all,fixme-all"
    env["WINEDLLOVERRIDES"] = "mscoree,mshtml="
    return env


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("binary", help="path to rapidon-driver.exe")
    ap.add_argument("--wine", default="wine64")
    # Default prefix lives in the workspace, not /tmp: on this VM /tmp
    # is a 512M tmpfs and a Wine prefix does not fit (prefix creation
    # fails halfway and api-ms-win-crt-* imports then fail to resolve).
    ap.add_argument("--prefix", default=str(
        ROOT / "target/round8-windows/wine-prefix"))
    ap.add_argument("--port", type=int, default=0)
    ap.add_argument("--testserver-port", type=int, default=0)
    ap.add_argument("--ready-timeout", type=float, default=180)
    shot = ap.add_mutually_exclusive_group()
    shot.add_argument("--expect-screenshot", action="store_true",
                      help="render variant: screenshot must be a PNG")
    shot.add_argument("--expect-no-screenshot", action="store_true",
                      help="norender variant: screenshot must error "
                           "honestly as unsupported")
    args = ap.parse_args()

    binary = Path(args.binary).expanduser().resolve()
    if not binary.is_file():
        print(f"FAIL binary not found: {binary}")
        return 2
    wine = args.wine if shutil.which(args.wine) else None
    if wine is None:
        for cand in ("/usr/lib/wine/wine64", "/usr/bin/wine64",
                     "/usr/bin/wine"):
            if Path(cand).is_file():
                wine = cand
                break
    if wine is None:
        print("FAIL wine64 not found")
        return 2
    print(f"binary={binary} wine={wine} prefix={args.prefix}")
    env = wine_env(Path(args.prefix))
    ver = subprocess.run([wine, "--version"], env=env,
                         capture_output=True, text=True, timeout=60)
    print(f"wine --version: {(ver.stdout or ver.stderr).strip()}")

    # --- --version / --help under Wine (also initializes the prefix)
    t0 = time.monotonic()
    proc = subprocess.run([wine, str(binary), "--version"], env=env,
                          capture_output=True, text=True, timeout=300)
    TIMINGS["version_s"] = round(time.monotonic() - t0, 3)
    out = (proc.stdout or "") + (proc.stderr or "")
    check("--version exit 0 + names rapidon-driver",
          proc.returncode == 0 and "rapidon-driver" in out,
          f"rc={proc.returncode} out={out[-500:]}")
    print(f"version output: {proc.stdout.strip()!r} "
          f"({TIMINGS['version_s']}s incl. prefix init if first run)")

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

        cmd = [wine, str(binary), "--host", "127.0.0.1",
               "--port", str(driver_port), "--allow-private-network"]
        print("launch:", " ".join(cmd), flush=True)
        spawn_t = time.monotonic()
        driver_proc = subprocess.Popen(
            cmd, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True)
        ready = None
        last = "no attempt"
        deadline = spawn_t + args.ready_timeout
        while time.monotonic() < deadline:
            if driver_proc.poll() is not None:
                last = f"driver exited early rc={driver_proc.returncode}"
                break
            try:
                status, body = http("GET", "/status", timeout=5)
                if status == 200:
                    ready = body
                    break
                last = f"HTTP {status} {body}"
            except Exception as exc:
                last = repr(exc)
            time.sleep(0.1)
        if ready is None:
            check("driver /status ready", False, last)
            try:
                out, _ = driver_proc.communicate(timeout=5)
                print("driver output:\n", (out or "")[-3000:])
            except Exception:
                pass
            return 1
        TIMINGS["cold_open_s"] = round(time.monotonic() - spawn_t, 3)
        value = ready.get("value", ready)
        check("driver /status ready", value.get("ready") is True, ready)
        check("/status os.name == 'windows'",
              value.get("os", {}).get("name") == "windows", value)
        print(f"status value: {json.dumps(value)[:300]}")
        print(f"cold_open_s={TIMINGS['cold_open_s']} (Wine, not Windows)")

        t0 = time.monotonic()
        status, created = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"browserName": "rapidon",
                            "rapidon:options": {"captureNetwork": True}}}},
            timeout=180)
        TIMINGS["session_create_s"] = round(time.monotonic() - t0, 3)
        if not check("session create", status == 200, created):
            return 1
        session = created["value"]["sessionId"]
        caps = created["value"].get("capabilities", {})
        check("session platformName == 'windows'",
              caps.get("platformName") == "windows", caps)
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

        status, body = wd("POST", "/url", {"url": ts_base + "/elements"})
        check("goto /elements", status == 200, body)
        status, body = wd("GET", "/title")
        check("title == 'Elements Test'",
              status == 200 and body.get("value") == "Elements Test", body)
        field = find("#text-input")
        status, body = wd("POST", f"/element/{field}/clear", {})
        check("clear #text-input", status == 200, body)
        status, body = wd("POST", f"/element/{field}/value",
                          {"text": "rapidon-windows"})
        check("send_keys #text-input", status == 200, body)
        status, body = wd("GET", f"/element/{field}/property/value")
        check("input value == 'rapidon-windows'",
              status == 200 and body.get("value") == "rapidon-windows",
              body)
        counter_btn = find("#counter-btn")
        status, body = wd("POST", f"/element/{counter_btn}/click", {})
        check("click #counter-btn", status == 200, body)
        counter = find("#counter")
        status, body = wd("GET", f"/element/{counter}/text")
        check("counter text == '1'",
              status == 200 and body.get("value") == "1", body)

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

        # --- screenshot (render) / honest error (norender)
        status, body = wd("GET", "/screenshot")
        if args.expect_screenshot:
            png = b""
            if status == 200 and isinstance(body.get("value"), str):
                try:
                    png = base64.b64decode(body["value"])
                except Exception:
                    png = b""
            check("screenshot is a PNG",
                  png[:8] == b"\x89PNG\r\n\x1a\n" and len(png) > 1000,
                  f"status={status} png_bytes={len(png)}")
            print(f"screenshot png_bytes={len(png)}")
        elif args.expect_no_screenshot:
            err = json.dumps(body)
            check("screenshot honestly unsupported (norender)",
                  status != 200 and "unsupported" in err.lower(),
                  f"status={status} body={err[:300]}")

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
            driver_proc.terminate()
            try:
                rc = driver_proc.wait(timeout=30)
                print(f"driver terminate rc={rc}")
            except subprocess.TimeoutExpired:
                driver_proc.kill()
                print("driver did not exit on terminate; killed")
        # Make sure no wine server keeps the prefix/port around.
        subprocess.run(["wineserver", "-k"], env=env,
                       capture_output=True, timeout=30)
        if ts_proc.poll() is None:
            ts_proc.terminate()
            try:
                ts_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                ts_proc.kill()

    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(json.dumps({"mode": "wine", "passed": passed,
                      "total": len(RESULTS), "timings_s": TIMINGS},
                     indent=2))
    print(f"RESULT {passed}/{len(RESULTS)} (WINE - not real Windows)")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
