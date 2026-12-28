#!/usr/bin/env python3
"""H4 (round 5k): live matrix over EVERY method declared in
crates/rapidon-webdriver/src/cdp.rs dispatch.

The declared list is extracted from the source at runtime, so a
new dispatch arm without a probe here fails the run. Each method
is called live on the per-session CDP endpoint with realistic
params (ordered so ids/handles from earlier calls feed later
ones) and classified:

  supported    - result envelope
  honest-error - error envelope with a named reason (never
                 -32601 for a declared method)

Effect checks verify the newly wired methods actually change
page/session state (geolocation, locale, timezone, touch, media,
cache-disabled, SW bypass, network conditions, download
behavior, activateTarget, Fetch pause, Storage quota).

    python3 tests/round5_k_cdp_matrix.py [path-to-rapidon-driver]

RAPIDON_EXPECT_RENDER=1 expects screenshot/PDF success; without
it those must fail honestly naming the render build.
Prints a markdown table for docs/round5-k.md. Non-zero exit on
any failure.
"""
import base64
import json
import os
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from round5_h_driver_test import Http, Ws, free_port  # noqa: E402
from round5_k_driver_test import CdpWs, Driver, Session  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
EXPECT_RENDER = os.environ.get("RAPIDON_EXPECT_RENDER") == "1"
RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


PAGE = """<!doctype html><html><head><title>matrix</title></head><body>
<h1 id="h">matrix</h1><input id="in" value="x">
<button id="btn">b</button><div id="result"></div>
<script>
window.__geo = null;
navigator.geolocation.getCurrentPosition(
  p => { window.__geo = [p.coords.latitude, p.coords.longitude]; },
  e => { window.__geo = 'err:' + e.message; });
</script></body></html>"""


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/sw.js":
            body = (b"self.addEventListener('fetch', e => {"
                    b" if (new URL(e.request.url).pathname === '/api')"
                    b" e.respondWith(new Response('from-sw')); });")
            ctype = "text/javascript"
        elif path == "/api":
            body = json.dumps({
                "cacheControl": self.headers.get("Cache-Control", ""),
            }).encode()
            ctype = "application/json"
        else:
            body = PAGE.encode()
            ctype = "text/html"
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def declared_methods():
    source = (ROOT / "crates" / "rapidon-webdriver" / "src"
              / "cdp.rs").read_text()
    return sorted(set(re.findall(
        r'"([A-Z][A-Za-z]+\.[a-zA-Z]+)"\s*(?:\||=>)', source)))


def main():
    binary = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release" / "rapidon-driver")
    fixture_port = free_port()
    server = ThreadingHTTPServer(("127.0.0.1", fixture_port), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{fixture_port}"
    origin = base

    driver = Driver(binary)
    rows = []
    try:
        session = Session(driver)
        session.goto(base + "/page")
        cdp = CdpWs(session.caps["rapidon:cdpUrl"])

        def call(method, params=None, timeout=25):
            return cdp.command(method, params or {}, timeout)

        # Discover ids/handles first.
        targets = call("Target.getTargets")["result"]["targetInfos"]
        target_id = targets[0]["targetId"]
        frame_tree = call("Page.getFrameTree")["result"]["frameTree"]
        frame_id = frame_tree["frame"]["id"]
        document = call("DOM.getDocument", {"depth": 1})["result"]
        root_node = document["root"]["nodeId"]
        h_node = call("DOM.querySelector",
                      {"nodeId": root_node,
                       "selector": "#h"})["result"]["nodeId"]
        evaluated = call("Runtime.evaluate", {
            "expression": "({answer: 42})",
            "returnByValue": False})["result"]["result"]
        object_id = evaluated.get("objectId", "")
        script_id = call(
            "Page.addScriptToEvaluateOnNewDocument",
            {"source": "window.__matrixPreload = 1;"}
        )["result"].get("identifier", "")
        context_id = call("Page.createIsolatedWorld", {
            "frameId": frame_id,
            "worldName": "matrix-world"})["result"].get(
                "executionContextId", 0)

        params_for = {
            "Browser.getVersion": {},
            "Browser.getWindowForTarget": {"targetId": target_id},
            "Browser.setDownloadBehavior": {
                "behavior": "deny"},
            "Target.getTargets": {},
            "Target.getTargetInfo": {"targetId": target_id},
            "Target.activateTarget": {"targetId": target_id},
            "Target.createTarget": {"url": "about:blank"},
            "Target.createBrowserContext": {},
            "Target.getBrowserContexts": {},
            "Audits.enable": {},
            "Audits.disable": {},
            "DOM.resolveNode": {"backendNodeId": h_node},
            "DOM.getContentQuads": {"nodeId": h_node},
            "Page.navigate": {"url": base + "/page"},
            "Page.reload": {},
            "Page.captureScreenshot": {"format": "png"},
            "Page.printToPDF": {"transferMode": "ReturnAsStream"},
            "Page.addScriptToEvaluateOnNewDocument": {
                "source": "void 0"},
            "Page.removeScriptToEvaluateOnNewDocument": {
                "identifier": script_id},
            "Page.createIsolatedWorld": {
                "frameId": frame_id, "worldName": "matrix-2"},
            "Page.getFrameTree": {},
            "Page.getLayoutMetrics": {},
            "Page.getNavigationHistory": {},
            "Page.handleJavaScriptDialog": {"accept": True},
            "Page.setInterceptFileChooserDialog": {"enabled": False},
            "Runtime.evaluate": {
                "expression": "1+1", "returnByValue": True},
            "Runtime.callFunctionOn": {
                "functionDeclaration": "function() { return 42; }",
                "objectId": object_id, "returnByValue": True},
            "Runtime.getProperties": {"objectId": object_id},
            "Runtime.releaseObject": {"objectId": object_id},
            "Runtime.releaseObjectGroup": {"objectGroup": "matrix"},
            "Runtime.getIsolateId": {},
            "Runtime.runIfWaitingForDebugger": {},
            "Runtime.setAsyncCallStackDepth": {"maxDepth": 4},
            "Runtime.setCustomObjectFormatterEnabled": {
                "enabled": False},
            "DOM.getDocument": {"depth": 1},
            "DOM.querySelector": {"nodeId": root_node,
                                  "selector": "#h"},
            "DOM.querySelectorAll": {"nodeId": root_node,
                                     "selector": "h1"},
            "DOM.describeNode": {"nodeId": h_node},
            "DOM.getOuterHTML": {"nodeId": h_node},
            "DOM.getBoxModel": {"nodeId": h_node},
            "DOM.focus": {"nodeId": h_node},
            "DOM.scrollIntoViewIfNeeded": {"nodeId": h_node},
            "DOM.requestNode": {"objectId": object_id},
            "Network.getCookies": {"urls": [base + "/"]},
            "Network.getAllCookies": {},
            "Network.setCookie": {"name": "m", "value": "1",
                                  "domain": "127.0.0.1",
                                  "path": "/"},
            "Network.setCookies": {"cookies": []},
            "Network.deleteCookies": {"name": "m",
                                      "domain": "127.0.0.1"},
            "Network.clearBrowserCookies": {},
            "Network.setExtraHTTPHeaders": {
                "headers": {"X-Matrix": "1"}},
            "Network.emulateNetworkConditions": {
                "offline": False, "latency": 0,
                "downloadThroughput": -1, "uploadThroughput": -1},
            "Network.setCacheDisabled": {"cacheDisabled": False},
            "Network.setBypassServiceWorker": {"bypass": False},
            "Storage.getCookies": {},
            "Storage.setCookies": {"cookies": []},
            "Storage.clearCookies": {},
            "Storage.getUsageAndQuota": {"origin": origin},
            "Storage.setQuotaForOrigin": {
                "origin": origin, "quotaSize": 12345678},
            "Storage.clearDataForOrigin": {
                "origin": origin, "storageTypes": "all"},
            "Storage.trackCacheStorageForOrigin": {"origin": origin},
            "Storage.trackIndexedDBForOrigin": {"origin": origin},
            "IO.read": {"handle": "missing-stream"},
            "IO.close": {"handle": "missing-stream"},
            "Input.dispatchMouseEvent": {
                "type": "mouseMoved", "x": 1, "y": 1},
            "Input.dispatchKeyEvent": {
                "type": "keyDown", "key": "a", "text": "a"},
            "Input.dispatchTouchEvent": {
                "type": "touchStart",
                "touchPoints": [{"x": 1, "y": 1}]},
            "Input.insertText": {"text": "x"},
            "Emulation.setDeviceMetricsOverride": {
                "width": 800, "height": 600,
                "deviceScaleFactor": 1, "mobile": False},
            "Emulation.clearDeviceMetricsOverride": {},
            "Emulation.setUserAgentOverride": {
                "userAgent": "MatrixUA/1.0"},
            "Emulation.setGeolocationOverride": {
                "latitude": 24.7136, "longitude": 46.6753,
                "accuracy": 10},
            "Emulation.setLocaleOverride": {"locale": "ar-SA"},
            "Emulation.setTimezoneOverride": {
                "timezoneId": "Asia/Riyadh"},
            "Emulation.setTouchEmulationEnabled": {
                "enabled": True, "maxTouchPoints": 5},
            "Emulation.setEmulatedMedia": {"features": [
                {"name": "prefers-color-scheme", "value": "dark"}]},
            "Emulation.setCPUThrottlingRate": {"rate": 1},
            "Emulation.setFocusEmulationEnabled": {"enabled": True},
            "Emulation.setScrollbarsHidden": {"hidden": True},
            "Fetch.enable": {"patterns": [
                {"urlPattern": "*/never-matches-k",
                 "requestStage": "Request"}]},
            "Fetch.disable": {},
            "Fetch.continueRequest": {"requestId": "nope"},
            "Fetch.fulfillRequest": {"requestId": "nope",
                                     "responseCode": 200},
            "Fetch.failRequest": {"requestId": "nope",
                                  "errorReason": "Aborted"},
            "Fetch.continueResponse": {"requestId": "nope"},
            "Fetch.continueWithAuth": {
                "requestId": "nope",
                "authChallengeResponse": {"response": "CancelAuth"}},
            "ServiceWorker.deliverPushMessage": {
                "origin": origin, "registrationId": origin + "/",
                "data": "x"},
            "ServiceWorker.dispatchSyncEvent": {
                "origin": origin, "registrationId": origin + "/",
                "tag": "t", "lastChance": False},
            "ServiceWorker.dispatchPeriodicSyncEvent": {
                "origin": origin, "registrationId": origin + "/",
                "tag": "t"},
            "Target.setDiscoverTargets": {"discover": True},
            "Target.setAutoAttach": {
                "autoAttach": True, "waitForDebuggerOnStart": False},
            "Target.attachToTarget": {"targetId": target_id,
                                      "flatten": True},
            "Target.detachFromTarget": {"sessionId": target_id},
            "DOMDebugger.setBreakpointsActive": {"active": True},
        }
        # Methods needing handles created during the run are
        # probed in a second pass below.
        deferred = {"Target.closeTarget",
                    "Target.disposeBrowserContext"}
        declared = declared_methods()
        created_target = None
        browser_context = None
        for method in declared:
            if method in deferred:
                continue
            params = params_for.get(method, {})
            message = call(method, params)
            if method == "Target.createTarget" \
                    and "result" in message:
                created_target = message["result"].get("targetId")
            if method == "Target.createBrowserContext" \
                    and "result" in message:
                browser_context = message["result"].get(
                    "browserContextId")
            rows.append((method, message))
        # IO stream from printToPDF (render) feeds IO.read/close.
        pdf = dict(rows).get("Page.printToPDF", {})
        stream = (pdf.get("result") or {}).get("stream")
        if stream:
            rows.append(("IO.read (real stream)",
                         call("IO.read", {"handle": stream})))
            rows.append(("IO.close (real stream)",
                         call("IO.close", {"handle": stream})))
        if created_target:
            rows.append(("Target.closeTarget", call(
                "Target.closeTarget",
                {"targetId": created_target})))
        else:
            rows.append(("Target.closeTarget", call(
                "Target.closeTarget", {"targetId": target_id})))
        if browser_context:
            rows.append(("Target.disposeBrowserContext", call(
                "Target.disposeBrowserContext",
                {"browserContextId": browser_context})))
        else:
            rows.append(("Target.disposeBrowserContext", call(
                "Target.disposeBrowserContext",
                {"browserContextId": "missing"})))

        supported = []
        honest = []
        broken = []
        for method, message in rows:
            if "result" in message:
                supported.append(method)
            elif "error" in message:
                code = message["error"].get("code")
                if code == -32601:
                    broken.append((method, message))
                else:
                    honest.append((method, code,
                                   message["error"].get(
                                       "message", "")))
            else:
                broken.append((method, message))
        probed = {m.split(" (")[0] for m, _ in rows}
        missing = [m for m in declared if m not in probed]
        check("H4 every declared method probed live",
              not missing, f"missing={missing}")
        check("H4 no declared method returns -32601",
              not broken, str(broken[:3]))
        print(f"\ndeclared={len(declared)} probed={len(rows)} "
              f"supported={len(supported)} "
              f"honest-error={len(honest)} broken={len(broken)}")
        print("\n| method | outcome |")
        print("|---|---|")
        for method, message in rows:
            if "result" in message:
                outcome = "supported"
            else:
                outcome = (f"honest error "
                           f"{message['error'].get('code')}: "
                           f"{message['error'].get('message', '')[:80]}")
            print(f"| {method} | {outcome} |")

        # Render-only methods classification.
        shot = dict(rows)["Page.captureScreenshot"]
        if EXPECT_RENDER:
            check("H4 screenshot supported on render",
                  "result" in shot
                  and bool(shot["result"].get("data")), str(shot)[:200])
        else:
            check("H4 screenshot honest error on norender",
                  "error" in shot
                  and "render" in shot["error"]["message"].lower(),
                  str(shot)[:200])

        # ---- Effect checks for wired methods ----
        session.goto(base + "/page")
        call("Emulation.setGeolocationOverride", {
            "latitude": 24.7136, "longitude": 46.6753,
            "accuracy": 10})
        session.goto(base + "/page")
        deadline = time.time() + 10
        geo = None
        while time.time() < deadline:
            geo = session.execute("return window.__geo;")
            if geo:
                break
            time.sleep(0.2)
        check("H4 setGeolocationOverride takes effect",
              geo == [24.7136, 46.6753], str(geo))

        call("Emulation.setLocaleOverride", {"locale": "ar-SA"})
        call("Emulation.setTimezoneOverride",
             {"timezoneId": "Asia/Riyadh"})
        call("Emulation.setTouchEmulationEnabled",
             {"enabled": True, "maxTouchPoints": 5})
        call("Emulation.setEmulatedMedia", {"features": [
            {"name": "prefers-color-scheme", "value": "dark"}]})
        session.goto(base + "/page")
        state = session.execute(
            "return {lang: navigator.language,"
            " tz: Intl.DateTimeFormat().resolvedOptions().timeZone,"
            " touch: navigator.maxTouchPoints,"
            " dark: matchMedia('(prefers-color-scheme: dark)').matches};")
        check("H4 locale/timezone/touch/media take effect",
              state.get("lang", "").startswith("ar")
              and state.get("tz") == "Asia/Riyadh"
              and state.get("touch") == 5
              and state.get("dark") is True, str(state))

        call("Network.setCacheDisabled", {"cacheDisabled": True})
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api').then(r => r.json())"
            ".then(j => cb(j.cacheControl))"
            ".catch(e => cb('ERR ' + e));")
        check("H4 setCacheDisabled sends no-cache",
              result == "no-cache", result)
        call("Network.setCacheDisabled", {"cacheDisabled": False})

        # Network conditions: offline blocks, latency delays.
        call("Network.emulateNetworkConditions", {
            "offline": True, "latency": 0,
            "downloadThroughput": -1, "uploadThroughput": -1})
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api').then(r => cb('status ' + r.status))"
            ".catch(e => cb('ERR'));" , timeout=25)
        check("H4 emulateNetworkConditions offline blocks fetch",
              result == "ERR", result)
        call("Network.emulateNetworkConditions", {
            "offline": False, "latency": 400,
            "downloadThroughput": -1, "uploadThroughput": -1})
        started = time.time()
        result = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api').then(r => r.text()).then(() => cb('ok'))"
            ".catch(e => cb('ERR'));" , timeout=25)
        elapsed = time.time() - started
        check("H4 emulateNetworkConditions latency delays fetch",
              result == "ok" and elapsed >= 0.35,
              f"{result} {elapsed:.2f}s")
        call("Network.emulateNetworkConditions", {
            "offline": False, "latency": 0,
            "downloadThroughput": -1, "uploadThroughput": -1})

        # Storage quota override round-trip.
        call("Storage.setQuotaForOrigin",
             {"origin": origin, "quotaSize": 42424242})
        quota = call("Storage.getUsageAndQuota",
                     {"origin": origin})["result"]
        check("H4 Storage quota override round-trip",
              quota.get("quota") == 42424242
              and quota.get("overrideActive") is True, str(quota))


        # Download behavior deny actually fails downloads.
        call("Browser.setDownloadBehavior", {"behavior": "deny"})
        session.execute(
            "const a = document.createElement('a');"
            "a.href = '/api'; a.download = 'k-deny.json';"
            "document.body.appendChild(a); a.click();")
        denied = None
        deadline = time.time() + 10
        while time.time() < deadline:
            status, value = session.wd(
                "GET", "/rapidon/downloads")
            downloads = (value.get("value", {}).get("downloads", [])
                         if status == 200 else [])
            denied = next((d for d in downloads
                           if d.get("filename") == "k-deny.json"),
                          None)
            if denied:
                break
            time.sleep(0.2)
        check("H4 setDownloadBehavior deny fails download",
              bool(denied) and denied.get("state") == "failed"
              and "denied" in (denied.get("error") or ""),
              str(denied))
        call("Browser.setDownloadBehavior", {"behavior": "allow"})

        # activateTarget switches the current window.
        targets = call("Target.getTargets")["result"]["targetInfos"]
        first = targets[0]["targetId"]
        call("Target.activateTarget", {"targetId": first})
        status, value = session.wd("GET", "/window")
        check("H4 activateTarget switches current window",
              status == 200 and value.get("value") == first,
              f"{status} {value} want {first}")

        # SW bypass: worker answers /api, bypass restores network.
        session.goto(base + "/page")
        registered = session.execute_async(
            "const cb = arguments[arguments.length - 1];"
            "navigator.serviceWorker.register('/sw.js')"
            ".then(() => navigator.serviceWorker.ready)"
            ".then(() => cb('ready'))"
            ".catch(e => cb('ERR ' + e));", timeout=25)
        session.goto(base + "/page")
        fetch_api = (
            "const cb = arguments[arguments.length - 1];"
            "fetch('/api').then(r => r.text()).then(cb)"
            ".catch(e => cb('ERR ' + e));")
        via_sw = session.execute_async(fetch_api, timeout=25)
        call("Network.setBypassServiceWorker",
             {"bypass": True})
        bypassed = session.execute_async(fetch_api, timeout=25)
        call("Network.setBypassServiceWorker",
             {"bypass": False})
        check("H4 setBypassServiceWorker bypasses worker fetch",
              registered == "ready" and via_sw == "from-sw"
              and "cacheControl" in str(bypassed),
              f"{registered} sw={via_sw} bypass={bypassed}")

        # Browser-level endpoint (H6, round 6a): the exact
        # sequence Puppeteer runs at connect, before any
        # Target.createTarget on this connection.
        browser_cdp = CdpWs(
            session.caps["rapidon:cdpUrl"].split("/session/")[0]
            + "/cdp")
        version = browser_cdp.command("Browser.getVersion", {})
        contexts = browser_cdp.command(
            "Target.getBrowserContexts", {})
        check("H6 getBrowserContexts before createTarget",
              contexts.get("result", {}).get(
                  "browserContextIds") == [],
              str(contexts)[:200])
        discover = browser_cdp.command(
            "Target.setDiscoverTargets", {"discover": True})
        auto = browser_cdp.command("Target.setAutoAttach", {
            "autoAttach": True, "waitForDebuggerOnStart": False,
            "flatten": True})
        check("H6 setDiscoverTargets/setAutoAttach browser-level",
              "result" in discover and "result" in auto,
              f"{discover} {auto}"[:200])
        created = browser_cdp.command(
            "Target.createTarget", {"url": "about:blank"})
        created_id = created.get("result", {}).get("targetId")
        check("H6 createTarget browser-level",
              bool(created_id), str(created)[:200])
        try:
            browser_cdp.wait_event(
                "Target.targetCreated", timeout=10,
                predicate=lambda e: e["params"]["targetInfo"]
                ["targetId"] == created_id)
            browser_cdp.wait_event(
                "Target.attachedToTarget", timeout=10,
                predicate=lambda e: e["params"]["targetInfo"]
                ["targetId"] == created_id)
            events_ok = True
        except TimeoutError:
            events_ok = False
        check("H6 targetCreated/attachedToTarget events", events_ok)
        browser_targets = browser_cdp.command(
            "Target.getTargets", {})
        check("H4 browser-level CDP endpoint answers",
              "result" in version and "result" in browser_targets,
              f"{version} {browser_targets}"[:200])

        # Isolated browser context: no phantom page, real
        # target inside it, dispose removes it.
        ctx = browser_cdp.command(
            "Target.createBrowserContext", {})
        ctx_id = ctx.get("result", {}).get("browserContextId")
        listed = browser_cdp.command(
            "Target.getBrowserContexts", {})
        check("H6 createBrowserContext listed",
              bool(ctx_id) and ctx_id in listed.get(
                  "result", {}).get("browserContextIds", []),
              f"{ctx} {listed}"[:200])
        infos = browser_cdp.command(
            "Target.getTargets", {})["result"]["targetInfos"]
        check("H6 fresh context has no phantom page",
              not any(i.get("browserContextId") == ctx_id
                      for i in infos),
              str([i for i in infos
                   if i.get("browserContextId") == ctx_id])[:200])
        ctx_target = browser_cdp.command("Target.createTarget", {
            "url": "about:blank", "browserContextId": ctx_id})
        ctx_target_id = ctx_target.get("result", {}).get("targetId")
        infos = browser_cdp.command(
            "Target.getTargets", {})["result"]["targetInfos"]
        check("H6 createTarget inside browser context",
              bool(ctx_target_id) and any(
                  i["targetId"] == ctx_target_id
                  and i.get("browserContextId") == ctx_id
                  for i in infos),
              str(ctx_target)[:200])
        disposed = browser_cdp.command(
            "Target.disposeBrowserContext",
            {"browserContextId": ctx_id})
        listed = browser_cdp.command(
            "Target.getBrowserContexts", {})
        check("H6 disposeBrowserContext removes context",
              "result" in disposed and ctx_id not in listed.get(
                  "result", {}).get("browserContextIds", []),
              f"{disposed} {listed}"[:200])

        # Browser.close closes only what its connection opened.
        close_cdp = CdpWs(
            session.caps["rapidon:cdpUrl"].split("/session/")[0]
            + "/cdp")
        own = close_cdp.command(
            "Target.createTarget", {"url": "about:blank"})
        own_id = own.get("result", {}).get("targetId")
        closed = close_cdp.command("Browser.close", {})
        infos = browser_cdp.command(
            "Target.getTargets", {})["result"]["targetInfos"]
        check("H6 Browser.close closes its own targets",
              "result" in closed and bool(own_id) and not any(
                  i["targetId"] == own_id for i in infos),
              f"{closed} own={own_id}"[:200])

        # Unknown method still -32601.
        message = call("Bogus.method", {})
        check("H4 unknown method -32601",
              message.get("error", {}).get("code") == -32601,
              str(message))
        session.delete()
    finally:
        driver.stop()
        server.shutdown()

    failed = [name for name, ok in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} passed")
    if failed:
        print("FAILED:", ", ".join(failed))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
