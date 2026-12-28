#!/usr/bin/env python3
"""Round 9 BiDi event-timeout regression checks.

Each check names a root cause from docs/round9-bidi-timeouts.md
that timed out in WPT final8 and must fail on the old binary /
pass on the new one:

  - script channel value is callable (script.message arrives)
  - buffered events: log before subscribe, and outside a
    narrow scope, delivered when a matching subscription is
    added later (not dropped at drain/baseline time)
  - script.realmDestroyed on navigate, realm generation
    advances, destroyed realm is the old one
  - log.entryAdded for load-time console calls, with real
    args and stackTrace; console.time/timeLog/countReset
    warn/info semantics
  - network.fetchError + beforeRequestSent for a failed
    fetch, attributed to the issuing tab under a scoped
    subscription; user-context network events harvested
  - redirect hops are separate observed exchanges
  - CORS preflight is an observed OPTIONS exchange

    cargo build --profile release-dist -p rapidon-webdriver
    ulimit -v unlimited
    python3 tests/round9_bidi_events_test.py \
        ./target/release-dist/rapidon-driver

Exit code is non-zero if any check fails.
"""
import json
import signal
import subprocess
import sys
import threading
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


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send(self, code, body=b"hello", extra=None):
        self.send_response(code)
        for key, value in (extra or []):
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/redirect":
            self._send(302, b"", [("Location", "/target")])
        elif path == "/cors":
            self._send(200, b"cors", [
                ("Access-Control-Allow-Origin", "*"),
                ("Access-Control-Allow-Methods", "PUT"),
                ("Access-Control-Allow-Headers", "x-test"),
            ])
        else:
            self._send(200, b"hello",
                       [("Access-Control-Allow-Origin", "*")])

    def do_OPTIONS(self):
        self._send(204, b"", [
            ("Access-Control-Allow-Origin", "*"),
            ("Access-Control-Allow-Methods", "PUT"),
            ("Access-Control-Allow-Headers", "x-test"),
        ])

    def do_PUT(self):
        self.do_GET()


def main():
    driver = sys.argv[1] if len(sys.argv) > 1 else \
        "./target/release-dist/rapidon-driver"
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    port = free_port()
    proc = subprocess.Popen(
        [driver, "--host", "127.0.0.1", "--port", str(port),
         "--allow-private-network"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        http = Http(f"http://127.0.0.1:{port}")
        for _ in range(100):
            try:
                status, _ = http("GET", "/status")
                if status == 200:
                    break
            except Exception:
                time.sleep(0.2)
        _, session = http("POST", "/session", {"capabilities": {
            "alwaysMatch": {"webSocketUrl": True}}})
        ws = Ws(session["value"]["capabilities"]["webSocketUrl"])

        def cmd(method, params=None):
            reply = ws.command(method, params or {})
            assert reply.get("type") == "success", (method, reply)
            return reply["result"]

        def drain(seconds=0.6):
            time.sleep(seconds)
            cmd("session.status")
            events, ws.events = ws.events, []
            return events

        top = cmd("browsingContext.getTree")["contexts"][0]["context"]
        cmd("browsingContext.navigate",
            {"context": top, "url": base + "/", "wait": "complete"})
        drain()

        # -- channel is callable -------------------------------------
        cmd("session.subscribe", {"events": ["script.message"]})
        result = cmd("script.callFunction", {
            "functionDeclaration":
                "(channel) => channel({'foo': 'bar'})",
            "arguments": [{"type": "channel",
                           "value": {"channel": "c1"}}],
            "awaitPromise": False,
            "target": {"context": top},
        })
        check("channel call does not throw",
              result.get("type") == "success", result)
        events = drain()
        messages = [e for e in events if e["method"] == "script.message"]
        check("script.message delivered with data",
              len(messages) == 1
              and messages[0]["params"]["channel"] == "c1"
              and messages[0]["params"]["data"]["type"] == "object",
              messages)

        # -- buffered log event (before subscribe) -------------------
        cmd("script.evaluate", {
            "expression": "console.log('buffered-before-subscribe')",
            "target": {"context": top}, "awaitPromise": False})
        drain()
        cmd("session.subscribe", {"events": ["log.entryAdded"]})
        events = drain()
        texts = [e["params"].get("text") for e in events
                 if e["method"] == "log.entryAdded"]
        check("buffered log delivered on subscribe",
              "buffered-before-subscribe" in texts, texts)

        # -- realmDestroyed + generation on navigate -----------------
        realms_before = cmd("script.getRealms",
                            {"context": top})["realms"]
        old_realm = realms_before[0]["realm"]
        cmd("session.subscribe",
            {"events": ["script.realmDestroyed",
                        "script.realmCreated"]})
        drain()
        cmd("browsingContext.navigate",
            {"context": top, "url": base + "/?two", "wait": "complete"})
        events = drain()
        destroyed = [e["params"] for e in events
                     if e["method"] == "script.realmDestroyed"]
        created = [e["params"] for e in events
                   if e["method"] == "script.realmCreated"
                   and e["params"].get("context") == top]
        check("realmDestroyed on navigate is the old realm",
              any(p.get("realm") == old_realm for p in destroyed),
              (old_realm, destroyed))
        check("realmCreated generation advances",
              bool(created)
              and created[-1]["realm"] != old_realm,
              (old_realm, created))
        order = [e["method"] for e in events
                 if e["method"] in ("script.realmDestroyed",
                                    "script.realmCreated")]
        check("destroyed before created",
              "script.realmDestroyed" in order
              and "script.realmCreated" in order
              and order.index("script.realmDestroyed")
              < len(order) - 1 - order[::-1].index(
                  "script.realmCreated"),
              order)

        # -- load-time log + args + stackTrace -----------------------
        page = ("data:text/html,<script>"
                "function foo(){console.warn('cheese', 42)}"
                "function bar(){foo()} bar();"
                "</script>hi")
        cmd("browsingContext.navigate",
            {"context": top, "url": page, "wait": "complete"})
        events = drain()
        logs = [e["params"] for e in events
                if e["method"] == "log.entryAdded"
                and e["params"].get("text", "").startswith("cheese")]
        check("load-time console captured", len(logs) == 1, logs)
        if logs:
            check("log args are real remote values",
                  logs[0].get("args") == [
                      {"type": "string", "value": "cheese"},
                      {"type": "number", "value": 42}],
                  logs[0].get("args"))
            frames = logs[0].get("stackTrace", {}).get("callFrames", [])
            check("log stackTrace names foo then bar",
                  [f["functionName"] for f in frames[:2]]
                  == ["foo", "bar"],
                  frames)

        # -- console timers/counters ---------------------------------
        cmd("browsingContext.navigate",
            {"context": top, "url": base + "/", "wait": "complete"})
        drain()
        cmd("script.evaluate", {
            "expression":
                "console.time('t1'); console.time('t1');"
                "console.timeLog('t1'); console.countReset('nope');",
            "target": {"context": top}, "awaitPromise": False})
        events = drain()
        logs = [(e["params"].get("level"), e["params"].get("text"))
                for e in events if e["method"] == "log.entryAdded"]
        check("duplicate timer warns",
              any(level == "warn" and "t1" in text
                  for level, text in logs), logs)
        check("timeLog reports elapsed ms",
              any(level == "info" and text.startswith("t1:")
                  and "ms" in text for level, text in logs), logs)
        check("countReset of unknown label warns",
              any(level == "warn" and "nope" in text
                  for level, text in logs), logs)

        # -- fetchError scoped to issuing tab ------------------------
        tab = cmd("browsingContext.create",
                  {"type": "tab"})["context"]
        cmd("browsingContext.navigate",
            {"context": tab, "url": base + "/", "wait": "complete"})
        drain()
        cmd("session.subscribe", {
            "events": ["network.beforeRequestSent",
                       "network.fetchError"],
            "contexts": [tab]})
        drain()
        cmd("script.evaluate", {
            "expression":
                "fetch('https://127.0.0.1:9/x')"
                ".then(r=>'ok').catch(e=>'err')",
            "target": {"context": tab}, "awaitPromise": True})
        events = drain(1.0)
        net = [(e["method"], e["params"].get("context"),
                e["params"]["request"]["url"]) for e in events
               if e["method"].startswith("network.")]
        check("failed fetch: beforeRequestSent for the tab",
              ("network.beforeRequestSent", tab,
               "https://127.0.0.1:9/x") in net, net)
        check("failed fetch: fetchError for the tab",
              ("network.fetchError", tab,
               "https://127.0.0.1:9/x") in net, net)

        # -- redirect hops are separate exchanges --------------------
        cmd("script.evaluate", {
            "expression": f"fetch('{base}/redirect')"
                          ".then(r=>r.text())",
            "target": {"context": tab}, "awaitPromise": True})
        events = drain(1.0)
        urls = [e["params"]["request"]["url"] for e in events
                if e["method"] == "network.beforeRequestSent"]
        check("redirect: both hops observed in order",
              urls == [base + "/redirect", base + "/target"], urls)

        # -- CORS preflight observed ---------------------------------
        # Cross-origin (localhost vs 127.0.0.1) so a real
        # preflight happens.
        cmd("script.evaluate", {
            "expression":
                f"fetch('{base.replace('127.0.0.1', 'localhost')}"
                "/cors', {method: 'PUT',"
                " headers: {'x-test': '1'}}).then(r=>r.text())",
            "target": {"context": tab}, "awaitPromise": True})
        events = drain(1.0)
        methods = [e["params"]["request"]["method"] for e in events
                   if e["method"] == "network.beforeRequestSent"]
        check("preflight OPTIONS then PUT observed",
              methods == ["OPTIONS", "PUT"], methods)

        # -- user-context network events harvested -------------------
        user_context = cmd("browser.createUserContext",
                           {})["userContext"]
        uc_tab = cmd("browsingContext.create", {
            "type": "tab", "userContext": user_context})["context"]
        cmd("browsingContext.navigate",
            {"context": uc_tab, "url": base + "/", "wait": "complete"})
        drain()
        cmd("session.subscribe", {
            "events": ["network.responseCompleted"],
            "userContexts": [user_context]})
        drain()
        cmd("script.evaluate", {
            "expression": f"fetch('{base}/uc').then(r=>r.text())",
            "target": {"context": uc_tab}, "awaitPromise": True})
        events = drain(1.0)
        done = [(e["params"].get("context"),
                 e["params"].get("userContext"),
                 e["params"]["request"]["url"]) for e in events
                if e["method"] == "network.responseCompleted"]
        check("user-context responseCompleted harvested",
              (uc_tab, user_context, base + "/uc") in done, done)
    finally:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.communicate(timeout=10)
        except Exception:
            proc.kill()
        server.shutdown()
    failed = [name for name, ok in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
