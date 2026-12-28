#!/usr/bin/env python3
"""Round 7 task 10: the driver must not die when the virtual
address space (RLIMIT_AS / `ulimit -v`) is too small for the
V8/Oilpan CagedHeap reservation.

Measured before the fix (release-dist, x86_64 Linux):
  ulimit -v 1500000 -> session creation 200 (lazy JS init), but the
  first JS use in any session SIGTRAPs ("Fatal process out of
  memory: Oilpan: CagedHeap reservation") and kills every session.
  First JS init needs RLIMIT_AS >= 52 GiB (round 11: intermittent
  cage-reservation SIGTRAP deaths measured at 38-48 GiB, none at
  >= 52 GiB); steady VmSize after it is ~18.4 GB, +~0.92 GB per extra
  JS session. catch_unwind cannot contain SIGTRAP/abort.

After the fix:
  - under ulimit -v 1500000 the first (lazy) session is created,
    the second is refused with explicit `session not created`,
    JS-needing commands in the first session return an explicit
    address-space error, non-JS commands keep working, and the
    process stays alive;
  - under a 56 GiB limit the computed cap (5) is enforced and JS
    in the first session really executes;
  - with no limit, two sessions execute JS normally (no regression).

    cargo build --profile release-dist -p rapidon-webdriver
    python3 tests/round7_address_space_test.py [path-to-rapidon-driver]

PASS/FAIL per check, non-zero exit on failure.
"""
import json
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request

DRIVER = sys.argv[1] if len(sys.argv) > 1 else "./target/release-dist/rapidon-driver"

passed = 0
failed = 0


def check(name, cond, detail=""):
    global passed, failed
    if cond:
        passed += 1
        print(f"PASS {name}")
    else:
        failed += 1
        print(f"FAIL {name} {detail}")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Driver:
    def __init__(self, ulimit_v_kb=None):
        self.port = free_port()
        if ulimit_v_kb is None:
            cmd = [DRIVER, "--port", str(self.port), "--allow-private-network"]
        else:
            cmd = [
                "bash", "-c",
                f"ulimit -v {ulimit_v_kb}; exec {DRIVER} "
                f"--port {self.port} --allow-private-network",
            ]
        self.proc = subprocess.Popen(
            cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        deadline = time.time() + 15
        while time.time() < deadline:
            status, _ = self.req("GET", "/status")
            if status == 200:
                return
            if self.proc.poll() is not None:
                break
            time.sleep(0.05)
        raise RuntimeError(f"driver did not start (poll={self.proc.poll()})")

    def req(self, method, path, body=None):
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}{path}",
            method=method,
            data=json.dumps(body).encode() if body is not None else None,
            headers={"Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=20) as resp:
                return resp.status, json.loads(resp.read() or b"{}")
        except urllib.error.HTTPError as e:
            return e.code, json.loads(e.read() or b"{}")
        except Exception as e:  # connection refused / reset == dead driver
            return None, {"conn_error": repr(e)}

    def alive(self):
        return self.proc.poll() is None

    def new_session(self, caps=None):
        return self.req(
            "POST", "/session",
            {"capabilities": {"alwaysMatch": caps or {}}},
        )

    def stop(self):
        if self.alive():
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def err_of(body):
    value = body.get("value") if isinstance(body, dict) else None
    return value if isinstance(value, dict) else {}


def scenario_tiny_limit():
    print("== ulimit -v 1500000 (1.5 GB) ==")
    d = Driver(ulimit_v_kb=1500000)
    try:
        status, body = d.req("GET", "/status")
        check("tiny: status 200", status == 200, f"got {status}")
        space = body.get("value", {}).get("rapidon:addressSpace", {})
        check("tiny: status reports limit+cap",
              space.get("limitBytes") == 1500000 * 1024
              and space.get("sessionCap") == 1,
              f"got {space}")

        status, body = d.new_session()
        sid = err_of(body).get("sessionId")
        check("tiny: first session 200", status == 200 and bool(sid),
              f"got {status} {body}")

        status, body = d.new_session()
        err = err_of(body)
        check("tiny: second session refused, not a crash",
              status == 500 and err.get("error") == "session not created",
              f"got {status} {body}")
        check("tiny: refusal names address space / ulimit",
              "address space" in err.get("message", "")
              and "ulimit" in err.get("message", ""),
              f"got {err.get('message')!r}")
        check("tiny: process alive after refusal", d.alive(),
              f"poll={d.proc.poll()}")

        # First session keeps working for non-JS commands.
        status, body = d.req("GET", f"/session/{sid}/url")
        check("tiny: first session url works",
              status == 200 and body.get("value") == "about:blank",
              f"got {status} {body}")
        status, body = d.req("GET", f"/session/{sid}/title")
        check("tiny: first session title works", status == 200,
              f"got {status} {body}")
        status, body = d.req("GET", f"/session/{sid}/timeouts")
        check("tiny: first session timeouts work", status == 200,
              f"got {status} {body}")

        # JS use must be an explicit error, never SIGTRAP.
        status, body = d.req(
            "POST", f"/session/{sid}/execute/sync",
            {"script": "return 1+1", "args": []})
        err = err_of(body)
        check("tiny: execute returns explicit error",
              status == 500 and "address space" in err.get("message", ""),
              f"got {status} {body}")
        check("tiny: process alive after execute", d.alive(),
              f"poll={d.proc.poll()}")

        status, body = d.req(
            "POST", f"/session/{sid}/url",
            {"url": "data:text/html,<title>x</title>"})
        err = err_of(body)
        check("tiny: navigate returns explicit error",
              status == 500 and "address space" in err.get("message", ""),
              f"got {status} {body}")
        check("tiny: process alive after navigate", d.alive(),
              f"poll={d.proc.poll()}")

        # Eager-JS (locale) session creation is refused up front too,
        # once the lazy session is gone.
        status, _ = d.req("DELETE", f"/session/{sid}")
        check("tiny: delete first session 200", status == 200,
              f"got {status}")
        status, body = d.new_session(
            {"rapidon:options": {"locale": "ar-SA"}})
        err = err_of(body)
        check("tiny: locale session refused explicitly, no crash",
              status == 500
              and err.get("error") == "session not created"
              and "address space" in err.get("message", "")
              and d.alive(),
              f"got {status} {body} poll={d.proc.poll()}")

        # Cap frees up after delete: a fresh lazy session works.
        status, body = d.new_session()
        sid2 = err_of(body).get("sessionId")
        check("tiny: new session after delete 200",
              status == 200 and bool(sid2), f"got {status} {body}")
        if sid2:
            d.req("DELETE", f"/session/{sid2}")
        status, body = d.req("GET", "/status")
        check("tiny: driver still serving at end",
              status == 200 and d.alive(), f"got {status}")
    finally:
        d.stop()


def scenario_mid_limit():
    print("== ulimit -v 58720256 (56 GiB): cap 5, JS really runs ==")
    d = Driver(ulimit_v_kb=56 * 1024 * 1024)
    sids = []
    try:
        status, body = d.req("GET", "/status")
        space = body.get("value", {}).get("rapidon:addressSpace", {})
        check("mid: computed cap is 5", space.get("sessionCap") == 5,
              f"got {space}")
        for i in range(5):
            status, body = d.new_session()
            sid = err_of(body).get("sessionId")
            check(f"mid: session {i + 1}/5 created",
                  status == 200 and bool(sid), f"got {status} {body}")
            if sid:
                sids.append(sid)
        status, body = d.new_session()
        err = err_of(body)
        check("mid: 6th session refused explicitly",
              status == 500 and err.get("error") == "session not created"
              and "address space" in err.get("message", ""),
              f"got {status} {body}")
        check("mid: process alive after refusal", d.alive(),
              f"poll={d.proc.poll()}")
        if sids:
            status, body = d.req(
                "POST", f"/session/{sids[0]}/execute/sync",
                {"script": "return 40+2", "args": []})
            check("mid: first session JS executes (42)",
                  status == 200 and body.get("value") == 42,
                  f"got {status} {body}")
    finally:
        for sid in sids:
            d.req("DELETE", f"/session/{sid}")
        d.stop()


def scenario_unlimited():
    print("== no ulimit: normal multi-session JS (no regression) ==")
    d = Driver()
    sids = []
    try:
        for i, expr in enumerate(["1+1", "2+2"]):
            status, body = d.new_session()
            sid = err_of(body).get("sessionId")
            check(f"unlimited: session {i + 1} created",
                  status == 200 and bool(sid), f"got {status} {body}")
            if not sid:
                continue
            sids.append(sid)
            status, body = d.req(
                "POST", f"/session/{sid}/execute/sync",
                {"script": f"return {expr}", "args": []})
            check(f"unlimited: session {i + 1} JS executes",
                  status == 200 and body.get("value") == (2 if i == 0 else 4),
                  f"got {status} {body}")
    finally:
        for sid in sids:
            d.req("DELETE", f"/session/{sid}")
        d.stop()


if __name__ == "__main__":
    scenario_tiny_limit()
    scenario_mid_limit()
    scenario_unlimited()
    print(f"\n{passed} passed, {failed} failed")
    sys.exit(1 if failed else 0)
