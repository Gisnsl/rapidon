#!/usr/bin/env python3
"""Round 10 actions cluster checks (perform_actions/element_click/
release_actions WPT Classic failures, render 3861/3954).

    python3 tests/round10_actions_cluster_test.py [path-to-rapidon-driver]

Each check pins a real WPT failure from
docs/wpt-raw-2026-12-28-round9: touch duration interpolation and
touch pointer properties (pointercancel from scroll takeover),
HTML5 drag-and-drop event order/drop, inline element wrapping a
block child geometry, wheel scroll chaining and wheel in an
iframe whose stylesheet must load, element_click link targets
(_self/_parent/_top) and javascript: links, navigation retaining
form input state, and dblclick not chaining across separate
perform-actions calls.
"""
import base64
import functools
import json
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIVER = sys.argv[1] if len(sys.argv) > 1 else str(
    ROOT / "target" / "actions-cluster" / "release" / "rapidon-driver")

RESULTS = []
PAGES = {
    "/outer.html": (
        "<style>iframe{width:100px;height:100px}</style>"
        "<iframe id='iframe' src='/inner.html'></iframe>"),
    "/inner.html": (
        "<link rel='stylesheet' href='/inner.css'>"
        "<body><div id='inner-not-scrollable'>"
        "<div id='inner-not-scrollable-content'></div></div>"
        "<div id='inner-scrollable'>"
        "<div id='inner-scrollable-content'></div></div>"
        "<div style='height:7500px'></div>"
        "<script>window.ev=[];"
        "addEventListener('wheel',e=>ev.push(['wheel',e.target.id,"
        "e.deltaX,e.deltaY]));</script></body>"),
    "/inner.css": (
        "div{margin:0;padding:0}"
        "#inner-not-scrollable{width:100px;height:25px}"
        "#inner-not-scrollable-content{width:200px;height:50px}"
        "#inner-scrollable{width:100px;height:50px;overflow:scroll}"
        "#inner-scrollable-content{width:600px;height:1000px}"),
    "/input.html": "<p>input page</p>",
    "/form.html": (
        "<body onpagehide='checkPageHide()'>"
        "<a href='/input.html'>click here</a>"
        "<input type='checkbox'>"
        "<script>function checkPageHide(){"
        "document.getElementsByTagName('input')[0].checked=true}"
        "</script></body>"),
}


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition)))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?")[0]
        body = PAGES.get(path, "404").encode()
        self.send_response(200)
        self.send_header(
            "Content-Type",
            "text/css" if path.endswith(".css") else "text/html")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    srv = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    web = f"http://127.0.0.1:{srv.server_address[1]}"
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

        def nav(html):
            return req("POST", f"/session/{sid}/url",
                       {"url": "data:text/html;base64," +
                        base64.b64encode(html.encode()).decode()})

        def navurl(url):
            return req("POST", f"/session/{sid}/url", {"url": url})

        def js(script):
            return req("POST", f"/session/{sid}/execute/sync",
                       {"script": script, "args": []})[1].get("value")

        def find(css):
            status, value = req(
                "POST", f"/session/{sid}/element",
                {"using": "css selector", "value": css})
            if status != 200:
                return None
            return list(value["value"].values())[0]

        def act(payload):
            return req("POST", f"/session/{sid}/actions", payload)

        def origin(eid):
            return {"element-6066-11e4-a52e-4f735466cecf": eid}

        def ptr(pid, ptype, actions):
            return {"actions": [{
                "type": "pointer", "id": pid,
                "parameters": {"pointerType": ptype},
                "actions": actions}]}

        # Touch move with duration dispatches multiple
        # pointermove events (touch-action:none on :root keeps
        # the gesture with the content).
        nav("<style>:root{touch-action:none}</style>"
            "<body style='width:1000px;height:500px'>"
            "<script>window.ev=[];"
            "addEventListener('pointermove',"
            "e=>ev.push([e.clientX,e.clientY]));"
            "addEventListener('pointercancel',"
            "e=>ev.push(['cancel']))</script>")
        check("computed touch-action from stylesheet",
              js("return getComputedStyle(document.documentElement)"
                 ".touchAction") == "none",
              repr(js("return getComputedStyle("
                      "document.documentElement).touchAction")))
        act(ptr("t", "touch", [
            {"type": "pointerDown", "button": 0},
            {"type": "pointerMove", "x": 200, "y": 100,
             "duration": 200},
            {"type": "pointerUp", "button": 0}]))
        events = js("return window.ev") or []
        check("touch duration dispatches multiple pointermoves",
              len(events) >= 2 and events[-1] == [200, 100]
              and ["cancel"] not in events,
              repr(events))

        # Touch pointer properties: over/enter/down/move/up/
        # out/leave, no scroll-takeover pointercancel on a
        # page that fits the viewport.
        nav("<div id='pointerArea' "
            "style='width:100px;height:100px;margin:50px'></div>"
            "<script>window.ev=[];"
            "['pointerover','pointerenter','pointerdown',"
            "'pointermove','pointerup','pointerout',"
            "'pointerleave'].forEach(t=>document"
            ".getElementById('pointerArea')"
            ".addEventListener(t,e=>ev.push(t)))</script>")
        area = find("#pointerArea")
        act(ptr("t", "touch", [
            {"type": "pointerMove", "x": 0, "y": 0,
             "origin": origin(area)},
            {"type": "pointerDown", "button": 0, "width": 23,
             "height": 31, "pressure": 0.78, "twist": 355},
            {"type": "pointerMove", "x": 10, "y": 10,
             "origin": origin(area), "width": 39, "height": 35,
             "pressure": 0.91, "twist": 345},
            {"type": "pointerUp", "button": 0},
            {"type": "pointerMove", "x": 80, "y": 50,
             "origin": origin(area)}]))
        check("touch pointer event order",
              js("return window.ev") ==
              ["pointerover", "pointerenter", "pointerdown",
               "pointermove", "pointerup", "pointerout",
               "pointerleave"],
              repr(js("return window.ev")))

        # HTML5 drag and drop, duration 0 and 300.
        for dur in (0, 300, 800):
            nav("<style>.area{width:100px;height:50px;"
                "background:#ccc}.box{display:flex}"
                "div{margin:0;padding:0}</style>"
                "<script>window.ev=[];"
                "addEventListener('DOMContentLoaded',()=>{"
                "addEventListener('mousemove',function f(e){"
                "ev.push(['mousemove',e.target.id]);"
                "removeEventListener('mousemove',f)});"
                "['dragstart','dragenter','dragover',"
                "'dragleave','drop','dragend'].forEach(t=>"
                "addEventListener(t,e=>ev.push([t,e.target.id])))"
                "})</script>"
                "<div class=box>"
                "<div id='draggable' draggable='true' "
                "class='area'></div>&nbsp;"
                "<div id='droppable' "
                "ondrop='event.preventDefault()' "
                "ondragover='event.preventDefault()' "
                "class='area'></div></div>")
            src = find("#draggable")
            dst = find("#droppable")
            act(ptr("m", "mouse", [
                {"type": "pointerMove", "x": 0, "y": 0,
                 "origin": origin(src)},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerMove", "x": 50, "y": 25,
                 "duration": dur, "origin": origin(dst)},
                {"type": "pointerUp", "button": 0},
                {"type": "pointerMove", "x": 80, "y": 50,
                 "duration": 100, "origin": "pointer"}]))
            events = js("return window.ev") or []
            types = [e[0] for e in events]
            check(f"drag and drop duration {dur}",
                  len(types) >= 5 and types[1] == "dragstart"
                  and types[2] == "dragover"
                  and "dragenter" in types
                  and "dragleave" in types
                  and "drop" in types and "dragend" in types,
                  repr(events))

        # Inline element wrapping a block child has geometry.
        nav("<div style='margin-top:0.5px'>"
            "<a id='link' href='#'>"
            "<div style='width:32px;height:32px'></div></a></div>"
            "<script>window.coords=null;"
            "document.addEventListener('mousemove',"
            "e=>{window.coords={x:e.clientX,y:e.clientY}})"
            "</script>")
        rect = js("let e=document.getElementById('link');"
                  "let rects=[...e.getClientRects()];"
                  "return {n:rects.length,"
                  "first:rects[0]&&rects[0].toJSON(),"
                  "bcr:e.getBoundingClientRect().toJSON()}")
        check("inline-block child client rects",
              rect and rect["n"] >= 1
              and rect["first"]["width"] == 32
              and rect["first"]["height"] == 32
              and rect["bcr"]["width"] == 32,
              repr(rect))
        link = find("#link")
        act(ptr("m", "mouse", [
            {"type": "pointerMove", "x": 0, "y": 0,
             "origin": origin(link)}]))
        coords = js("return window.coords")
        check("pointer move to inline element centre",
              coords and abs(coords["x"] - 24) <= 1
              and abs(coords["y"] - 24) <= 1,
              repr(coords))

        # Wheel in an iframe: the frame document's linked
        # stylesheet loads, the scrollable element scrolls,
        # and a non-scrollable element chains to the document.
        navurl(web + "/outer.html")
        time.sleep(0.5)
        frame = find("#iframe")
        req("POST", f"/session/{sid}/frame",
            {"id": origin(frame)})
        target = find("#inner-scrollable")
        act({"actions": [{"type": "wheel", "id": "w", "actions": [
            {"type": "scroll", "x": 0, "y": 0, "deltaX": 65,
             "deltaY": 90, "origin": origin(target)}]}]})
        result = js("return {ev:window.ev,"
                    "sl:document.getElementById('inner-scrollable')"
                    ".scrollLeft,"
                    "st:document.getElementById('inner-scrollable')"
                    ".scrollTop}")
        check("wheel scrolls element in iframe",
              result and result["sl"] == 65
              and result["st"] == 90
              and result["ev"] and
              result["ev"][0][1] == "inner-scrollable-content",
              repr(result))
        navurl(web + "/outer.html")
        time.sleep(0.5)
        frame = find("#iframe")
        req("POST", f"/session/{sid}/frame",
            {"id": origin(frame)})
        target = find("#inner-not-scrollable")
        act({"actions": [{"type": "wheel", "id": "w", "actions": [
            {"type": "scroll", "x": 0, "y": 0, "deltaX": 60,
             "deltaY": 85, "origin": origin(target)}]}]})
        result = js("return {sl:document.scrollingElement"
                    ".scrollLeft,st:document.scrollingElement"
                    ".scrollTop}")
        check("wheel chains from non-scrollable in iframe",
              result and result["sl"] == 60
              and result["st"] == 85,
              repr(result))
        req("POST", f"/session/{sid}/frame", {"id": None})

        # Link targets from a nested context.
        for tgt in ("_self", "_parent", "_top"):
            inner = (f"<a href='data:text/html,"
                     f"%3Cp%20id%3Dfoo%3Efoo%3C/p%3E' "
                     f"target='{tgt}'>click</a>")
            nav(f"<p id='outer'>outer</p>"
                f"<iframe id='f' srcdoc=\"{inner}\"></iframe>")
            time.sleep(0.3)
            frame = find("#f")
            req("POST", f"/session/{sid}/frame",
                {"id": origin(frame)})
            link = find("a")
            req("POST", f"/session/{sid}/element/{link}/click",
                {})
            time.sleep(0.3)
            if tgt == "_parent":
                req("POST", f"/session/{sid}/frame/parent", {})
            elif tgt == "_top":
                req("POST", f"/session/{sid}/frame",
                    {"id": None})
            found = js("return !!document.getElementById('foo')")
            if not found and tgt == "_self":
                # The frame document itself navigated.
                found = js(
                    "return document.body.innerHTML"
                    ".indexOf('foo') !== -1")
            check(f"nested link target {tgt}", bool(found),
                  repr(js("return document.body.innerHTML")))
            req("POST", f"/session/{sid}/frame", {"id": None})

        # javascript:window.close() link closes its window.
        req("POST", f"/session/{sid}/window/new",
            {"type": "tab"})
        handles = req("GET", f"/session/{sid}/window/handles")[1]["value"]
        req("POST", f"/session/{sid}/window",
            {"handle": handles[-1]})
        nav("<a href='javascript:window.close()'>Close me</a>")
        link = find("a")
        req("POST", f"/session/{sid}/element/{link}/click", {})
        time.sleep(0.3)
        after = req("GET", f"/session/{sid}/window/handles")[1]["value"]
        check("javascript:window.close() closes window",
              handles[-1] not in after, repr(after))
        req("POST", f"/session/{sid}/window",
            {"handle": handles[0]})

        # Navigation retains input state across back.
        navurl(web + "/form.html")
        link = find("a")
        req("POST", f"/session/{sid}/element/{link}/click", {})
        req("POST", f"/session/{sid}/back", {})
        check("navigation retains input state",
              js("return document.querySelector('input').checked")
              is True,
              repr(js("return document.body.innerHTML")))

        # Two single clicks in separate performs are not a
        # double click; a double click in one perform is.
        nav("<div id='outer' style='width:100px;height:50px'>"
            "</div><script>window.ev=[];"
            "['mousedown','mouseup','click','dblclick']"
            ".forEach(t=>outer.addEventListener(t,"
            "e=>ev.push([t,e.detail])))</script>")
        outer = find("#outer")
        click = [
            {"type": "pointerMove", "x": 0, "y": 0,
             "origin": origin(outer)},
            {"type": "pointerDown", "button": 0},
            {"type": "pointerUp", "button": 0}]
        act(ptr("m", "mouse", click))
        act(ptr("m", "mouse", click))
        events = js("return window.ev") or []
        check("no dblclick across performs",
              [e[0] for e in events] ==
              ["mousedown", "mouseup", "click",
               "mousedown", "mouseup", "click"],
              repr(events))
        act(ptr("m", "mouse", click + click[1:]))
        events = js("return window.ev") or []
        check("dblclick within one perform",
              events[-1][0] == "dblclick", repr(events))
    finally:
        proc.terminate()
        srv.shutdown()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"{passed}/{len(RESULTS)} passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
