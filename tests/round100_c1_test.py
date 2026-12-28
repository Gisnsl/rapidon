#!/usr/bin/env python3
"""Round 100% worker C1/D1/B4 checks (BiDi unsupported list,
FedCM, WPT SyntaxError cluster). One check per item:

  B4: script.evaluate statements/throw/const completion value,
      callFunction invalid declaration as exception result
  C1: captureScreenshot image/jpeg + quality + unknown-format
      PNG fallback, storage partitions (context / storageKey
      userContext / sourceOrigin), emulation screen / user-agent
      (layered) / client-hints / geolocation error, permissions
      origin + userContext, screencast jpeg frames + AVI path
  D1: FedCM stays explicit unsupported; credentials.get identity
      rejects NotSupportedError instead of resolving null

    cargo build --profile release-dist -p rapidon-webdriver
    ulimit -v unlimited
    python3 tests/round100_c1_test.py ./target/release-dist/rapidon-driver

Screenshot/screencast checks need a render build.
"""
import base64
import json
import os
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tests"))
from round5_b_driver_test import Http, Ws, free_port  # noqa: E402

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name}"
          f"{'' if condition else ' ' + str(detail)[:300]}")
    return bool(condition)


PAGE = """<!doctype html><html><head><title>c1</title></head>
<body style="background:#336699"><h1>Round100</h1>
<div style="height:900px"></div></body></html>"""


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/hdr":
            body = json.dumps({"headers": {
                k.lower(): v for k, v in self.headers.items()}})
            ctype = "application/json"
        else:
            body, ctype = PAGE, "text/html"
        data = body.encode()
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else \
        "./target/release-dist/rapidon-driver"
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    base = f"http://127.0.0.1:{port}"
    origin = base
    import threading
    threading.Thread(target=server.serve_forever, daemon=True).start()
    driver_port = free_port()
    env = dict(os.environ)
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    proc = subprocess.Popen(
        [driver, "--port", str(driver_port),
         "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    try:
        http = Http(f"http://127.0.0.1:{driver_port}")
        for _ in range(100):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.1)
        status, body = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"webSocketUrl": True}}})
        sid = body["value"]["sessionId"]
        ws = Ws(body["value"]["capabilities"]["webSocketUrl"])

        def cmd(method, params=None, timeout=25):
            return ws.command(method, params or {}, timeout)

        def ok(method, params=None, timeout=25):
            msg = cmd(method, params, timeout)
            assert msg.get("type") == "success", (method, msg)
            return msg["result"]

        ctx = ok("browsingContext.getTree")["contexts"][0]["context"]
        ok("session.subscribe", {"events": [
            "browsingContext.screencastFrame"]})
        ok("browsingContext.navigate",
           {"context": ctx, "url": base + "/page", "wait": "complete"})

        def evaluate(expression, context=None, await_promise=False):
            return ok("script.evaluate", {
                "expression": expression,
                "target": {"context": context or ctx},
                "awaitPromise": await_promise})

        def value(expression, context=None, await_promise=False):
            result = evaluate(expression, context, await_promise)
            assert result["type"] == "success", result
            return result["result"].get("value")

        def plain(expression, context=None):
            # BiDi serializes array items as remote values.
            items = value(expression, context)
            return [item.get("value") if isinstance(item, dict)
                    else item for item in items]

        # ---- B4: evaluate is a script, not a parenthesised value
        check("B4 evaluate const + completion value",
              value("const controller = 41; controller + 1") == 42)
        check("B4 evaluate statements with semicolons",
              value("window.__x = 3; window.__x * 2;") == 6)
        check("B4 evaluate block",
              value("{ const data = [1, 2]; data.length }") == 2)
        result = evaluate("throw {code: 7}")
        check("B4 evaluate throw is exception result",
              result["type"] == "exception", result)
        result = evaluate("))) invalid (((")
        check("B4 evaluate syntax error is exception result",
              result["type"] == "exception"
              and result["exceptionDetails"]["exception"]["type"]
              == "error", result)
        check("B4 evaluate awaitPromise statements",
              value("const p = Promise.resolve(5); p",
                    await_promise=True) == 5)
        msg = cmd("script.callFunction", {
            "functionDeclaration": "function( { broken",
            "target": {"context": ctx}, "awaitPromise": False})
        check("B4 callFunction invalid declaration is exception",
              msg.get("type") == "success"
              and msg["result"]["type"] == "exception", msg)

        # ---- C1: screenshot formats
        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx, "format": {"type": "image/jpeg"}})["data"]
        check("C1 screenshot jpeg signature",
              base64.b64decode(shot)[:3] == b"\xff\xd8\xff")
        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx, "format": {"type": "IMAGE/JPEG"}})["data"]
        check("C1 screenshot jpeg case-insensitive",
              base64.b64decode(shot)[:3] == b"\xff\xd8\xff")
        shot = ok("browsingContext.captureScreenshot", {
            "context": ctx, "format": {"type": "image/invalid"}})["data"]
        check("C1 screenshot unknown format falls back to png",
              base64.b64decode(shot)[:8] == b"\x89PNG\r\n\x1a\n")
        low = ok("browsingContext.captureScreenshot", {
            "context": ctx,
            "format": {"type": "image/jpeg", "quality": 0.1}})["data"]
        high = ok("browsingContext.captureScreenshot", {
            "context": ctx,
            "format": {"type": "image/jpeg", "quality": 1}})["data"]
        check("C1 screenshot jpeg quality changes size",
              len(base64.b64decode(high)) > len(base64.b64decode(low)),
              (len(low), len(high)))

        # ---- C1: storage partitions
        ok("storage.setCookie", {"cookie": {
            "name": "c1a", "value": {"type": "string", "value": "1"},
            "domain": "127.0.0.1", "path": "/", "secure": False,
            "httpOnly": False, "sameSite": "lax"}})
        result = ok("storage.getCookies", {})
        names = [c["name"] for c in result["cookies"]]
        check("C1 getCookies default partitionKey",
              "c1a" in names
              and result["partitionKey"] == {"userContext": "default"},
              result)
        result = ok("storage.getCookies", {"partition": {
            "type": "context", "context": ctx}})
        check("C1 getCookies context partition",
              "c1a" in [c["name"] for c in result["cookies"]]
              and result["partitionKey"] == {"userContext": "default"},
              result)
        user_context = ok("browser.createUserContext", {})["userContext"]
        ctx2 = ok("browsingContext.create", {
            "type": "tab", "userContext": user_context})["context"]
        result = ok("storage.getCookies", {"partition": {
            "type": "context", "context": ctx2}})
        check("C1 getCookies other user context is isolated",
              "c1a" not in [c["name"] for c in result["cookies"]]
              and result["partitionKey"]
              == {"userContext": user_context}, result)
        ok("storage.setCookie", {
            "cookie": {
                "name": "c1b",
                "value": {"type": "string", "value": "2"},
                "domain": "127.0.0.1", "path": "/", "secure": False,
                "httpOnly": False, "sameSite": "lax"},
            "partition": {"type": "storageKey",
                          "userContext": user_context}})
        result = ok("storage.getCookies", {"partition": {
            "type": "storageKey", "userContext": user_context}})
        check("C1 set/getCookies storageKey userContext",
              "c1b" in [c["name"] for c in result["cookies"]], result)
        result = ok("storage.getCookies", {"partition": {
            "type": "storageKey", "sourceOrigin": origin}})
        check("C1 getCookies sourceOrigin partitionKey",
              result["partitionKey"] == {"sourceOrigin": origin}
              and "c1a" in [c["name"] for c in result["cookies"]],
              result)
        result = ok("storage.getCookies", {"partition": {
            "type": "storageKey",
            "sourceOrigin": "https://other.example"}})
        check("C1 getCookies foreign sourceOrigin empty",
              result["cookies"] == [], result)
        ok("storage.deleteCookies", {"partition": {
            "type": "storageKey", "userContext": user_context}})
        result = ok("storage.getCookies", {"partition": {
            "type": "storageKey", "userContext": user_context}})
        check("C1 deleteCookies partition clears that jar only",
              result["cookies"] == [], result)
        result = ok("storage.getCookies", {})
        check("C1 default jar survives partition delete",
              "c1a" in [c["name"] for c in result["cookies"]], result)

        # ---- C1: screen settings override (per context)
        default_screen = plain("[screen.width, screen.height]")
        ok("emulation.setScreenSettingsOverride", {
            "contexts": [ctx], "screenArea": {"width": 100,
                                              "height": 100}})
        check("C1 screen override applies",
              plain("[screen.width, screen.height, "
                    "screen.availWidth, screen.availHeight]")
              == [100, 100, 100, 100])
        check("C1 screen override is per-context",
              plain("[screen.width, screen.height]", context=ctx2)
              != [100, 100],
              plain("[screen.width, screen.height]", context=ctx2))
        ok("emulation.setScreenSettingsOverride", {
            "contexts": [ctx], "screenArea": None})
        check("C1 screen override resets",
              plain("[screen.width, screen.height]") == default_screen)

        # ---- C1: user-agent override (layered)
        default_ua = value("navigator.userAgent")
        ok("emulation.setUserAgentOverride", {
            "contexts": [ctx], "userAgent": "C1-UA/1.0"})
        check("C1 UA override navigator",
              value("navigator.userAgent") == "C1-UA/1.0")
        check("C1 UA override per-context",
              value("navigator.userAgent", context=ctx2) == default_ua)
        ok("browsingContext.navigate", {
            "context": ctx, "url": base + "/hdr", "wait": "complete"})
        headers = json.loads(value("document.body.textContent"))["headers"]
        check("C1 UA override wire header",
              headers.get("user-agent") == "C1-UA/1.0", headers)
        ok("emulation.setUserAgentOverride",
           {"userAgent": "C1-GLOBAL/2.0"})
        check("C1 UA context layer wins over global",
              value("navigator.userAgent") == "C1-UA/1.0")
        ok("emulation.setUserAgentOverride", {
            "contexts": [ctx], "userAgent": None})
        check("C1 UA reset falls back to global",
              value("navigator.userAgent") == "C1-GLOBAL/2.0")
        ok("emulation.setUserAgentOverride", {"userAgent": None})
        check("C1 UA global reset restores default",
              value("navigator.userAgent") == default_ua,
              (value("navigator.userAgent"), default_ua))
        ok("browsingContext.navigate", {
            "context": ctx, "url": base + "/page", "wait": "complete"})

        # ---- C1: client hints override
        hints = {
            "brands": [{"brand": "Brand", "version": "1.0"}],
            "fullVersionList": [{"brand": "Brand",
                                 "version": "1.0.0.0"}],
            "mobile": True, "model": "Model", "platform": "Platform",
            "platformVersion": "1.0.0", "architecture": "Arch",
            "bitness": "64", "wow64": False}
        ok("userAgentClientHints.setClientHintsOverride",
           {"clientHints": hints})
        got = value(
            "(async () => { const h = await navigator.userAgentData"
            ".getHighEntropyValues(['architecture','bitness','model',"
            "'platformVersion','fullVersionList','wow64']); "
            "return JSON.stringify({brands:"
            "navigator.userAgentData.brands, mobile:"
            "navigator.userAgentData.mobile, platform:"
            "navigator.userAgentData.platform, ...h}); })()",
            await_promise=True)
        check("C1 client hints navigator.userAgentData",
              json.loads(got) == hints, got)
        ok("browsingContext.navigate", {
            "context": ctx, "url": base + "/hdr", "wait": "complete"})
        headers = json.loads(value("document.body.textContent"))["headers"]
        check("C1 client hints wire headers",
              headers.get("sec-ch-ua") == '"Brand";v="1.0"'
              and headers.get("sec-ch-ua-mobile") == "?1"
              and headers.get("sec-ch-ua-platform") == '"Platform"',
              headers)
        ok("userAgentClientHints.setClientHintsOverride",
           {"clientHints": None})
        check("C1 client hints reset",
              value("navigator.userAgentData.platform") != "Platform")
        ok("browsingContext.navigate", {
            "context": ctx, "url": base + "/page", "wait": "complete"})

        # ---- C1: geolocation error override
        ok("permissions.setPermission", {
            "descriptor": {"name": "geolocation"}, "state": "granted",
            "origin": origin})
        ok("emulation.setGeolocationOverride", {
            "contexts": [ctx],
            "error": {"type": "positionUnavailable"}})
        code = value(
            "new Promise(r => navigator.geolocation"
            ".getCurrentPosition(() => r(0), e => r(e.code)))",
            await_promise=True)
        check("C1 geolocation error code 2", code == 2, code)
        ok("emulation.setGeolocationOverride", {
            "contexts": [ctx], "coordinates": {
                "latitude": 10, "longitude": 20, "accuracy": 5}})
        lat = value(
            "new Promise(r => navigator.geolocation"
            ".getCurrentPosition(p => r(p.coords.latitude),"
            " e => r(-e.code)))",
            await_promise=True)
        check("C1 geolocation coordinates clear error", lat == 10, lat)

        # ---- C1: permissions origin + userContext
        ok("permissions.setPermission", {
            "descriptor": {"name": "camera"}, "state": "denied",
            "origin": origin})
        state = value(
            "navigator.permissions.query({name:'camera'})"
            ".then(s => s.state)", await_promise=True)
        check("C1 permission by origin", state == "denied", state)
        ok("permissions.setPermission", {
            "descriptor": {"name": "camera"}, "state": "granted",
            "origin": "https://other.example"})
        state = value(
            "navigator.permissions.query({name:'camera'})"
            ".then(s => s.state)", await_promise=True)
        check("C1 permission other origin does not leak",
              state == "denied", state)

        # ---- C1: screencast jpeg + AVI path
        ws.events.clear()
        result = ok("browsingContext.startScreencast", {
            "context": ctx, "mimeType": "image/jpeg",
            "quality": 0.5, "video": {"width": 320, "height": 200}})
        check("C1 screencast returns path",
              isinstance(result.get("path"), str)
              and os.path.exists(result["path"]), result)
        event = ws.wait_event("browsingContext.screencastFrame",
                              timeout=15)
        frame = (event or {}).get("params", {}).get("frame", "")
        check("C1 screencast jpeg frame",
              bool(frame)
              and base64.b64decode(frame)[:3] == b"\xff\xd8\xff",
              event and frame[:40])
        ok("browsingContext.stopScreencast",
           {"screencast": result["screencast"]})
        with open(result["path"], "rb") as fh:
            magic = fh.read(12)
        check("C1 screencast AVI file written",
              magic[:4] == b"RIFF" and magic[8:12] == b"AVI "
              and os.path.getsize(result["path"]) > 0, magic)
        os.remove(result["path"])
        msg = cmd("browsingContext.startScreencast", {
            "context": ctx, "mimeType": "video/webm"})
        check("C1 screencast webm explicitly unsupported",
              msg.get("error") == "unsupported operation", msg)

        # ---- D1: FedCM explicit, never faked
        status, body = http("GET", f"/session/{sid}/fedcm/accountlist")
        check("D1 fedcm accountlist unsupported",
              status == 500
              and body["value"]["error"] == "unsupported operation",
              body)
        outcome = value(
            "navigator.credentials.get({identity:{providers:["
            "{configURL:'https://idp.example/config.json',"
            "clientId:'x'}]}}).then(() => 'resolved',"
            " e => e.name)", await_promise=True)
        check("D1 credentials identity rejects NotSupportedError",
              outcome == "NotSupportedError", outcome)
        check("D1 IdentityCredential absent",
              value("typeof IdentityCredential") == "undefined")

        # ---- still unsupported, explicit
        for name, method, params in [
            ("bluetooth", "bluetooth.simulateAdapter",
             {"context": ctx, "state": "powered-on"}),
            ("webExtension install", "webExtension.install",
             {"extensionData": {"type": "path", "path": "/tmp/x"}}),
            ("scrollbar", "emulation.setScrollbarTypeOverride",
             {"contexts": [ctx], "scrollbarType": "overlay"}),
            ("scripting", "emulation.setScriptingEnabled",
             {"contexts": [ctx], "enabled": False}),
            ("sandbox realm", "script.evaluate", {
                "expression": "1", "awaitPromise": False,
                "target": {"context": ctx, "sandbox": "s1"}}),
        ]:
            msg = cmd(method, params)
            check(f"still unsupported explicit: {name}",
                  msg.get("error") == "unsupported operation", msg)

        http("DELETE", f"/session/{sid}")
    finally:
        proc.terminate()
        server.shutdown()
    passed = sum(1 for _, ok_ in RESULTS if ok_)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
