#!/usr/bin/env python3
"""RAPIDON Android ARM64 harness test (round 7, agent C).

Runs a rapidon-driver binary and exercises the WebDriver surface end to
end: /status, session create, goto (project test server), title,
execute JS, find element + send_keys/click, network capture + HAR,
session delete. Cold-open (spawn -> /status ready), session-create and
goto times are measured and printed as a JSON summary.

Modes (auto-detected from the ELF e_machine field):
  * aarch64 binary  -> Android mode: launched under qemu-aarch64 with
    the real Android 35 Bionic sysroot from
    ~/workspace/chromium-termux/harness/sysroot. qemu-user shares the
    host network namespace, so the guest driver binds 127.0.0.1:<port>
    on the host directly -- no port forwarding is needed or used
    (proven 2026-12-27 with a probe server/client, docs/round7-c.md).
  * x86-64 binary   -> Linux mode: launched directly. This validates
    the checks themselves against the current Linux driver; it is NOT
    an Android test and the output says so.

Usage:
    python3 tests/android_harness_test.py <path-to-rapidon-driver>
        [--mode auto|android|linux] [--qemu PATH] [--sysroot PATH]
        [--port N] [--testserver-port N] [--ready-timeout SECONDS]

Exit code is non-zero if any check fails. Timings under qemu are
emulation speed, never device performance.
"""
from __future__ import annotations

import os
import sys

# This VM's system Python has a stripped stdlib (no json/http/urllib).
# If the restored stdlib is present, re-exec with it on PYTHONPATH.
# No-op on a normal Python install / Termux.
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
DEFAULT_SYSROOT = Path.home() / "workspace/chromium-termux/harness/sysroot"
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


def elf_machine(path):
    """e_machine of an ELF file: 183 = AArch64, 62 = x86-64."""
    with open(path, "rb") as fh:
        head = fh.read(20)
    if head[:4] != b"\x7fELF":
        return None
    endian = "<" if head[5] == 1 else ">"
    return int.from_bytes(head[18:20], "little" if endian == "<" else "big")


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


def ensure_host_symlinks(sysroot):
    """Bionic absolute paths (/system/bin/linker64, /apex/...) must
    resolve on the host for qemu-user. Create the documented symlinks
    if missing; never touch or remove pre-existing ones."""
    for name in ("system", "apex", "linkerconfig"):
        link = Path("/") / name
        target = sysroot / name
        if link.is_symlink() or link.exists():
            print(f"symlink /{name} already present -> "
                  f"{os.readlink(link) if link.is_symlink() else '(dir)'}")
        elif target.exists():
            try:
                link.symlink_to(target)
                print(f"symlink created /{name} -> {target} (left in place)")
            except OSError as exc:
                print(f"WARNING cannot create /{name}: {exc} "
                      f"(need root; guest may fail to load linker64)")
        else:
            print(f"WARNING sysroot missing {target}")


def wait_ready(http, proc, timeout, label):
    """Poll /status until ready, process exit, or timeout. Returns
    (seconds_to_ready, status_body) or (None, last_error)."""
    start = time.monotonic()
    deadline = start + timeout
    last = "no attempt"
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return None, f"{label} exited early rc={proc.returncode}"
        try:
            status, body = http("GET", "/status", timeout=5)
            if status == 200:
                return time.monotonic() - start, body
            last = f"HTTP {status} {body}"
        except Exception as exc:  # connection refused while booting
            last = repr(exc)
        time.sleep(0.1)
    return None, f"timeout after {timeout}s, last: {last}"


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("binary", help="path to rapidon-driver binary")
    ap.add_argument("--mode", choices=("auto", "android", "linux"),
                    default="auto")
    ap.add_argument("--qemu", default="qemu-aarch64",
                    help="qemu-aarch64 binary; falls back to "
                         "~/workspace/tools/qemu-user/usr/bin/qemu-aarch64 "
                         "(durable extract, VM restarts drop apt installs)")
    ap.add_argument("--qemu-cpu", default="cortex-a76",
                    help="qemu CPU model (android mode). Default cortex-a76: "
                         "V8 is built with PAC/BTI (arm_control_flow_integrity="
                         "standard) and qemu-user's PAC implementation "
                         "SIGILLs at isolate creation on PAC-capable models "
                         "(max/neoverse-n2/cortex-a710, verified 2026-12-27); "
                         "a76 has no PAC so those instructions are NOPs, as "
                         "on pre-ARMv8.3 hardware.")
    ap.add_argument("--sysroot", default=str(DEFAULT_SYSROOT))
    ap.add_argument("--port", type=int, default=0, help="driver port")
    ap.add_argument("--testserver-port", type=int, default=0)
    ap.add_argument("--ready-timeout", type=float, default=0,
                    help="seconds to wait for /status "
                         "(default: 180 android/qemu, 30 linux)")
    args = ap.parse_args()

    binary = Path(args.binary).expanduser().resolve()
    if not binary.is_file():
        print(f"FAIL binary not found: {binary}")
        return 2
    machine = elf_machine(binary)
    mode = args.mode
    if mode == "auto":
        mode = "android" if machine == 183 else "linux"
    print(f"binary={binary} e_machine={machine} mode={mode}")
    if mode == "linux":
        print("NOTE linux mode validates the checks only; "
              "this is NOT an Android test.")
    ready_timeout = args.ready_timeout or (180 if mode == "android" else 30)
    driver_port = args.port or free_port()
    ts_port = args.testserver_port or free_port()
    ts_base = f"http://127.0.0.1:{ts_port}"

    # --- project test server (host side; guest reaches it via loopback)
    ts_env = dict(os.environ)
    ts_proc = subprocess.Popen(
        [sys.executable, str(ROOT / "tests/testserver/server.py"),
         "--port", str(ts_port)],
        env=ts_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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

        # --- launch driver
        guest_home = Path("/tmp/rapidon-android-test-home")
        guest_home.mkdir(parents=True, exist_ok=True)
        driver_args = ["--host", "127.0.0.1", "--port", str(driver_port),
                       "--allow-private-network"]
        env = dict(os.environ)
        env.pop("DISPLAY", None)
        if mode == "android":
            sysroot = Path(args.sysroot).expanduser()
            if not check("sysroot present", sysroot.is_dir(), str(sysroot)):
                return 1
            ensure_host_symlinks(sysroot)
            qemu = args.qemu
            if not shutil.which(qemu):
                fallback = Path.home() / "workspace/tools/qemu-user/usr/bin/qemu-aarch64"
                if fallback.is_file():
                    qemu = str(fallback)
            cmd = [qemu, "-cpu", args.qemu_cpu, "-L", str(sysroot),
                   "-E", f"HOME={guest_home}",
                   "-E", f"TMPDIR={guest_home}",
                   str(binary)] + driver_args
        else:
            env["HOME"] = str(guest_home)
            env["TMPDIR"] = str(guest_home)
            cmd = [str(binary)] + driver_args
        print("launch:", " ".join(cmd), flush=True)
        spawn_t = time.monotonic()
        driver_proc = subprocess.Popen(
            cmd, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True)
        ready_s, status_body = wait_ready(
            http, driver_proc, ready_timeout, "driver")
        if ready_s is None:
            check("driver /status ready", False, status_body)
            try:
                out, _ = driver_proc.communicate(timeout=5)
                print("driver output:\n", (out or "")[-2000:])
            except Exception:
                pass
            return 1
        TIMINGS["cold_open_s"] = round(time.monotonic() - spawn_t, 3)
        value = status_body.get("value", status_body)
        check("driver /status ready", value.get("ready") is True,
              status_body)
        print(f"status value: {json.dumps(value)[:300]}")
        print(f"cold_open_s={TIMINGS['cold_open_s']}")

        # --- session
        t0 = time.monotonic()
        status, created = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"browserName": "rapidon",
                            "rapidon:options": {"captureNetwork": True}}}},
            timeout=120)
        TIMINGS["session_create_s"] = round(time.monotonic() - t0, 3)
        if not check("session create", status == 200, created):
            return 1
        session = created["value"]["sessionId"]
        print(f"session={session} "
              f"session_create_s={TIMINGS['session_create_s']}")

        def wd(method, path, body=None, timeout=120):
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
                          {"text": "rapidon-android"})
        check("send_keys #text-input", status == 200, body)
        status, body = wd("GET", f"/element/{field}/property/value")
        check("input value == 'rapidon-android'",
              status == 200 and body.get("value") == "rapidon-android",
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
                rc = driver_proc.wait(timeout=30)
                print(f"driver SIGTERM exit rc={rc}")
            except subprocess.TimeoutExpired:
                driver_proc.kill()
                print("driver did not exit on SIGTERM; killed")
        if ts_proc.poll() is None:
            ts_proc.terminate()
            try:
                ts_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                ts_proc.kill()

    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(json.dumps({"mode": mode, "passed": passed,
                      "total": len(RESULTS), "timings_s": TIMINGS},
                     indent=2))
    print(f"RESULT {passed}/{len(RESULTS)} "
          f"({'ANDROID/qemu' if mode == 'android' else 'LINUX - not Android'})")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
