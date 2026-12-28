#!/usr/bin/env python3
"""RAPIDON round-7 XPath test: full XPath 1.0 in document.evaluate
(axes, functions, union, parentheses, relative paths) plus invalid
XPath -> WebDriver `invalid selector` (prompt tasks 1 and 8).

Stdlib only. Spawns tests/testserver and rapidon-driver on loopback
ports, runs checks, prints PASS/FAIL per check and a summary, and
exits non-zero on any failure.

Run (from the RAPIDON root, after building release-dist):

    python3 tests/round7_xpath_test.py --driver ./target/release-dist/rapidon-driver
    python3 tests/round7_xpath_test.py ./target/release-dist/rapidon-driver

Environment: RAPIDON_DRIVER overrides the driver path.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TS_PORT = 18977
DR_PORT = 14477
BASE = f"http://127.0.0.1:{TS_PORT}"
DRIVER = f"http://127.0.0.1:{DR_PORT}"

RESULTS: list[tuple[str, bool, str]] = []

FIXTURE = """
<h1 id="title">Title</h1>
<div id="root">
  <ul id="x" class="list main">
    <li id="i1" class="item first" data-n="1">Alpha</li>
    <li id="i2" class="item" data-n="2">Beta</li>
    <li id="i3" class="item special" data-n="3">Gamma</li>
    <li id="i4" class="item" data-n="4">Delta</li>
    <li id="i5" class="item last" data-n="5">Epsilon</li>
  </ul>
  <p id="p1">Para <b id="b1">Bold</b> tail</p>
  <span id="xpath-target">Target</span><span id="after-target">After</span>
  <div id="inner"><span id="deep">Deep</span></div>
</div>
<div id="footer">Footer</div>
"""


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
    def __init__(self):
        caps = {"browserName": "rapidon",
                "rapidon:options": {"allowPrivateNetwork": True}}
        status, value = req("POST", "/session",
                            {"capabilities": {"alwaysMatch": caps}})
        assert status == 200, (status, value)
        self.id = value["value"]["sessionId"]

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

    def close(self):
        req("DELETE", f"/session/{self.id}")


def xpath_ids(s: Session, expr: str, context_js: str = "document"):
    """Snapshot ids (or nodeName when no id) for a node-set expression."""
    return s.js(
        "var r = document.evaluate(%s, %s, null, 7, null);"
        "var out = [];"
        "for (var i = 0; i < r.snapshotLength; i++) {"
        "  var n = r.snapshotItem(i);"
        "  out.push(n.nodeType === 1 ? (n.id || n.nodeName)"
        "           : n.nodeType + ':' + n.nodeValue);"
        "}"
        "return out;" % (json.dumps(expr), context_js))


def xpath_value(s: Session, expr: str, type_code: int,
                context_js: str = "document"):
    field = {1: "numberValue", 2: "stringValue", 3: "booleanValue"}[type_code]
    return s.js(
        "return document.evaluate(%s, %s, null, %d, null).%s;"
        % (json.dumps(expr), context_js, type_code, field))


def run_checks() -> None:
    s = Session()
    try:
        s.goto("/elements")
        s.js("document.body.innerHTML = %s;"
             "document.getElementById('root')"
             ".appendChild(document.createComment('note'));"
             % json.dumps(FIXTURE))

        li = ["i1", "i2", "i3", "i4", "i5"]
        cases = [
            # (expression, expected snapshot ids / node descriptors)
            ("//li", li),
            ("//li/following-sibling::li", ["i2", "i3", "i4", "i5"]),
            ("//li/..", ["x"]),
            ('//ul[@id="x"]/li', li),
            ("//li | //h1", ["title"] + li),
            ("(//li)[1]", ["i1"]),
            ("(//div)[1]", ["root"]),
            ("(//li)[last()]", ["i5"]),
            ("(//li)[position() > 3]", ["i4", "i5"]),
            ("//*[@id='xpath-target']/following-sibling::*[1]",
             ["after-target"]),
            ("//li[@id='i3']/preceding-sibling::li", ["i1", "i2"]),
            ("//li[@id='i3']/preceding-sibling::*[1]", ["i2"]),
            ("//li[@id='i1']/following-sibling::li[position() < 3]",
             ["i2", "i3"]),
            ("//span[@id='deep']/ancestor::div", ["root", "inner"]),
            ("//span[@id='deep']/ancestor-or-self::*",
             ["HTML", "BODY", "root", "inner", "deep"]),
            ("//ul[@id='x']/child::li[2]", ["i2"]),
            ("//div[@id='root']/descendant::li", li),
            ("//div[@id='root']/descendant-or-self::div",
             ["root", "inner"]),
            ("//div[@id='root']//span",
             ["xpath-target", "after-target", "deep"]),
            ("/html/body/div[@id='footer']", ["footer"]),
            ("//li[position() = last()]", ["i5"]),
            ("//li[last() - 1]", ["i4"]),
            ("//li[1]", ["i1"]),  # first li child of its parent
            ("//li[contains(@class, 'special')]", ["i3"]),
            ("//li[starts-with(text(), 'Al')]", ["i1"]),
            ("//li[normalize-space() = 'Beta']", ["i2"]),
            ("//li[@data-n > 3]", ["i4", "i5"]),
            ("//li[@data-n = '3' or @data-n = '5']", ["i3", "i5"]),
            ("//li[not(@class = 'item')]", ["i1", "i3", "i5"]),
            ("//li[@id='i2']/following::span[1]", ["xpath-target"]),
            ("//span[@id='deep']/preceding::li[1]", ["i5"]),
            ("//li/parent::ul", ["x"]),
            ("//li/self::li", li),
            ("//li/self::span", []),
            ("//li[contains(., 'amm')]", ["i3"]),
            ("//*[text() = 'Deep']", ["deep"]),
            ("//li[position() mod 2 = 1]", ["i1", "i3", "i5"]),
            ("//li[count(following-sibling::li) = 0]", ["i5"]),
            ("id('i3')", ["i3"]),
            ("//li[@id='i3'] | //li", li),  # union dedup + doc order
            ("//p[@id='p1']/text()", ["3:Para ", "3: tail"]),
            ("//p[@id='p1']/node()",
             ["3:Para ", "b1", "3: tail"]),
            ("//div[@id='root']/comment()", ["8:note"]),
            ("//ul[@id='x']/@id", ["2:x"]),
            ("//li[@id='i1']/attribute::data-n", ["2:1"]),
            ("//li[@id='i1']/@*", ["2:i1", "2:item first", "2:1"]),
        ]
        for expr, expected in cases:
            try:
                got = xpath_ids(s, expr)
            except Exception as e:  # driver-level error is a failure
                got = f"ERROR {e}"
            check(f"xpath {expr}", got == expected,
                  f"got {got!r} want {expected!r}")

        # Relative paths from an element context node.
        ul = "document.getElementById('x')"
        i3 = "document.getElementById('i3')"
        rel_cases = [
            ("./li", ul, li),
            ("li", ul, li),
            (".//li", "document.getElementById('root')", li),
            ("..", i3, ["x"]),
            ("../..", i3, ["root"]),
            ("./following-sibling::*[1]", i3, ["i4"]),
            (".", i3, ["i3"]),
        ]
        for expr, ctx, expected in rel_cases:
            try:
                got = xpath_ids(s, expr, ctx)
            except Exception as e:
                got = f"ERROR {e}"
            check(f"xpath relative {expr} from {ctx}", got == expected,
                  f"got {got!r} want {expected!r}")

        # Scalar results: count/string/number/boolean + string fns.
        scalars = [
            ("count(//li)", 1, 5),
            ("sum(//li/@data-n)", 1, 15),
            ("string-length('hello')", 1, 5),
            ("number('42') + 1", 1, 43),
            ("floor(3.7) + ceiling(3.2) + round(3.5)", 1, 11),
            ("string(//li[@id='i2'])", 2, "Beta"),
            ("name(//ul[@id='x'])", 2, "UL"),
            ("local-name(//ul[@id='x'])", 2, "ul"),
            ("substring('12345', 2, 3)", 2, "234"),
            ("substring-before('a-b', '-')", 2, "a"),
            ("substring-after('a-b', '-')", 2, "b"),
            ("translate('abc', 'ab', 'AB')", 2, "ABc"),
            ("concat('a', 'b', 'c')", 2, "abc"),
            ("normalize-space('  a   b  ')", 2, "a b"),
            ("boolean(//li)", 3, True),
            ("boolean(//li[@id='nope'])", 3, False),
            ("not(//li[@id='nope'])", 3, True),
            ("true()", 3, True),
            ("false()", 3, False),
        ]
        for expr, type_code, expected in scalars:
            try:
                got = xpath_value(s, expr, type_code)
            except Exception as e:
                got = f"ERROR {e}"
            check(f"xpath scalar {expr}", got == expected,
                  f"got {got!r} want {expected!r}")

        # ANY_TYPE resolves to the natural result type.
        any_types = s.js(
            "return ["
            " document.evaluate('count(//li)', document, null, 0, null).resultType,"
            " document.evaluate('//li', document, null, 0, null).resultType,"
            " document.evaluate('string(//li)', document, null, 0, null).resultType,"
            " document.evaluate('boolean(//li)', document, null, 0, null).resultType];")
        check("xpath ANY_TYPE result types", any_types == [1, 4, 2, 3],
              str(any_types))

        # Iterator + first-node result types.
        iterated = s.js(
            "var r = document.evaluate('//li', document, null, 5, null);"
            "var out = []; var n;"
            "while ((n = r.iterateNext()) !== null) out.push(n.id);"
            "return out;")
        check("xpath ordered iterator", iterated == li, str(iterated))
        first = s.js(
            "return document.evaluate('//li', document, null, 9, null)"
            ".singleNodeValue.id;")
        check("xpath FIRST_ORDERED_NODE_TYPE", first == "i1", str(first))

        # WebDriver find by xpath (document scope).
        status, value = s.cmd("POST", "/element",
                              {"using": "xpath",
                               "value": "//*[@id='xpath-target']"
                                        "/following-sibling::*[1]"})
        check("webdriver xpath following-sibling finds element",
              status == 200, str(value))
        if status == 200:
            eid = list(value.values())[0]
            text = s.ok("GET", f"/element/{eid}/text")
            check("webdriver xpath following-sibling is After",
                  text == "After", str(text))
        status, value = s.cmd("POST", "/elements",
                              {"using": "xpath", "value": "//li"})
        check("webdriver xpath //li finds 5",
              status == 200 and len(value) == 5, str(value))

        # WebDriver find by xpath from an element context.
        status, value = s.cmd("POST", "/element",
                              {"using": "xpath",
                               "value": "//li[@id='i3']"})
        assert status == 200, (status, value)
        i3_eid = list(value.values())[0]
        status, value = s.cmd("POST", f"/element/{i3_eid}/element",
                              {"using": "xpath", "value": "./.."})
        check("webdriver element xpath ./.. finds parent",
              status == 200, str(value))
        if status == 200:
            parent_eid = list(value.values())[0]
            attr = s.ok("GET", f"/element/{parent_eid}/attribute/id")
            check("webdriver element xpath ./.. is ul#x",
                  attr == "x", str(attr))
        status, value = s.cmd("POST", f"/element/{i3_eid}/element",
                              {"using": "xpath",
                               "value": "./following-sibling::*[1]"})
        check("webdriver element xpath following-sibling finds",
              status == 200, str(value))
        if status == 200:
            sib_eid = list(value.values())[0]
            text = s.ok("GET", f"/element/{sib_eid}/text")
            check("webdriver element xpath following-sibling is Delta",
                  text == "Delta", str(text))

        # Invalid XPath -> invalid selector (task 8), valid still works.
        for bad in ["//div[", "//*[", "a//", "//li[foo(]", ""]:
            status, value = s.cmd("POST", "/element",
                                  {"using": "xpath", "value": bad})
            check(f"webdriver invalid xpath {bad!r} -> invalid selector",
                  status == 400 and value.get("error") == "invalid selector",
                  f"status={status} value={value}")
        status, value = s.cmd("POST", "/element",
                              {"using": "xpath", "value": "//div"})
        check("webdriver valid xpath //div still works",
              status == 200, str(value))

        # createExpression + namespace resolver.
        created = s.js(
            "return document.createExpression("
            "  '//li[@id=\"i2\"]/following-sibling::li[1]')"
            ".evaluate(document, 7, null).snapshotItem(0).id;")
        check("xpath createExpression evaluate", created == "i3",
              str(created))
        prefixed = s.js(
            "return document.evaluate('//x:li', document,"
            "  function (p) { return p === 'x'"
            "    ? 'http://www.w3.org/1999/xhtml' : null; },"
            "  7, null).snapshotLength;")
        check("xpath prefixed name with resolver", prefixed == 5,
              str(prefixed))

        # //li[1] groups by parent (first li of EACH list), unlike
        # (//li)[1] which is the first li in the document.
        s.js("document.getElementById('footer').innerHTML ="
             " '<ul id=\"y\"><li id=\"j1\">One</li>"
             "<li id=\"j2\">Two</li></ul>';")
        check("xpath //li[1] is first li per parent",
              xpath_ids(s, "//li[1]") == ["i1", "j1"],
              str(xpath_ids(s, "//li[1]")))
        check("xpath (//li)[1] is first li in document",
              xpath_ids(s, "(//li)[1]") == ["i1"],
              str(xpath_ids(s, "(//li)[1]")))

        # document.evaluate itself throws on invalid syntax.
        thrown = s.js(
            "try { document.evaluate('//div[', document, null, 7, null);"
            " return 'no-throw'; }"
            "catch (e) { return e.name; }")
        check("document.evaluate invalid xpath throws SyntaxError",
              thrown == "SyntaxError", str(thrown))
    finally:
        s.close()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--driver", default=None)
    parser.add_argument("driver_pos", nargs="?", default=None)
    args = parser.parse_args()
    driver_path = (args.driver or args.driver_pos
                   or os.environ.get("RAPIDON_DRIVER")
                   or os.path.join(ROOT, "target/release-dist/rapidon-driver"))

    testserver = subprocess.Popen(
        [sys.executable, os.path.join(ROOT, "tests/testserver/server.py"),
         "--port", str(TS_PORT)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    driver = subprocess.Popen(
        [driver_path, "--port", str(DR_PORT), "--allow-private-network"],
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


if __name__ == "__main__":
    raise SystemExit(main())
