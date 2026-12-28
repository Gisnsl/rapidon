#!/usr/bin/env python3
"""LOCAL SUBSTITUTE for the missing original endpoint_probe.py.

Written 2026-12-27 from the v2 prompt: every probed W3C/Selenium
endpoint must answer 200 (not 404 unknown command), including
POST /session/{id}/element/{eid}/submit and
POST /session/{id}/goog/cdp/execute, plus /wd/hub-prefixed routes,
se:cdp/se:cdpVersion capabilities, rapidon:ignoredChromeOptions,
Cache-Control: no-cache on WebDriver responses, and the W3C
webSocketUrl shape (session id as last path segment). Raw HTTP only,
no Selenium client.

    RAPIDON_DRIVER_PATH=./target/release-dist/rapidon-driver \
        python3 tests/selenium_parity/endpoint_probe.py
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from _common import Checks, Harness  # noqa: E402

ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"


def main():
    c = Checks("endpoint_probe (local substitute)")
    with Harness() as h:
        run(c, h)
    return c.summary()


def run(c, h):
    def expect(name, method, path, body=None, status=200):
        got, payload, headers = h.raw(method, path, body)
        c.check(f"{method} {path} -> {status}",
                lambda: got == status)
        return got, payload, headers

    _, status_body, headers = expect("status", "GET", "/status")
    c.check("Cache-Control: no-cache on /status",
            lambda: headers.get("Cache-Control") == "no-cache")
    expect("wd/hub status", "GET", "/wd/hub/status")

    caps = {"capabilities": {"alwaysMatch": {
        "browserName": "chrome", "webSocketUrl": True,
        "goog:chromeOptions": {
            "extensions": ["Zm9v"],
            "prefs": {"some.unhonoured.pref": 1},
            "args": ["--some-unknown-arg"]}}}}
    _, created, _ = expect("create session", "POST", "/session", caps)
    value = created["value"]
    sid = value["sessionId"]
    session_caps = value["capabilities"]
    c.check("capabilities browserName rapidon",
            lambda: session_caps.get("browserName") == "rapidon")
    c.check("se:cdp present", lambda: bool(session_caps.get("se:cdp")))
    c.check("se:cdpVersion present with se:cdp",
            lambda: bool(session_caps.get("se:cdpVersion")))
    c.check("webSocketUrl last segment == session id (W3C/WPT shape)",
            lambda: str(session_caps.get("webSocketUrl", ""))
            .rstrip("/").rsplit("/", 1)[-1] == sid)
    ignored = session_caps.get("rapidon:ignoredChromeOptions") or []
    c.check("extensions in rapidon:ignoredChromeOptions",
            lambda: "extensions" in ignored)
    c.check("unhonoured prefs key in rapidon:ignoredChromeOptions",
            lambda: any(str(i).startswith("prefs") for i in ignored))

    base = f"/session/{sid}"
    expect("navigate", "POST", base + "/url", {"url": h.base + "/form"})
    _, title, _ = expect("title", "GET", base + "/title")
    c.check("title == Form Page", lambda: title["value"] == "Form Page")
    expect("current url", "GET", base + "/url")
    expect("source", "GET", base + "/source")
    _, found, _ = expect("find element", "POST", base + "/element",
                         {"using": "css selector", "value": "#user"})
    eid = found["value"][ELEMENT_KEY]
    expect("find elements", "POST", base + "/elements",
           {"using": "tag name", "value": "option"})
    expect("element text", "GET", f"{base}/element/{eid}/text")
    expect("element attribute", "GET",
           f"{base}/element/{eid}/attribute/id")
    expect("element property", "GET", f"{base}/element/{eid}/property/id")
    expect("element displayed", "GET", f"{base}/element/{eid}/displayed")
    expect("element enabled", "GET", f"{base}/element/{eid}/enabled")
    expect("element selected", "GET", f"{base}/element/{eid}/selected")
    expect("element name", "GET", f"{base}/element/{eid}/name")
    expect("element rect", "GET", f"{base}/element/{eid}/rect")
    expect("element css display", "GET",
           f"{base}/element/{eid}/css/display")
    expect("element value (type)", "POST", f"{base}/element/{eid}/value",
           {"text": "alice"})
    expect("element clear", "POST", f"{base}/element/{eid}/clear", {})
    expect("execute sync", "POST", base + "/execute/sync",
           {"script": "return 1+1", "args": []})
    expect("execute async", "POST", base + "/execute/async",
           {"script": "arguments[arguments.length-1](7)", "args": []})
    expect("window handle", "GET", base + "/window")
    expect("window handles", "GET", base + "/window/handles")
    expect("window rect", "GET", base + "/window/rect")
    expect("timeouts get", "GET", base + "/timeouts")
    expect("timeouts set", "POST", base + "/timeouts",
           {"implicit": 0, "pageLoad": 30000, "script": 30000})
    expect("cookies get", "GET", base + "/cookie")
    expect("cookie add", "POST", base + "/cookie",
           {"cookie": {"name": "ep", "value": "1"}})
    expect("cookie get one", "GET", base + "/cookie/ep")
    expect("cookie delete one", "DELETE", base + "/cookie/ep")
    expect("active element", "GET", base + "/element/active")
    expect("actions release", "DELETE", base + "/actions")

    # Task 6: goog/cdp/execute routes to the same session's CDP.
    _, cdp, _ = expect("goog/cdp/execute Runtime.evaluate", "POST",
                       base + "/goog/cdp/execute",
                       {"cmd": "Runtime.evaluate",
                        "params": {"expression": "1+1",
                                   "returnByValue": True}})
    c.check("goog/cdp/execute value result == 2",
            lambda: cdp["value"]["result"]["value"] == 2)
    _, cdp2, _ = expect("goog/cdp/execute Page.getLayoutMetrics", "POST",
                        base + "/goog/cdp/execute",
                        {"cmd": "Page.getLayoutMetrics", "params": {}})
    c.check("Page.getLayoutMetrics non-empty", lambda: bool(cdp2["value"]))
    got, payload, _ = h.raw("POST", base + "/goog/cdp/execute",
                            {"cmd": "Nope.nope", "params": {}})
    c.check("unknown CDP command -> explicit error with -32601",
            lambda: got >= 400 and "-32601" in str(payload))

    # Task 5: submit endpoint (was 404 unknown command).
    _, found, _ = expect("find user again", "POST", base + "/element",
                         {"using": "css selector", "value": "#user"})
    eid = found["value"][ELEMENT_KEY]
    expect("element submit", "POST", f"{base}/element/{eid}/submit", {})
    _, url_now, _ = expect("url after submit", "GET", base + "/url")
    c.check("submit landed on /protected",
            lambda: str(url_now["value"]).endswith("/protected"))

    # Task 9: /wd/hub prefix on session routes too.
    expect("wd/hub title", "GET", "/wd/hub" + base + "/title")
    _, hub_session, _ = expect(
        "wd/hub create session", "POST", "/wd/hub/session",
        {"capabilities": {"alwaysMatch": {"browserName": "rapidon"}}})
    hub_sid = hub_session["value"]["sessionId"]
    expect("wd/hub delete session", "DELETE", f"/wd/hub/session/{hub_sid}")

    # Screenshot: 200 on render, honest unsupported on norender.
    got, payload, _ = h.raw("GET", base + "/screenshot")
    c.check("screenshot 200 (render) or honest unsupported (norender)",
            lambda: got == 200 or "unsupported" in str(payload).lower())

    expect("back", "POST", base + "/back", {})
    expect("forward", "POST", base + "/forward", {})
    expect("refresh", "POST", base + "/refresh", {})
    expect("delete session", "DELETE", base)


if __name__ == "__main__":
    sys.exit(main())
