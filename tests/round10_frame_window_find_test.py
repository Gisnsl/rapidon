#!/usr/bin/env python3
"""Round 10 frame/window/find regression checks.

    python3 tests/round10_frame_window_find_test.py [path-to-rapidon-driver]

Each check pins a WPT Classic failure from the round9 raw run
(docs/wpt-raw-2026-12-28-round9, render classic 3861/3954):
switch_to_frame / switch_to_parent_frame / new_window / back /
forward / find_element family / get_element_tag_name. They fail on
the round9 binary and pass once the cluster is fixed. The
www.<IPv4> host checks are reported separately (WHATWG URL rejects
a host ending in a number that is not a valid IPv4 address; the WPT
harness produces www.127.0.0.2 by substituting an IP for a domain),
so they do not gate the exit code.
"""
import base64
import json
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIVER = sys.argv[1] if len(sys.argv) > 1 else str(
    ROOT / "target" / "round9-verify" / "rapidon-driver-render")
EL = "element-6066-11e4-a52e-4f735466cecf"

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


PAGES = {}


def page(path, body, ctype="text/html"):
    PAGES[path] = (body.encode(), ctype)


page("/frame1", "<p>frame 1</p>")
page("/frame2", "<p>frame 2</p>")
page("/inserted", "<p>inserted</p>")
page("/frag", "<p>frame</p>")
page("/xhtml", """<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>x</title></head><body><a href="#" id="linkText">full link text</a></body></html>""",
     "application/xhtml+xml")
page("/xmlsvg", """<?xml version="1.0" encoding="UTF-8"?>
<root xmlns:SvG="http://www.w3.org/2000/svg"><SvG:linearGradient/></root>""",
     "text/xml")
page("/slowframe", "<p id=delete>slow</p>")


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?")[0].split("#")[0]
        if path == "/slowframe":
            time.sleep(2)
        body, ctype = PAGES.get(path, (b"not found", "text/plain"))
        self.send_response(200 if path in PAGES else 404)
        self.send_header("Content-Type", ctype + "; charset=UTF-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    srv = ThreadingHTTPServer(("0.0.0.0", 0), Handler)
    sport = srv.server_address[1]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{sport}"
    alt = f"http://127.0.0.2:{sport}"
    wwwalt = f"http://www.127.0.0.2:{sport}"
    page("/topfrag", f"<iframe src='{base}/frag'></iframe>")
    page("/topins", f"<iframe id=a src='{base}/frame1'></iframe>")
    page("/altmid", f"<iframe src='{wwwalt}/frame1'></iframe>")
    page("/topwww", f"<iframe src='{alt}/altmid'></iframe>")
    # The same nested cross-origin shape with real hostnames, as
    # upstream WPT serves it (www.alt.<domain>): the www label
    # must survive in document.location.href.
    named_alt = f"http://alt.test:{sport}"
    named_www = f"http://www.alt.test:{sport}"
    page("/namedmid", f"<iframe src='{named_www}/frame1'></iframe>")
    page("/topnamed", f"<iframe src='{named_alt}/namedmid'></iframe>")

    port = free_port()
    api = f"http://127.0.0.1:{port}"
    env = dict(os.environ)
    env["RAPIDON_HOST_RESOLVER_RULES"] = (
        "MAP alt.test 127.0.0.2,MAP www.alt.test 127.0.0.2")
    proc = subprocess.Popen(
        [DRIVER, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)

    def req(method, path, body=None):
        request = urllib.request.Request(
            api + path, method=method,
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
                         {"capabilities": {"alwaysMatch": {
                             "acceptInsecureCerts": True}}})
        sid = session["value"]["sessionId"]

        def nav(url):
            return req("POST", f"/session/{sid}/url", {"url": url})[0]

        def data(html):
            return "data:text/html;base64," + base64.b64encode(
                html.encode()).decode()

        def js(script, args=None):
            status, value = req(
                "POST", f"/session/{sid}/execute/sync",
                {"script": script, "args": args or []})
            return status, value.get("value")

        def find(using, value, scope=None):
            path = (f"/session/{sid}/element" if scope is None
                    else f"/session/{sid}/element/{scope}/element")
            status, payload = req("POST", path,
                                  {"using": using, "value": value})
            eid = None
            if status == 200 and isinstance(payload.get("value"), dict):
                eid = list(payload["value"].values())[0]
            return status, eid

        def finds(using, value, scope=None):
            path = (f"/session/{sid}/elements" if scope is None
                    else f"/session/{sid}/element/{scope}/elements")
            status, payload = req("POST", path,
                                  {"using": using, "value": value})
            return status, payload.get("value") or []

        def switch_frame(eid):
            return req("POST", f"/session/{sid}/frame",
                       {"id": {EL: eid}})[0]

        def parent():
            return req("POST", f"/session/{sid}/frame/parent", {})[0]

        # --- find_element family: XHTML XPath name() ---
        nav(base + "/xhtml")
        status, _ = find("xpath", "//*[name()='a']")
        check("xhtml find_element xpath name()='a'", status == 200,
              f"status={status}")
        status, found = finds("xpath", "//*[name()='a']")
        check("xhtml find_elements xpath name()='a'",
              status == 200 and len(found) == 1,
              f"status={status} n={len(found)}")
        _, body_id = find("css selector", "body")
        status, _ = find("xpath", "//*[name()='a']", scope=body_id)
        check("xhtml find_element_from_element xpath name()='a'",
              status == 200, f"status={status}")
        status, found = finds("xpath", "//*[name()='a']", scope=body_id)
        check("xhtml find_elements_from_element xpath name()='a'",
              status == 200 and len(found) == 1,
              f"status={status} n={len(found)}")

        # --- get_element_tag_name: XML namespace prefix ---
        nav(base + "/xmlsvg")
        status, eid = find("css selector", "linearGradient")
        tag = None
        if eid:
            tag = req("GET", f"/session/{sid}/element/{eid}/name")[1].get("value")
        check("xml find linearGradient + tag SvG:linearGradient",
              status == 200 and tag == "SvG:linearGradient",
              f"status={status} tag={tag!r}")

        # --- find_element modified builtins ---
        for mod in ("delete JSON.stringify",
                    "Array.prototype.toJSON = () => 'page'"):
            nav(data(f"<script>{mod}</script><p>foo</p>"))
            status, _ = find("css selector", "p")
            check(f"find with modified builtin [{mod}]", status == 200,
                  f"status={status}")

        # --- switch_to_frame invalid string id ---
        nav(data("<p>x</p>"))
        status, payload = req("POST", f"/session/{sid}/frame", {"id": "foo"})
        check("switch_to_frame string id is 400 invalid argument",
              status == 400
              and payload.get("value", {}).get("error") == "invalid argument",
              f"status={status} payload={payload}")

        # --- frameset <frame> switching ---
        nav(data(f"<frameset rows='*,*'><frame src='{base}/frame1'>"
                 f"<frame src='{base}/frame2'></frameset>"))
        status, frames = finds("css selector", "frame")
        texts = []
        if status == 200:
            for entry in frames:
                eid = list(entry.values())[0]
                if switch_frame(eid) == 200:
                    texts.append(js("return document.body.innerText")[1])
                    parent()
                else:
                    texts.append(None)
        check("frameset frame elements switch + text",
              texts == ["frame 1", "frame 2"], repr(texts))

        # --- append node from top document into iframe ---
        nav(data("<iframe srcdoc='<body><p>hello</p></body>'></iframe>"))
        status, value = js(
            "const iframe=document.getElementsByTagName('iframe')[0];"
            "const div=document.createElement('div');"
            "div.innerHTML='I am a div';"
            "iframe.contentWindow.document.body.appendChild(div);"
            "return iframe.contentWindow.document.body.innerHTML;")
        check("append top div into iframe document",
              status == 200 and value and "I am a div" in value,
              f"status={status} value={value!r}")
        _, frame_el = find("css selector", "iframe")
        switched = switch_frame(frame_el) if frame_el else 0
        found_status, div_id = find("css selector", "div")
        div_text = None
        if div_id:
            div_text = req(
                "GET", f"/session/{sid}/element/{div_id}/text")[1].get("value")
        check("appended div findable inside iframe",
              switched == 200 and found_status == 200
              and div_text == "I am a div",
              f"switch={switched} find={found_status} text={div_text!r}")
        parent()

        # --- slow-loading frame: switch then implicit find ---
        req("POST", f"/session/{sid}/timeouts", {"implicit": 5000})
        nav(data("<p>top</p>"))
        js("document.documentElement.innerHTML="
           f"\"<html><body><iframe src='{base}/slowframe'></iframe>"
           "</body></html>\"; return 1")
        _, frame_el = find("css selector", "iframe")
        switched = switch_frame(frame_el) if frame_el else 0
        found_status, _ = find("css selector", "#delete")
        check("switch to still-loading frame + implicit find",
              switched == 200 and found_status == 200,
              f"switch={switched} find={found_status}")
        parent()
        req("POST", f"/session/{sid}/timeouts", {"implicit": 0})

        # --- forward fragment navigation in iframe ---
        nav(base + "/topfrag")
        _, frame_el = find("css selector", "iframe")

        def frame_url(eid):
            if switch_frame(eid) != 200:
                return None
            url = js("return document.URL")[1]
            parent()
            return url

        js("arguments[0].src=arguments[1]",
           [{EL: frame_el}, base + "/frag#foo"])
        time.sleep(0.5)
        req("POST", f"/session/{sid}/back", {})
        time.sleep(0.3)
        after_back = frame_url(frame_el)
        req("POST", f"/session/{sid}/forward", {})
        time.sleep(0.3)
        after_forward = frame_url(frame_el)
        check("iframe fragment back/forward",
              after_back == base + "/frag"
              and after_forward == base + "/frag#foo",
              f"back={after_back!r} forward={after_forward!r}")

        # --- back after inserting an iframe before a navigated one ---
        nav(base + "/topins")
        _, frame_el = find("css selector", "#a")
        js("arguments[0].src=arguments[1]", [{EL: frame_el}, base + "/frame2"])
        time.sleep(0.5)
        _, inserted = js(
            "const f=document.createElement('iframe');"
            "f.src=arguments[0]; document.body.prepend(f); return f;",
            [base + "/inserted"])
        inserted_id = (list(inserted.values())[0]
                       if isinstance(inserted, dict) else None)
        inserted_url = None
        for _ in range(10):
            time.sleep(0.5)
            inserted_url = frame_url(inserted_id) if inserted_id else None
            if inserted_url == base + "/inserted":
                break
        req("POST", f"/session/{sid}/back", {})
        time.sleep(0.3)
        original_url = frame_url(frame_el)
        check("back after inserting iframe before navigated iframe",
              inserted_url == base + "/inserted"
              and original_url == base + "/frame1",
              f"inserted={inserted_url!r} original={original_url!r}")

        # --- new window/tab: first navigation replaces about:blank ---
        for kind in ("tab", "window"):
            nav(data("<p>orig</p>"))
            status, payload = req("POST", f"/session/{sid}/window/new",
                                  {"type": kind})
            handle = payload.get("value", {}).get("handle")
            req("POST", f"/session/{sid}/window", {"handle": handle})
            nav(base + "/frame1")
            hist = js("return history.length")[1]
            check(f"new {kind} first navigation replaces about:blank",
                  hist == 1, f"history.length={hist!r}")
            # contenteditable initial selection in the new context
            nav(data(
                "<div contenteditable>abc</div><script>"
                "const initial=document.querySelector('div');"
                "document.onselectionchange=()=>{"
                "const s=document.getSelection();"
                "initial.setAttribute('_focused',"
                " s.anchorNode==initial.firstChild);};" 
                "initial.focus();</script>"))
            time.sleep(0.5)
            focused = js(
                "return document.querySelector('div')"
                ".getAttribute('_focused')")[1]
            check(f"new {kind} contenteditable initial selection",
                  focused == "true", f"_focused={focused!r}")
            req("DELETE", f"/session/{sid}/window")
            handles = req("GET", f"/session/{sid}/window/handles")[1]["value"]
            req("POST", f"/session/{sid}/window", {"handle": handles[0]})

        # --- www subdomain nested cross-origin, named hosts ---
        nav(base + "/topnamed")
        _, frame_el = find("css selector", "iframe")
        switched = switch_frame(frame_el) if frame_el else 0
        _, inner_el = find("css selector", "iframe")
        switched2 = switch_frame(inner_el) if inner_el else 0
        loc2 = js("return document.location.href")[1] if switched2 == 200 else None
        parent_status = parent() if switched2 == 200 else 0
        loc_parent = (js("return document.location.href")[1]
                      if parent_status == 200 else None)
        check("nested www subdomain frame + parent location",
              switched == 200 and switched2 == 200
              and loc2 == named_www + "/frame1"
              and loc_parent == named_alt + "/namedmid",
              f"switch={switched}/{switched2} loc2={loc2!r} "
              f"parent={loc_parent!r}")
        parent()

        # --- frame navigation in a fresh window must not starve ---
        # The initial about:blank realm makes switch succeed while
        # src loads; polling switch/document.URL/parent must still
        # let the fetch commit (WPT back/forward iframe shape).
        status, payload = req("POST", f"/session/{sid}/window/new",
                              {"type": "tab"})
        handle = payload.get("value", {}).get("handle")
        req("POST", f"/session/{sid}/window", {"handle": handle})
        nav(base + "/topins")
        _, fresh_frame = find("css selector", "#a")
        js("arguments[0].src=arguments[1]",
           [{EL: fresh_frame}, base + "/frame2"])
        fresh_url = None
        for _ in range(20):
            fresh_url = frame_url(fresh_frame)
            if fresh_url == base + "/frame2":
                break
            time.sleep(0.1)
        check("frame navigation in fresh window commits",
              fresh_url == base + "/frame2", f"url={fresh_url!r}")
        req("DELETE", f"/session/{sid}/window")
        handles = req("GET", f"/session/{sid}/window/handles")[1]["value"]
        req("POST", f"/session/{sid}/window", {"handle": handles[0]})

        # --- www.<IPv4> nested cross-origin (reported, not gating) ---
        nav(base + "/topwww")
        _, frame_el = find("css selector", "iframe")
        switched = switch_frame(frame_el) if frame_el else 0
        loc1 = js("return document.location.href")[1] if switched == 200 else None
        _, inner_el = find("css selector", "iframe")
        switched2 = switch_frame(inner_el) if inner_el else 0
        loc2 = js("return document.location.href")[1] if switched2 == 200 else None
        print(f"INFO www-host nested: switch1={switched} loc1={loc1!r} "
              f"switch2={switched2} loc2={loc2!r} "
              f"expected loc2={wwwalt + '/frame1'!r}")
        if switched2 == 200:
            parent()
            loc_parent = js("return document.location.href")[1]
            print(f"INFO www-host parent after switch: {loc_parent!r} "
                  f"expected {alt + '/altmid'!r}")
            parent()
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
        srv.shutdown()

    failed = [name for name, ok in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} checks passed")
    if failed:
        print("failed:", "; ".join(failed))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
