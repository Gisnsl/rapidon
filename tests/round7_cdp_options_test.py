#!/usr/bin/env python3
"""Round 7 tasks 6+7: Selenium CDP caps/endpoint + chromeOptions honesty.

6. ``se:cdp`` + ``se:cdpVersion`` in session capabilities and
   ``POST /session/{id}/goog/cdp/execute`` (the wire form of
   Selenium's ``driver.execute_cdp_cmd``) routed to the *same*
   session/page as WebDriver. Unknown CDP command -> explicit
   error carrying CDP code -32601.
   Selenium 4.55 ships DevTools bindings v157/v158/v159 (+latest);
   ``import_devtools`` falls back to v159 for unknown majors, so
   the advertised major must be one of those three for the
   binding selection to be exact, not a fallback accident. When
   selenium is importable this test also verifies
   ``import_devtools(major)`` loads ``...devtools.v<major>`` and,
   end to end, ``webdriver.Remote.execute_cdp_cmd``.

7. ``goog:chromeOptions`` ``extensions``/``prefs`` are never
   silently ignored: a non-empty ``extensions`` (and any other
   unhonoured option) is named in
   ``rapidon:ignoredChromeOptions``; ``prefs``
   ``download.default_directory`` is honoured for real (a real
   download lands in that directory); unhonoured prefs keys are
   named as ``prefs.<key>``. Empty ``extensions: []`` (what stock
   Selenium ChromeOptions always sends) is not noise-listed.

    cargo build --profile release-dist -p rapidon-webdriver
    python3 tests/round7_cdp_options_test.py \
        [path-to-rapidon-driver]

Self-contained fixture server. PASS/FAIL per check, non-zero
exit on any failure.
"""
import base64
import json
import os
import resource
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from round5_h_driver_test import Http, Ws, free_port  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []
# DevTools binding majors shipped in selenium 4.55
# (selenium/webdriver/common/devtools/: v157, v158, v159, latest).
SELENIUM_455_DEVTOOLS = {"157", "158", "159"}


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


PAGE = """<!doctype html><title>round7</title>
<h1 id="h">round7 cdp/options</h1>
<a id="download-link" href="/download/small.txt"
   download="small.txt">dl</a>
"""


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/download/small.txt":
            body = b"hello download\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header(
                "Content-Disposition",
                'attachment; filename="small.txt"')
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        body = PAGE.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release-dist" / "rapidon-driver")
    fixture_port = free_port()
    driver_port = free_port()
    server = ThreadingHTTPServer(("127.0.0.1", fixture_port), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{fixture_port}"
    env = dict(os.environ)
    env.pop("DISPLAY", None)

    def unlimited_address_space():
        # ulimit -v unlimited: V8 needs a large address space.
        resource.setrlimit(resource.RLIMIT_AS,
                           (resource.RLIM_INFINITY,
                            resource.RLIM_INFINITY))

    proc = subprocess.Popen(
        [driver, "--port", str(driver_port),
         "--allow-private-network"],
        env=env, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        preexec_fn=unlimited_address_space)
    http = Http(f"http://127.0.0.1:{driver_port}")
    sessions = []

    def new_session(always_match):
        status, created = http("POST", "/session", {"capabilities": {
            "alwaysMatch": always_match}})
        if status == 200:
            sessions.append(created["value"]["sessionId"])
        return status, created

    try:
        for _ in range(100):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)

        # ---------- task 6: caps + goog/cdp/execute ----------
        status, created = new_session({"browserName": "chrome"})
        if not check("session created (chrome alias)", status == 200,
                     str(created)):
            return finish()
        session = created["value"]["sessionId"]
        caps = created["value"]["capabilities"]
        print("capabilities se:cdp:", caps.get("se:cdp"))
        print("capabilities se:cdpVersion:",
              caps.get("se:cdpVersion"))
        check("se:cdp advertised", bool(caps.get("se:cdp")),
              str(caps))
        check("se:cdp == rapidon:cdpUrl (same session CDP)",
              caps.get("se:cdp") == caps.get("rapidon:cdpUrl")
              and caps.get("se:cdp", "").endswith(
                  f"/session/{session}/cdp"),
              f"se:cdp={caps.get('se:cdp')} "
              f"rapidon:cdpUrl={caps.get('rapidon:cdpUrl')}")
        cdp_version = caps.get("se:cdpVersion")
        major = (str(cdp_version).split(".")[0]
                 if cdp_version else "")
        check("se:cdpVersion advertised with selenium-4.55 "
              "devtools major (157/158/159)",
              major in SELENIUM_455_DEVTOOLS,
              f"se:cdpVersion={cdp_version!r}")
        check("se:cdp only with se:cdpVersion (never alone)",
              not caps.get("se:cdp") or bool(cdp_version),
              str(caps))

        status, version = http("GET", "/json/version")
        # /json/version is unwrapped (Chrome discovery shape).
        declared = (version.get("se:cdpVersion")
                    or version.get("value", {}).get("se:cdpVersion"))
        check("/json/version declares same se:cdpVersion",
              status == 200 and declared is not None
              and declared == cdp_version,
              f"status={status} /json/version={version}")

        def wd(method, path, body=None, sid=None):
            return http(method,
                        f"/session/{sid or session}{path}", body)

        def cdp_execute(cmd, params=None, sid=None):
            return wd("POST", "/goog/cdp/execute",
                      {"cmd": cmd, "params": params or {}}, sid=sid)

        status, _ = wd("POST", "/url", {"url": base + "/"})
        check("navigate fixture", status == 200, str(status))

        status, resp = cdp_execute("Page.getLayoutMetrics")
        value = resp.get("value") if isinstance(resp, dict) else None
        check("execute_cdp_cmd Page.getLayoutMetrics -> "
              "non-empty dict",
              status == 200 and isinstance(value, dict)
              and bool(value)
              and ("layoutViewport" in value
                   or "cssLayoutViewport" in value),
              f"status={status} resp={resp}")

        status, resp = cdp_execute(
            "Runtime.evaluate",
            {"expression": "1+1", "returnByValue": True})
        value = resp.get("value") if isinstance(resp, dict) else None
        check("execute_cdp_cmd Runtime.evaluate 1+1 -> 2",
              status == 200
              and isinstance(value, dict)
              and value.get("result", {}).get("value") == 2,
              f"status={status} resp={resp}")

        # Same session/page both directions, not a second browser.
        wd("POST", "/execute/sync",
           {"script": "window.__round7 = 'from-webdriver';",
            "args": []})
        status, resp = cdp_execute(
            "Runtime.evaluate",
            {"expression": "window.__round7",
             "returnByValue": True})
        check("goog/cdp sees WebDriver page state (same session)",
              status == 200
              and resp.get("value", {}).get("result", {}).get(
                  "value") == "from-webdriver",
              f"status={status} resp={resp}")
        cdp_execute("Runtime.evaluate",
                    {"expression": "window.__round7b = 41 + 1;",
                     "returnByValue": True})
        status, resp = wd("POST", "/execute/sync",
                          {"script": "return window.__round7b;",
                           "args": []})
        check("WebDriver sees goog/cdp page state (same session)",
              status == 200 and resp.get("value") == 42,
              f"status={status} resp={resp}")

        # se:cdp WebSocket itself answers (bidi_connection path:
        # Target.getTargets must list the current window handle).
        try:
            ws = Ws(caps["se:cdp"])
            targets = ws.command("Target.getTargets")
            infos = (targets.get("result", {})
                     .get("targetInfos", []))
            status, handle = wd("GET", "/window")
            check("se:cdp WS Target.getTargets lists current "
                  "window handle",
                  any(t.get("targetId") == handle.get("value")
                      for t in infos),
                  f"targets={infos} handle={handle}")
            ws.sock.close()
        except Exception as exc:  # noqa: BLE001 - reported
            check("se:cdp WS Target.getTargets lists current "
                  "window handle", False, repr(exc))

        status, resp = cdp_execute("Bogus.method")
        blob = json.dumps(resp)
        check("unknown CDP command -> explicit error -32601",
              status != 200 and "-32601" in blob
              and "Bogus.method" in blob,
              f"status={status} resp={resp}")

        status, resp = wd("POST", "/goog/cdp/execute",
                          {"params": {}})
        check("goog/cdp/execute without cmd -> invalid argument",
              status == 400
              and resp.get("value", {}).get("error")
              == "invalid argument",
              f"status={status} resp={resp}")

        # Selenium end-to-end when importable (venv); the raw
        # checks above are the same wire protocol and always run.
        try:
            import selenium
            from selenium import webdriver
            from selenium.webdriver.chrome.options import (
                Options as ChromeOptions)
            from selenium.webdriver.common.bidi import cdp as se_cdp
        except Exception as exc:  # noqa: BLE001 - noted, not faked
            print(f"NOTE selenium not importable here ({exc}); "
                  "raw wire checks above cover execute_cdp_cmd")
        else:
            module = se_cdp.import_devtools(major)
            check(f"selenium {selenium.__version__} "
                  f"import_devtools({major}) loads v{major} "
                  "exactly (no fallback)",
                  module.__name__.endswith(f".v{major}"),
                  module.__name__)
            opts = ChromeOptions()
            opts.add_argument("--headless=new")
            remote = webdriver.Remote(
                command_executor=f"http://127.0.0.1:{driver_port}",
                options=opts)
            try:
                check("selenium caps carry se:cdp/se:cdpVersion",
                      bool(remote.capabilities.get("se:cdp"))
                      and remote.capabilities.get(
                          "se:cdpVersion") == cdp_version,
                      str(remote.capabilities))
                remote.get(base + "/")
                try:
                    metrics = remote.execute_cdp_cmd(
                        "Page.getLayoutMetrics", {})
                except Exception as exc:  # noqa: BLE001
                    metrics = {"__error__": str(exc)}
                check("selenium execute_cdp_cmd "
                      "Page.getLayoutMetrics non-empty",
                      isinstance(metrics, dict) and bool(metrics)
                      and "__error__" not in metrics,
                      str(metrics))
                try:
                    evaluated = remote.execute_cdp_cmd(
                        "Runtime.evaluate",
                        {"expression": "1+1",
                         "returnByValue": True})
                except Exception as exc:  # noqa: BLE001
                    evaluated = {"__error__": str(exc)}
                check("selenium execute_cdp_cmd Runtime.evaluate "
                      "-> 2",
                      evaluated.get("result", {}).get("value") == 2,
                      str(evaluated))
                try:
                    remote.execute_cdp_cmd("Bogus.method", {})
                    raised = ""
                except Exception as exc:  # noqa: BLE001
                    raised = str(exc)
                check("selenium unknown CDP command raises "
                      "with -32601",
                      "-32601" in raised, raised or "no exception")
                # The other half of the original evidence:
                # bidi_connection() used to die on the missing
                # se:cdp/debuggerAddress; start_devtools() needs
                # se:cdpVersion for import_devtools.
                try:
                    import trio

                    async def _bidi():
                        async with remote.bidi_connection():
                            return True

                    bidi_ok = trio.run(_bidi)
                except Exception as exc:  # noqa: BLE001
                    bidi_ok = f"{type(exc).__name__}: {exc}"
                check("selenium bidi_connection() opens via "
                      "se:cdp", bidi_ok is True, str(bidi_ok))
                try:
                    devtools, _ws = remote.start_devtools()
                    devtools_name = devtools.__name__
                except Exception as exc:  # noqa: BLE001
                    devtools_name = f"{type(exc).__name__}: {exc}"
                check("selenium start_devtools() loads "
                      f"devtools.v{major}",
                      devtools_name.endswith(f".v{major}"),
                      devtools_name)
            finally:
                remote.quit()

        # ---------- task 7: extensions / prefs honesty ----------
        fake_ext = base64.b64encode(b"not-a-real-crx").decode()
        with tempfile.TemporaryDirectory() as tmp:
            download_dir = os.path.join(tmp, "prefs-downloads")
            status, created = new_session({
                "browserName": "chrome",
                "goog:chromeOptions": {
                    "extensions": [fake_ext],
                    "prefs": {
                        "download.default_directory": download_dir,
                        "download.prompt_for_download": False,
                        "profile.default_content_setting_values."
                        "notifications": 2,
                    },
                    "excludeSwitches": ["enable-automation"],
                },
            })
            if check("session with extensions+prefs created",
                     status == 200, str(created)):
                sid = created["value"]["sessionId"]
                caps = created["value"]["capabilities"]
                ignored = caps.get(
                    "rapidon:ignoredChromeOptions") or []
                print("rapidon:ignoredChromeOptions:", ignored)
                check("extensions named in "
                      "rapidon:ignoredChromeOptions",
                      "extensions" in ignored, str(caps))
                check("unhonoured prefs key named "
                      "(prefs.<key>), not silent",
                      any(name.startswith("prefs.")
                          and "notifications" in name
                          for name in ignored),
                      str(ignored))
                check("other unhonoured chromeOptions key named "
                      "(excludeSwitches)",
                      "excludeSwitches" in ignored, str(ignored))
                check("honoured prefs download dir not listed "
                      "as ignored",
                      "prefs" not in ignored
                      and not any("download.default_directory"
                                  in name for name in ignored),
                      str(ignored))
                echoed = (caps.get("rapidon:options", {})
                          .get("downloadDir"))
                check("prefs download.default_directory echoed "
                      "as effective downloadDir",
                      echoed == download_dir,
                      f"downloadDir={echoed} want={download_dir}")

                # Real download must land in the prefs directory.
                wd("POST", "/url", {"url": base + "/"}, sid=sid)
                status, found = wd(
                    "POST", "/element",
                    {"using": "css selector",
                     "value": "#download-link"}, sid=sid)
                element_id = next(
                    iter(found["value"].values()), None)
                status, _ = wd(
                    "POST", f"/element/{element_id}/click", {},
                    sid=sid)
                downloaded = os.path.join(download_dir, "small.txt")
                for _ in range(50):
                    if os.path.exists(downloaded):
                        break
                    time.sleep(0.1)
                content = ""
                if os.path.exists(downloaded):
                    with open(downloaded) as handle:
                        content = handle.read()
                check("real download lands in prefs "
                      "download.default_directory",
                      content == "hello download\n",
                      f"path={downloaded} content={content!r}")

        # Stock Selenium shape: extensions [] + args only must
        # not produce ignored-options noise.
        status, created = new_session({
            "browserName": "chrome",
            "goog:chromeOptions": {
                "extensions": [], "args": ["--headless=new"]},
        })
        if check("stock ChromeOptions session created",
                 status == 200, str(created)):
            caps = created["value"]["capabilities"]
            check("empty extensions [] not listed as ignored",
                  not caps.get("rapidon:ignoredChromeOptions"),
                  str(caps))

        # Malformed options are explicit errors, never silent.
        status, created = new_session({
            "browserName": "chrome",
            "goog:chromeOptions": {"prefs": {
                "download.default_directory": 123}},
        })
        check("non-string prefs download dir -> session not "
              "created (explicit)",
              status == 500
              and created.get("value", {}).get("error")
              == "session not created",
              f"status={status} resp={created}")
        status, created = new_session({
            "browserName": "chrome",
            "goog:chromeOptions": {"extensions": "not-a-list"},
        })
        check("non-list extensions -> session not created "
              "(explicit)",
              status == 500
              and created.get("value", {}).get("error")
              == "session not created",
              f"status={status} resp={created}")

        return finish()
    finally:
        for sid in sessions:
            try:
                http("DELETE", f"/session/{sid}")
            except Exception:
                pass
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
        server.shutdown()


def finish():
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    for name, ok, detail in RESULTS:
        if not ok:
            print(f"  FAILED: {name}: {detail}")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
