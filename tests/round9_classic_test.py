#!/usr/bin/env python3
"""Round 9 Classic regression checks (139-failure closure round).

    python3 tests/round9_classic_test.py [path-to-rapidon-driver]

Each check pins a real WPT Classic failure from the final8 raw
run (docs/wpt-raw-2026-12-27-final8) that this round fixed:
grapheme-cluster keys, duration interpolation, release keyup
order, pen/touch pointer events, simultaneous touch release,
document.all serialisation, proxy capability default,
contenteditable caret placement, history state across refresh,
navigation.activation, implicit first-option selectedness, and
element-screenshot error/clip behaviour. They fail on the
final8 binary and pass on the round9 binary.
"""
import base64
import json
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIVER = sys.argv[1] if len(sys.argv) > 1 else str(
    ROOT / "target" / "round9-classic" / "release" / "rapidon-driver")

RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def data(html):
    return "data:text/html;base64," + base64.b64encode(
        html.encode()).decode()


def main():
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    proc = subprocess.Popen(
        [DRIVER, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def req(method, path, body=None):
        request = urllib.request.Request(
            base + path, method=method,
            data=json.dumps(body).encode() if body is not None else None,
            headers={"Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(request, timeout=30) as resp:
                return resp.status, json.loads(resp.read() or b"{}")
        except urllib.error.HTTPError as err:
            return err.code, json.loads(err.read() or b"{}")

    try:
        for _ in range(150):
            try:
                req("GET", "/status")
                break
            except Exception:
                time.sleep(0.2)
        _, session = req("POST", "/session",
                         {"capabilities": {"alwaysMatch": {}}})
        sid = session["value"]["sessionId"]
        caps = session["value"]["capabilities"]
        check("proxy default is empty object", caps.get("proxy") == {},
              repr(caps.get("proxy")))

        def nav(html):
            return req("POST", f"/session/{sid}/url",
                       {"url": data(html)})

        def js(script, args=None):
            return req("POST", f"/session/{sid}/execute/sync",
                       {"script": script,
                        "args": args or []})[1].get("value")

        def find(css):
            status, value = req(
                "POST", f"/session/{sid}/element",
                {"using": "css selector", "value": css})
            if status != 200:
                return None
            return list(value["value"].values())[0]

        def actions(payload):
            return req("POST", f"/session/{sid}/actions", payload)

        # Implicit first-option selectedness.
        nav("<select><option>first<option>second</select>")
        options = req("POST", f"/session/{sid}/elements",
                      {"using": "css selector",
                       "value": "option"})[1]["value"]
        ids = [list(o.values())[0] for o in options]
        selected = [req("GET", f"/session/{sid}/element/{i}/selected")
                    [1]["value"] for i in ids]
        check("first option implicitly selected",
              selected == [True, False], repr(selected))
        req("POST", f"/session/{sid}/element/{ids[1]}/click", {})
        selected = [req("GET", f"/session/{sid}/element/{i}/selected")
                    [1]["value"] for i in ids]
        check("click second option selects only it",
              selected == [False, True], repr(selected))

        # Pen hover re-entry after pointerdown.
        nav("""<div id='t' style='width:100px;height:100px'></div>
        <script>window.ev=[];['pointerover','pointerenter',
        'pointermove','pointerdown','pointerup','pointerout',
        'pointerleave'].forEach(t=>document.getElementById('t')
        .addEventListener(t,e=>ev.push(t)));</script>""")
        actions({"actions": [{"type": "pointer", "id": "p",
                  "parameters": {"pointerType": "pen"},
                  "actions": [
                      {"type": "pointerMove", "x": 50, "y": 50},
                      {"type": "pointerDown", "button": 0},
                      {"type": "pointerMove", "x": 60, "y": 60},
                      {"type": "pointerUp", "button": 0},
                      {"type": "pointerMove", "x": 300, "y": 300}]}]})
        check("pen events re-enter after down",
              js("return window.ev") ==
              ["pointerover", "pointerenter", "pointermove",
               "pointerdown", "pointerover", "pointerenter",
               "pointermove", "pointerup", "pointerout",
               "pointerleave"],
              repr(js("return window.ev")))

        # Touch pointerup before out/leave/touchend.
        nav("""<div id='t' style='width:100px;height:100px'></div>
        <script>window.ev=[];['pointerover','pointerenter',
        'pointermove','pointerdown','pointerup','pointerout',
        'pointerleave','touchstart','touchmove','touchend']
        .forEach(t=>document.getElementById('t')
        .addEventListener(t,e=>ev.push(t)));</script>""")
        actions({"actions": [{"type": "pointer", "id": "t1",
                  "parameters": {"pointerType": "touch"},
                  "actions": [
                      {"type": "pointerMove", "x": 50, "y": 50},
                      {"type": "pointerDown", "button": 0},
                      {"type": "pointerMove", "x": 60, "y": 60},
                      {"type": "pointerUp", "button": 0}]}]})
        events = js("return window.ev")
        check("touch pointerup fires once before touchend",
              events.count("pointerup") == 1 and
              events.index("pointerup") < events.index("touchend"),
              repr(events))

        # Simultaneous touch release reports both changed touches.
        nav("""<div id='t' style='width:300px;height:300px'></div>
        <script>window.ev=[];document.getElementById('t')
        .addEventListener('touchend',e=>ev.push(
          [e.changedTouches.length,e.touches.length]));</script>""")
        status, value = actions({"actions": [
            {"type": "pointer", "id": "a",
             "parameters": {"pointerType": "touch"},
             "actions": [{"type": "pointerMove", "x": 50, "y": 50},
                         {"type": "pointerDown", "button": 0},
                         {"type": "pause", "duration": 0},
                         {"type": "pointerUp", "button": 0}]},
            {"type": "pointer", "id": "b",
             "parameters": {"pointerType": "touch"},
             "actions": [{"type": "pointerMove", "x": 100, "y": 100},
                         {"type": "pointerDown", "button": 0},
                         {"type": "pause", "duration": 0},
                         {"type": "pointerUp", "button": 0}]}]})
        # Both touchend events (one per contact target, here the
        # same div) report both changed touches and none left.
        check("simultaneous touch up succeeds",
              status == 200 and js("return window.ev") == [[2, 0], [2, 0]],
              f"{status} {value} {js('return window.ev')}")

        # Duration interpolation dispatches multiple moves.
        nav("""<div style='width:300px;height:300px'></div>
        <script>window.n=0;document.addEventListener(
        'mousemove',()=>n++);</script>""")
        actions({"actions": [{"type": "pointer", "id": "m",
                  "parameters": {"pointerType": "mouse"},
                  "actions": [
                      {"type": "pointerMove", "x": 10, "y": 10},
                      {"type": "pointerMove", "x": 200, "y": 200,
                       "duration": 500}]}]})
        check("duration move dispatches multiple events",
              (js("return window.n") or 0) >= 3,
              repr(js("return window.n")))

        # Grapheme-cluster keys (Thai combining, Tamil).
        nav("<input id='i'>")
        eid = find("#i")
        req("POST", f"/session/{sid}/element/{eid}/click", {})
        status, value = actions({"actions": [
            {"type": "key", "id": "k", "actions": [
                {"type": "keyDown", "value": "กํ"},
                {"type": "keyUp", "value": "กํ"},
                {"type": "keyDown", "value": "நி"},
                {"type": "keyUp", "value": "நி"}]}]})
        check("grapheme keys accepted and typed",
              status == 200 and
              js("return document.getElementById('i').value") ==
              "กํநி",
              f"{status} {value} "
              f"{js(chr(39).join(['return document.getElementById(', 'i', ').value']))}")

        # document.all serialises as a list of elements.
        nav("<p>x</p>")
        result = js("return document.all")
        check("document.all is a list",
              isinstance(result, list) and len(result) > 0,
              repr(result)[:120])

        # Release actions: keyup in reverse press order.
        nav("""<input id='i'><script>window.ev=[];
        document.addEventListener('keyup',e=>ev.push(e.key));
        </script>""")
        eid = find("#i")
        req("POST", f"/session/{sid}/element/{eid}/click", {})
        actions({"actions": [{"type": "key", "id": "k", "actions": [
            {"type": "keyDown", "value": "a"},
            {"type": "keyDown", "value": "b"},
            {"type": "keyDown", "value": "c"}]}]})
        req("DELETE", f"/session/{sid}/actions")
        check("release keyup order is reverse",
              js("return window.ev") == ["c", "b", "a"],
              repr(js("return window.ev")))

        # Contenteditable caret: script focus -> start,
        # send-keys to unfocused -> append.
        nav("<div contenteditable=true>Hello,</div>"
            "<script>document.querySelector('div').focus()</script>")
        eid = find("div")
        req("POST", f"/session/{sid}/element/{eid}/value",
            {"text": "world!"})
        check("focused contenteditable inserts at start",
              js("return document.querySelector('div').textContent")
              == "world!Hello,",
              repr(js("return document.querySelector('div')"
                      ".textContent")))
        nav("<div contenteditable=true>Hello,</div>")
        eid = find("div")
        req("POST", f"/session/{sid}/element/{eid}/value",
            {"text": " world!"})
        check("unfocused contenteditable appends",
              js("return document.querySelector('div').textContent")
              == "Hello, world!",
              repr(js("return document.querySelector('div')"
                      ".textContent")))

        # Navigation activation + history state across refresh.
        nav("<p>hi</p>")
        check("navigation.activation present",
              js("return window.navigation && navigation.activation"
                 " && navigation.activation.navigationType")
              in ("push", "replace"),
              repr(js("return window.navigation && "
                      "navigation.activation")))
        js("history.pushState({foo:'bar'},'',location.href)")
        req("POST", f"/session/{sid}/refresh", {})
        check("history.state survives refresh",
              js("return history.state") == {"foo": "bar"},
              repr(js("return history.state")))

        # Element screenshot: zero box error name, huge clip.
        nav("<div id='z' style='width:0;height:10px'></div>"
            "<div id='h' style='width:32768px;height:32768px'>"
            "</div>")
        eid = find("#z")
        status, value = req(
            "GET", f"/session/{sid}/element/{eid}/screenshot")
        check("zero-size element screenshot error name",
              isinstance(value.get("value"), dict) and
              value["value"].get("error") ==
              "unable to capture screen",
              repr(value)[:160])
        eid = find("#h")
        status, value = req(
            "GET", f"/session/{sid}/element/{eid}/screenshot")
        check("huge element screenshot clips to viewport",
              status == 200 and
              isinstance(value.get("value"), str) and
              len(value["value"]) > 100,
              f"{status} {repr(value)[:160]}")

        req("DELETE", f"/session/{sid}")
    finally:
        proc.terminate()
    failed = [name for name, ok in RESULTS if not ok]
    print(f"{len(RESULTS) - len(failed)}/{len(RESULTS)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
