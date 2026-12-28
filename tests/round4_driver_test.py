#!/usr/bin/env python3
"""RAPIDON round-4 driver test: emulation, interception, window
proxies, clipboard, storage, downloads, trusted events, inline rect.

Stdlib only. Spawns tests/testserver and rapidon-driver on loopback
ports, runs checks, prints PASS/FAIL per check and a summary, and
exits non-zero on any failure.

Run (from the RAPIDON root, after `cargo build --release -p
rapidon-webdriver`):

    python3 tests/round4_driver_test.py
    python3 tests/round4_driver_test.py --driver target/release/rapidon-driver

Environment: RAPIDON_DRIVER overrides the driver path.
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TS_PORT = 18941
DR_PORT = 14454
BASE = f"http://127.0.0.1:{TS_PORT}"
DRIVER = f"http://127.0.0.1:{DR_PORT}"

RESULTS: list[tuple[str, bool, str]] = []


def check(name: str, condition: bool, detail: str = "") -> bool:
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'}  {name}" +
          (f"  [{detail}]" if detail and not condition else ""))
    return bool(condition)


def req(method: str, path: str, body=None):
    request = urllib.request.Request(
        DRIVER + path, method=method,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=60) as resp:
            return resp.status, json.loads(resp.read())
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read())


class Session:
    def __init__(self, options=None):
        caps = {"browserName": "rapidon",
                "rapidon:options": {"allowPrivateNetwork": True, **(options or {})}}
        status, value = req("POST", "/session",
                            {"capabilities": {"alwaysMatch": caps}})
        assert status == 200, (status, value)
        self.id = value["value"]["sessionId"]
        self.caps = value["value"]["capabilities"]

    def cmd(self, method, path, body=None):
        status, value = req(method, f"/session/{self.id}" + path, body)
        return status, value.get("value")

    def ok(self, method, path, body=None):
        status, value = self.cmd(method, path, body)
        assert status == 200, (method, path, status, value)
        return value

    def goto(self, path):
        return self.ok("POST", "/url", {"url": BASE + path})

    def js(self, script):
        return self.ok("POST", "/execute/sync", {"script": script, "args": []})

    def js_async(self, script):
        return self.ok("POST", "/execute/async", {"script": script, "args": []})

    def find(self, selector):
        value = self.ok("POST", "/element",
                        {"using": "css selector", "value": selector})
        return list(value.values())[0]

    def close(self):
        req("DELETE", f"/session/{self.id}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--driver", default=os.environ.get(
        "RAPIDON_DRIVER", os.path.join(ROOT, "target/release/rapidon-driver")))
    args = parser.parse_args()

    testserver = subprocess.Popen(
        [sys.executable, os.path.join(ROOT, "tests/testserver/server.py"),
         "--port", str(TS_PORT)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    driver = subprocess.Popen(
        [args.driver, "--port", str(DR_PORT), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(100):
            try:
                urllib.request.urlopen(BASE + "/health", timeout=2)
                if req("GET", "/status")[0] == 200:
                    break
            except Exception:
                time.sleep(0.2)
        run_checks()
    finally:
        driver.terminate()
        testserver.terminate()
    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} checks passed")
    return 0 if passed == len(RESULTS) else 1


def run_checks() -> None:
    download_dir = tempfile.mkdtemp(prefix="rapidon-round4-downloads-")
    s = Session({"locale": "ar-SA", "timezone": "Asia/Riyadh",
                 "downloadDir": download_dir})
    try:
        echoed = s.caps.get("rapidon:options", {})
        check("capabilities echo locale", echoed.get("locale") == "ar-SA", str(echoed))
        check("capabilities echo timezone",
              echoed.get("timezone") == "Asia/Riyadh", str(echoed))
        check("capabilities echo downloadDir",
              echoed.get("downloadDir") == download_dir, str(echoed))

        # ---- locale / timezone applied ----
        s.goto("/elements")
        out = s.js(
            "return {lang: navigator.language, langs: navigator.languages,"
            " intlLocale: new Intl.DateTimeFormat().resolvedOptions().locale,"
            " intlTz: new Intl.DateTimeFormat().resolvedOptions().timeZone,"
            " numLocale: new Intl.NumberFormat().resolvedOptions().locale,"
            " offset: new Date(0).getTimezoneOffset(),"
            " dateStr: new Date(0).toString(),"
            " explicit: new Intl.DateTimeFormat('en-US',"
            "   {timeZone:'UTC'}).resolvedOptions().timeZone};")
        check("navigator.language is ar-SA", out["lang"] == "ar-SA", str(out))
        check("Intl default locale is ar-SA",
              out["intlLocale"].startswith("ar"), str(out))
        check("Intl default timezone is Asia/Riyadh",
              out["intlTz"] == "Asia/Riyadh", str(out))
        check("NumberFormat default locale is ar-SA",
              out["numLocale"].startswith("ar"), str(out))
        check("Date getTimezoneOffset is -180 (UTC+3)",
              out["offset"] == -180, str(out))
        check("Date toString shows GMT+0300",
              "GMT+0300" in out["dateStr"], str(out))
        check("explicit Intl timeZone still wins", out["explicit"] == "UTC", str(out))
        # Navigation carries Accept-Language; the engine's fetch/XHR
        # path sends no Accept-Language at all (pre-existing engine
        # behaviour, also true for the en-US default).
        s.goto("/headers")
        body = s.js("return document.body.textContent;")
        nav_headers = json.loads(body)["headers"]
        check("Accept-Language carries ar-SA on navigation",
              nav_headers.get("accept-language", "").startswith("ar-SA"),
              str(nav_headers))
        s.goto("/elements")

        # ---- inline element rect ----
        link = s.find("#js-link")
        rect = s.ok("GET", f"/element/{link}/rect")
        check("inline anchor rect non-zero",
              rect["width"] > 0 and rect["height"] > 0, str(rect))
        span = s.find("#xpath-target")
        rect = s.ok("GET", f"/element/{span}/rect")
        check("inline span rect non-zero",
              rect["width"] > 0 and rect["height"] > 0, str(rect))
        hidden = s.find("#hidden-div")
        rect = s.ok("GET", f"/element/{hidden}/rect")
        check("hidden element rect stays zero",
              rect["width"] == 0 and rect["height"] == 0, str(rect))
        style_after = s.js(
            "return document.getElementById('js-link').getAttribute('style');")
        check("rect measurement restores style", style_after is None,
              str(style_after))

        # ---- trusted events: element click + actions + typing ----
        s.goto("/actions")
        s.js("window.__ev=[];"
             "['pointerdown','mousedown','click','keydown','input','wheel']"
             ".forEach(function(t){document.addEventListener(t,function(e){"
             "window.__ev.push(t+':'+e.isTrusted);},true);});")
        area = s.find("#click-area")
        s.ok("POST", f"/element/{area}/click", {})
        events = s.js("return window.__ev;")
        # Element click is a real pointer sequence (W3C actions):
        # pointerdown/mousedown, then click, each trusted and
        # exactly once.
        check("element click is trusted, exactly once",
              events == ["pointerdown:true", "mousedown:true",
                         "click:true"], str(events))
        s.js("window.__ev=[];")
        s.ok("POST", "/actions", {"actions": [
            {"type": "pointer", "id": "m",
             "parameters": {"pointerType": "mouse"},
             "actions": [
                 {"type": "pointerMove",
                  "origin": {"element-6066-11e4-a52e-4f735466cecf": area},
                  "x": 0, "y": 0},
                 {"type": "pointerDown", "button": 0},
                 {"type": "pointerUp", "button": 0}]}]})
        events = s.js("return window.__ev;")
        check("actions pointer events trusted, click once",
              events == ["pointerdown:true", "mousedown:true", "click:true"],
              str(events))
        key_input = s.find("#key-input")
        s.js("window.__ev=[];")
        s.ok("POST", f"/element/{key_input}/value", {"text": "ab"})
        events = s.js("return window.__ev;")
        check("send_keys keydown/input trusted",
              "keydown:true" in events and "input:true" in events
              and all(e.endswith(":true") for e in events), str(events))
        # Native activation still runs under suppression: checkbox
        # toggles, label forwards, handlers see one trusted click.
        s.goto("/elements")
        s.js("window.__ev=[];"
             "document.addEventListener('click',function(e){"
             "window.__ev.push(e.target.id+':'+e.isTrusted);},true);")
        agree = s.find("#agree")
        s.ok("POST", f"/element/{agree}/click", {})
        check("checkbox toggles on driver click",
              s.js("return document.getElementById('agree').checked;") is True)
        events = s.js("return window.__ev;")
        check("checkbox click seen once, trusted",
              events == ["agree:true"], str(events))
        # Driver click on target=_blank anchor opens exactly one window.
        s.goto("/windows")
        before = s.ok("GET", "/window/handles")
        blank_link = s.find("#blank-link")
        s.ok("POST", f"/element/{blank_link}/click", {})
        after = s.ok("GET", "/window/handles")
        check("driver click target=_blank opens one window",
              len(after) == len(before) + 1, f"{before} -> {after}")
        current = s.ok("GET", "/window")
        extra = [h for h in after if h != current][0]
        s.ok("POST", "/window", {"handle": extra})
        s.ok("DELETE", "/window")
        s.ok("POST", "/window", {"handle": current})
        s.goto("/actions")
        author = s.js(
            "var seen=null;"
            "document.getElementById('click-area')"
            ".addEventListener('click',function(e){seen=e.isTrusted;},{once:true});"
            "document.getElementById('click-area')"
            ".dispatchEvent(new MouseEvent('click',{bubbles:true}));"
            "return seen;")
        check("page-dispatched event stays untrusted", author is False, str(author))

        # ---- window.open proxy ----
        s.goto("/windows")
        opened = s.js(
            "var w=window.open('/elements','_blank');window.__w=w;"
            "return {closed:w.closed, href:w.location.href};")
        check("window.open proxy href/closed",
              opened["closed"] is False and opened["href"].endswith("/elements"),
              str(opened))
        handles = s.ok("GET", "/window/handles")
        check("window.open created a real window", len(handles) == 2, str(handles))
        main_handle = s.ok("GET", "/window")
        other = [h for h in handles if h != main_handle][0]
        # postMessage opener -> child, observed in child
        s.js("window.__w.postMessage({hello:'from-opener'}, '*');")
        s.ok("POST", "/window", {"handle": other})
        s.js("window.__msgs=[];window.addEventListener('message',"
             "function(e){window.__msgs.push([e.data,e.origin,!!e.source]);});")
        s.ok("POST", "/window", {"handle": main_handle})
        s.js("window.__w.postMessage({hello:'second'}, '*');")
        s.ok("POST", "/window", {"handle": other})
        msgs = s.js("return window.__msgs;")
        check("proxy postMessage delivered with origin+source",
              msgs == [[{"hello": "second"}, BASE, True]], str(msgs))
        opener_href = s.js("return window.opener && window.opener.location.href;")
        check("child window.opener points back",
              isinstance(opener_href, str) and opener_href.endswith("/windows"),
              str(opener_href))
        # focus via proxy switches current window
        s.ok("POST", "/window", {"handle": main_handle})
        s.js("window.__w.focus();")
        check("proxy focus switches current window",
              s.ok("GET", "/window") == other)
        # location navigate via proxy
        s.ok("POST", "/window", {"handle": main_handle})
        s.js("window.__w.location.href='/js';")
        s.ok("POST", "/window", {"handle": other})
        check("proxy location.href navigates real window",
              s.ok("GET", "/url").endswith("/js"))
        # close via proxy
        s.ok("POST", "/window", {"handle": main_handle})
        s.js("window.__w.close();")
        check("proxy closed reflects close",
              s.js("return window.__w.closed;") is True)
        check("proxy close removed the window",
              s.ok("GET", "/window/handles") == [main_handle])
        # named window reuse
        s.js("window.__n1=window.open('/elements','named-win');")
        s.js("window.__n2=window.open('/js','named-win');")
        handles = s.ok("GET", "/window/handles")
        check("named window.open reuses one window",
              len(handles) == 2, str(handles))
        check("named proxy identity reused in page",
              s.js("return window.__n1===window.__n2;") is True)
        named = [h for h in handles if h != main_handle][0]
        s.ok("POST", "/window", {"handle": named})
        check("named window navigated to second URL",
              s.ok("GET", "/url").endswith("/js"))
        s.ok("POST", "/window", {"handle": main_handle})
        s.js("window.__n1.close();")
        # document.write into a fresh window
        s.js("var w=window.open('','_blank');window.__dw=w;"
             "w.document.write('<h1 id=\"written\">Written</h1>');"
             "w.document.close();")
        handles = s.ok("GET", "/window/handles")
        written = [h for h in handles if h != main_handle][0]
        s.ok("POST", "/window", {"handle": written})
        text = s.js("var el=document.getElementById('written');"
                    "return el ? el.textContent : null;")
        check("proxy document.write renders", text == "Written", str(text))
        s.ok("POST", "/window", {"handle": main_handle})
        s.js("window.__dw.close();")

        # ---- geolocation + permissions ----
        s.goto("/js")
        s.ok("POST", "/rapidon/geolocation",
             {"latitude": 24.7136, "longitude": 46.6753, "accuracy": 5})
        geo = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.geolocation.getCurrentPosition("
            "p=>cb([p.coords.latitude,p.coords.longitude,p.coords.accuracy]),"
            "e=>cb(['ERR',e.code]));")
        check("geolocation override exact",
              geo == [24.7136, 46.6753, 5], str(geo))
        s.ok("POST", "/permissions",
             {"descriptor": {"name": "geolocation"}, "state": "denied"})
        geo = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.geolocation.getCurrentPosition("
            "p=>cb(['OK']),e=>cb(['ERR',e.code]));")
        check("geolocation denied permission errors code 1",
              geo == ["ERR", 1], str(geo))
        perm = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.permissions.query({name:'geolocation'})"
            ".then(r=>cb(r.state));")
        check("permissions.query reflects denied", perm == "denied", str(perm))
        s.ok("POST", "/permissions",
             {"descriptor": {"name": "notifications"}, "state": "granted"})
        check("Notification.permission granted",
              s.js("return Notification.permission;") == "granted")
        status, value = s.cmd("POST", "/permissions",
                              {"descriptor": {"name": "bogus"}, "state": "granted"})
        check("unknown permission is invalid argument",
              status == 400 and value["error"] == "invalid argument",
              str(value))
        s.ok("DELETE", "/rapidon/permissions")
        s.ok("DELETE", "/rapidon/geolocation")

        # ---- media emulation ----
        s.ok("POST", "/rapidon/media",
             {"colorScheme": "dark", "reducedMotion": "reduce"})
        media = s.js(
            "return [matchMedia('(prefers-color-scheme: dark)').matches,"
            " matchMedia('(prefers-color-scheme: light)').matches,"
            " matchMedia('(prefers-reduced-motion: reduce)').matches];")
        check("media emulation dark+reduce", media == [True, False, True],
              str(media))
        s.goto("/elements")
        media = s.js(
            "return matchMedia('(prefers-color-scheme: dark)').matches;")
        check("media emulation survives navigation", media is True)
        s.ok("POST", "/rapidon/media",
             {"colorScheme": "light", "reducedMotion": "no-preference"})

        # ---- clipboard ----
        s.goto("/js")
        s.ok("POST", "/rapidon/clipboard", {"text": "from-driver"})
        clip = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.clipboard.readText().then(cb);")
        check("clipboard driver->page", clip == "from-driver", str(clip))
        s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.clipboard.writeText('from-page').then(()=>cb(true));")
        got = s.ok("GET", "/rapidon/clipboard")
        check("clipboard page->driver", got["text"] == "from-page", str(got))
        clip = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.clipboard.read().then(items=>items[0].getType('text/plain'))"
            ".then(b=>b.text()).then(cb).catch(e=>cb('ERR:'+e));")
        check("clipboard read() ClipboardItem", clip == "from-page", str(clip))
        s.ok("POST", "/permissions",
             {"descriptor": {"name": "clipboard-read"}, "state": "denied"})
        clip = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "navigator.clipboard.readText().then(()=>cb('OK'))"
            ".catch(e=>cb(e.name));")
        check("clipboard denied rejects NotAllowedError",
              clip == "NotAllowedError", str(clip))
        s.ok("DELETE", "/rapidon/permissions")

        # ---- storage API ----
        s.ok("POST", "/rapidon/storage/local", {"key": "k1", "value": "v1"})
        s.ok("POST", "/rapidon/storage/session", {"key": "s1", "value": "sv"})
        check("storage local get",
              s.ok("GET", "/rapidon/storage/local/k1") == "v1")
        check("storage local all",
              s.ok("GET", "/rapidon/storage/local").get("k1") == "v1")
        check("storage visible to page",
              s.js("return [localStorage.getItem('k1'),"
                   "sessionStorage.getItem('s1')];") == ["v1", "sv"])
        s.ok("DELETE", "/rapidon/storage/local/k1")
        check("storage remove",
              s.ok("GET", "/rapidon/storage/local/k1") is None)
        s.ok("DELETE", "/rapidon/storage/session")
        check("storage clear",
              s.ok("GET", "/rapidon/storage/session") == {})

        # ---- interception ----
        s.goto("/js")
        rule = s.ok("POST", "/rapidon/interception/rules",
                    {"urlPattern": "*/api/items", "action": "mock",
                     "status": 201,
                     "headers": {"Content-Type": "application/json"},
                     "body": '{"mocked":true}'})
        check("intercept rule created", bool(rule.get("id")), str(rule))
        mocked = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "fetch('/api/items').then(async r=>cb([r.status,await r.text()]))"
            ".catch(e=>cb(['ERR',String(e)]));")
        check("intercept mock fetch",
              mocked == [201, '{"mocked":true}'], str(mocked))
        s.ok("DELETE", "/rapidon/interception/rules")
        s.ok("POST", "/rapidon/interception/rules",
             {"urlPattern": "*/api/items", "action": "block"})
        blocked = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "fetch('/api/items').then(r=>cb(['OK',r.status]))"
            ".catch(e=>cb(['ERR']));")
        check("intercept block fetch rejects", blocked == ["ERR"], str(blocked))
        s.ok("DELETE", "/rapidon/interception/rules")
        s.ok("POST", "/rapidon/interception/rules",
             {"urlPattern": "*/headers", "action": "modifyHeaders",
              "headers": {"X-Rapidon-Test": "yes-123"}})
        hdrs = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "fetch('/headers').then(r=>r.json())"
            ".then(d=>cb(d.headers['x-rapidon-test']||''))"
            ".catch(e=>cb('ERR:'+e));")
        check("intercept modifyHeaders reaches server",
              hdrs == "yes-123", str(hdrs))
        s.ok("DELETE", "/rapidon/interception/rules")
        s.ok("POST", "/rapidon/interception/rules",
             {"urlPattern": "*/api/items", "action": "redirect",
              "redirectUrl": BASE + "/api/echo"})
        redirected = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "fetch('/api/items').then(r=>r.json())"
            ".then(d=>cb(d.method||'')).catch(e=>cb('ERR:'+e));")
        check("intercept redirect fetch", redirected == "GET", str(redirected))
        s.ok("DELETE", "/rapidon/interception/rules")
        # navigation mock + block
        s.ok("POST", "/rapidon/interception/rules",
             {"urlPattern": "*/elements", "action": "mock",
              "headers": {"Content-Type": "text/html"},
              "body": "<html><head><title>Mocked</title></head>"
                      "<body><h1 id='m'>Mocked Page</h1></body></html>"})
        s.goto("/elements")
        check("intercept mock navigation",
              s.ok("GET", "/title") == "Mocked")
        s.ok("DELETE", "/rapidon/interception/rules")
        s.ok("POST", "/rapidon/interception/rules",
             {"urlPattern": "*/elements", "action": "block"})
        status, value = s.cmd("POST", "/url", {"url": BASE + "/elements"})
        check("intercept block navigation errors", status == 500, str(value))
        s.ok("DELETE", "/rapidon/interception/rules")
        s.goto("/js")
        log = s.ok("GET", "/rapidon/interception/log")
        actions = [entry["action"] for entry in log]
        check("interception log records actions",
              "mock" in actions and "block" in actions
              and "modifyHeaders" in actions and "redirect" in actions,
              str(actions))
        # Round 5: request bodies are captured by the engine, so
        # the log now reports them known.
        check("interception log request body known (round 5)",
              all(entry["requestBodyKnown"] is True for entry in log))

        # ---- network conditions ----
        s.ok("POST", "/rapidon/network/conditions",
             {"offline": True, "latencyMs": 0})
        check("navigator.onLine false offline",
              s.js("return navigator.onLine;") is False)
        offline_fetch = s.js_async(
            "var cb=arguments[arguments.length-1];"
            "fetch('/api/items').then(()=>cb('OK')).catch(()=>cb('ERR'));")
        check("offline fetch fails", offline_fetch == "ERR", str(offline_fetch))
        status, value = s.cmd("POST", "/url", {"url": BASE + "/elements"})
        check("offline navigation fails", status == 500, str(value))
        s.ok("POST", "/rapidon/network/conditions",
             {"offline": False, "latencyMs": 400})
        started = time.time()
        s.js_async(
            "var cb=arguments[arguments.length-1];"
            "fetch('/api/items').then(r=>r.json()).then(()=>cb(true))"
            ".catch(()=>cb(false));")
        elapsed = time.time() - started
        check("latency condition delays fetch >=350ms", elapsed >= 0.35,
              f"{elapsed:.2f}s")
        s.ok("POST", "/rapidon/network/conditions",
             {"offline": False, "latencyMs": 0})
        status, value = s.cmd("POST", "/rapidon/network/conditions",
                              {"downloadThroughputBps": 1000})
        check("bandwidth throttling explicit unsupported",
              status == 500 and value["error"] == "unsupported operation",
              str(value))
        s.goto("/js")

        # ---- downloads ----
        s.js("var a=document.createElement('a');a.href='/api/items';"
             "a.download='items.json';a.textContent='dl';"
             "document.body.appendChild(a);a.click();")
        check("download anchor does not navigate",
              s.ok("GET", "/url").endswith("/js"))
        record = s.ok("POST", "/rapidon/downloads/wait",
                      {"filename": "items.json", "timeoutMs": 5000})
        check("download record complete",
              record["state"] == "complete" and record["size"] > 0,
              str(record))
        on_disk = os.path.join(download_dir, "items.json")
        check("download file on disk in session dir",
              os.path.exists(on_disk)
              and json.load(open(on_disk))["count"] == 3)
        listing = s.ok("GET", "/se/files")
        check("se/files lists download", "items.json" in listing["names"],
              str(listing))
        content = s.ok("POST", "/se/files", {"name": "items.json"})
        check("se/files content base64 round-trips",
              json.loads(base64.b64decode(content["contents"]))["count"] == 3)
        s.js("var a=document.createElement('a');"
             "a.href='data:text/plain,hello-download';a.download='hello.txt';"
             "document.body.appendChild(a);a.click();")
        record = s.ok("POST", "/rapidon/downloads/wait",
                      {"filename": "hello.txt", "timeoutMs": 5000})
        check("data: download complete", record["state"] == "complete",
              str(record))
        check("data: download content",
              open(os.path.join(download_dir, "hello.txt")).read()
              == "hello-download")
        s.js("var a=document.createElement('a');"
             "a.href=URL.createObjectURL(new Blob(['blob-content'],"
             "{type:'text/plain'}));a.download='blob.txt';"
             "document.body.appendChild(a);a.click();")
        record = s.ok("POST", "/rapidon/downloads/wait",
                      {"filename": "blob.txt", "timeoutMs": 5000})
        check("blob: download complete", record["state"] == "complete",
              str(record))
        check("blob: download content",
              open(os.path.join(download_dir, "blob.txt")).read()
              == "blob-content")
        s.ok("DELETE", "/rapidon/downloads")
        check("downloads cleared",
              s.ok("GET", "/rapidon/downloads")["downloads"] == [])

        # ---- cookie SameSite / partitioned ----
        s.goto("/elements")
        status, value = s.cmd("POST", "/cookie", {"cookie": {
            "name": "bad", "value": "1", "sameSite": "None"}})
        check("SameSite=None without Secure rejected", status == 400, str(value))
        s.ok("POST", "/cookie", {"cookie": {
            "name": "strict1", "value": "1", "sameSite": "Strict"}})
        cookie = s.ok("GET", "/cookie/strict1")
        check("SameSite Strict stored+reported",
              cookie.get("sameSite") == "Strict", str(cookie))
        status, value = s.cmd("POST", "/cookie", {"cookie": {
            "name": "part", "value": "1", "partitioned": True,
            "secure": True, "sameSite": "None"}})
        # Round 5: partitioned cookies are supported by the engine.
        check("partitioned cookie accepted (round 5)",
              status == 200, str(value))

        # ---- virtual authenticator (round 5: real) ----
        status, value = s.cmd("POST", "/webauthn/authenticator",
                              {"protocol": "ctap2", "transport": "internal"})
        check("virtual authenticator created (round 5)",
              status == 200 and isinstance(value, str), str(value))

        # ---- dialogs (round 5: modal, freeze JS) ----
        s.goto("/alerts")
        btn = s.find("#confirm-btn")
        s.ok("POST", f"/element/{btn}/click", {})
        check("dialog text queued",
              s.ok("GET", "/alert/text") == "Proceed?")
        s.ok("POST", "/alert/accept", {})
    finally:
        s.close()

    # Invalid locale/timezone fail session creation, never echo.
    status, value = req("POST", "/session", {"capabilities": {"alwaysMatch": {
        "browserName": "rapidon",
        "rapidon:options": {"allowPrivateNetwork": True,
                            "timezone": "Not/AZone"}}}})
    check("invalid timezone fails session creation",
          status == 500, str(value))
    if status == 200:
        req("DELETE", f"/session/{value['value']['sessionId']}")


if __name__ == "__main__":
    raise SystemExit(main())
