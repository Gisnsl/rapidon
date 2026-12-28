#!/usr/bin/env python3
"""LOCAL SUBSTITUTE for the missing original probe_selenium.py.

Written 2026-12-27 from the task 1-10 acceptance criteria in the v2
prompt (the original file never arrived; its 85/85 is NOT claimed
here). Real Selenium 4.55 client against rapidon-driver: XPath axes/
functions/union/parentheses/relative, invalid selector, Select,
Ctrl+A editing, file://, form submit, execute_cdp_cmd, ignored
chromeOptions, /wd/hub, plus the general Selenium surface the prompt
implies (navigation, find strategies, alerts, cookies, windows,
frames-free basics, screenshot on render).

    RAPIDON_DRIVER_PATH=./target/release-dist/rapidon-driver \
        python3 tests/selenium_parity/probe_selenium.py
"""
import os
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from _common import Checks, Harness  # noqa: E402

from selenium import webdriver  # noqa: E402
from selenium.common.exceptions import (  # noqa: E402
    InvalidSelectorException, NoSuchElementException)
from selenium.webdriver.chrome.options import Options as ChromeOptions  # noqa: E402
from selenium.webdriver.common.by import By  # noqa: E402
from selenium.webdriver.common.keys import Keys  # noqa: E402
from selenium.webdriver.support.ui import Select  # noqa: E402


def main():
    checks = Checks("probe_selenium (local substitute)")
    with Harness() as h:
        options = ChromeOptions()
        driver = webdriver.Remote(command_executor=h.driver_url,
                                  options=options)
        try:
            run(checks, h, driver)
        finally:
            driver.quit()
    return checks.summary()


def run(c, h, d):
    # --- session / capabilities (tasks 6, 7) ---
    c.check("session created, browserName rapidon (not chrome)",
            lambda: d.capabilities.get("browserName") == "rapidon")
    c.check("se:cdp advertised", lambda: bool(d.capabilities.get("se:cdp")))
    c.check("se:cdpVersion advertised with se:cdp",
            lambda: bool(d.capabilities.get("se:cdpVersion")))

    # --- navigation / basics ---
    c.check("get /list", lambda: d.get(h.base + "/list") is None)
    c.check("title", lambda: d.title == "List Page")
    c.check("current_url", lambda: d.current_url.endswith("/list"))
    c.check("page_source contains Alpha",
            lambda: "Alpha" in d.page_source)

    # --- find strategies ---
    c.check("find by id", lambda: d.find_element(By.ID, "i3").text == "Gamma")
    c.check("find by css", lambda: len(d.find_elements(
        By.CSS_SELECTOR, "li.item")) == 5)
    c.check("find by tag", lambda: len(d.find_elements(By.TAG_NAME, "li")) == 5)
    c.check("find by class", lambda: len(d.find_elements(
        By.CLASS_NAME, "item")) == 5)
    c.check("find by link text", lambda: d.find_element(
        By.LINK_TEXT, "Go Form") is not None)
    c.check("no such element raises", lambda: _raises(
        NoSuchElementException,
        lambda: d.find_element(By.ID, "missing-xyz")))

    # --- task 1: XPath ---
    xpath_cases = [
        ("//li", 5), ("//li/following-sibling::li", 4),
        ("//li/..", 1), ("//ul[@id='x']/li", 5),
        ("//li | //h1", 6), ("(//div)[1]", 1),
        ("//li[1]", 1), ("//li[last()]", 1), ("//li[position()=3]", 1),
        ("//li[contains(.,'amm')]", 1),
        ("//li[starts-with(.,'Al')]", 1),
        ("//li[@class='item special']", 1),
        ("//*[@id='xpath-target']/following-sibling::*[1]", 1),
        ("//span[@id='after-target']/preceding-sibling::span", 1),
        ("//li/ancestor::ul", 1), ("//li/parent::ul", 1),
        ("//ul/descendant::li", 5), ("//ul/child::li", 5),
        ("//h1/following::li", 5), ("//p/preceding::li", 5),
        ("//li[text()='Beta']", 1),
        ("//li[normalize-space()='Delta']", 1),
        ("//li[@id='i2' or @id='i4']", 2),
        ("//li[not(@class='item')]", 3),
    ]
    for expr, expected in xpath_cases:
        c.check(f"xpath {expr} -> {expected}",
                lambda e=expr, n=expected:
                len(d.find_elements(By.XPATH, e)) == n)
    c.check("xpath following-sibling finds After",
            lambda: d.find_element(
                By.XPATH,
                "//*[@id='xpath-target']/following-sibling::*[1]"
            ).text == "After")
    c.check("xpath count() via evaluate",
            lambda: d.execute_script(
                "return document.evaluate('count(//li)', document, null,"
                " 1, null).numberValue") == 5)
    c.check("xpath string() via evaluate",
            lambda: d.execute_script(
                "return document.evaluate('string(//li[2])', document,"
                " null, 2, null).stringValue") == "Beta")
    c.check("xpath boolean() via evaluate",
            lambda: d.execute_script(
                "return document.evaluate('boolean(//li)', document, null,"
                " 3, null).booleanValue") is True)
    li3 = d.find_element(By.ID, "i3")
    c.check("relative xpath ./.. from element",
            lambda: li3.find_element(By.XPATH, "./..").get_attribute("id")
            == "x")
    c.check("relative xpath ./following-sibling::*[1]",
            lambda: li3.find_element(
                By.XPATH, "./following-sibling::*[1]").text == "Delta")

    # --- task 8: invalid selector ---
    for bad in ("//div[", "//*[", "a//"):
        c.check(f"invalid xpath {bad!r} -> InvalidSelectorException",
                lambda b=bad: _raises(
                    InvalidSelectorException,
                    lambda: d.find_element(By.XPATH, b)))
    c.check("valid xpath still works after invalid ones",
            lambda: len(d.find_elements(By.XPATH, "//li")) == 5)
    c.check("invalid css -> InvalidSelectorException",
            lambda: _raises(InvalidSelectorException,
                            lambda: d.find_element(By.CSS_SELECTOR,
                                                   "div:bogus-pseudo")))

    # --- task 6: execute_cdp_cmd ---
    c.check("execute_cdp_cmd Page.getLayoutMetrics non-empty",
            lambda: bool(d.execute_cdp_cmd("Page.getLayoutMetrics", {})))
    c.check("execute_cdp_cmd Runtime.evaluate 1+1 == 2",
            lambda: d.execute_cdp_cmd(
                "Runtime.evaluate",
                {"expression": "1+1", "returnByValue": True}
            )["result"]["value"] == 2)

    def unknown_cdp():
        try:
            d.execute_cdp_cmd("Nope.nope", {})
        except Exception as exc:
            return "-32601" in str(exc)
        return False
    c.check("unknown CDP command -> error carrying -32601", unknown_cdp)

    # --- form page: Select (task 2), Ctrl+A (task 3), typing ---
    c.check("get /form", lambda: d.get(h.base + "/form") is None)
    sel = d.find_element(By.ID, "color")
    select = Select(sel)
    c.check("Select.options == 3", lambda: len(select.options) == 3)
    c.check("Select.first_selected_option Green",
            lambda: select.first_selected_option.text == "Green")
    c.check("option display block (Chrome parity)",
            lambda: select.options[0].value_of_css_property("display")
            == "block")
    c.check("option is_displayed True",
            lambda: select.options[0].is_displayed() is True)

    def by_text():
        select.select_by_visible_text("Red")
        return select.first_selected_option.text == "Red"
    c.check("Select.select_by_visible_text Red", by_text)

    def by_index():
        select.select_by_index(2)
        return select.first_selected_option.text == "Blue"
    c.check("Select.select_by_index 2", by_index)

    def by_value():
        select.select_by_value("green")
        return select.first_selected_option.text == "Green"
    c.check("Select.select_by_value green", by_value)
    c.check("select value property follows",
            lambda: sel.get_property("value") == "green")

    text1 = d.find_element(By.ID, "text1")
    text1.clear()
    text1.send_keys("abcdef")
    c.check("typing abcdef", lambda: text1.get_property("value") == "abcdef")
    text1.send_keys(Keys.CONTROL, "a")
    c.check("Ctrl+A selection [0,6]",
            lambda: d.execute_script(
                "var e=document.getElementById('text1');"
                "return [e.selectionStart, e.selectionEnd]") == [0, 6])
    text1.send_keys("Z")
    c.check("Ctrl+A then Z replaces -> 'Z' (task 3)",
            lambda: text1.get_property("value") == "Z")
    text1.clear()
    text1.send_keys("abcdef")
    text1.send_keys(Keys.CONTROL, "a")
    text1.send_keys(Keys.BACKSPACE)
    c.check("Ctrl+A then Backspace -> ''",
            lambda: text1.get_property("value") == "")
    text1.send_keys("hello")
    text1.send_keys(Keys.CONTROL, "a")
    text1.send_keys(Keys.CONTROL, "c")
    text1.clear()
    text1.send_keys(Keys.CONTROL, "v")
    c.check("Ctrl+A/C/V copies all",
            lambda: text1.get_property("value") == "hello")

    # --- interaction basics ---
    d.find_element(By.ID, "btn").click()
    c.check("button click updates DOM",
            lambda: d.find_element(By.ID, "out").text == "clicked")
    chk = d.find_element(By.ID, "chk")
    chk.click()
    c.check("checkbox selected after click", lambda: chk.is_selected())
    c.check("hidden element not displayed",
            lambda: d.find_element(By.ID, "hidden").is_displayed() is False)
    c.check("execute_script arithmetic",
            lambda: d.execute_script("return 6*7") == 42)
    c.check("execute_async_script callback",
            lambda: d.execute_async_script(
                "var cb=arguments[arguments.length-1]; cb(123)") == 123)

    # --- alerts ---
    d.find_element(By.ID, "alertbtn").click()
    alert = d.switch_to.alert
    c.check("alert text", lambda: alert.text == "hello-alert")
    alert.accept()
    c.check("alert accepted, page usable",
            lambda: d.execute_script("return 1") == 1)

    # --- cookies ---
    d.add_cookie({"name": "probe", "value": "yes"})
    c.check("cookie round-trip",
            lambda: d.get_cookie("probe")["value"] == "yes")
    d.delete_cookie("probe")
    c.check("cookie deleted", lambda: d.get_cookie("probe") is None)

    # --- task 5: element submit endpoint via raw HTTP ---
    d.get(h.base + "/form")
    user = d.find_element(By.ID, "user")
    user.send_keys("alice")
    status, body, _ = h.raw(
        "POST", f"/session/{d.session_id}/element/{user.id}/submit", {})
    c.check("POST element/submit -> 200 (task 5)", lambda: status == 200)
    c.check("submit landed on /protected",
            lambda: d.current_url.endswith("/protected")
            and d.title == "Protected")
    orphan = d.find_element(By.ID, "ok")
    status2, body2, _ = h.raw(
        "POST", f"/session/{d.session_id}/element/{orphan.id}/submit", {})
    c.check("submit with no form -> explicit W3C error",
            lambda: status2 >= 400
            and body2["value"]["error"] in ("no such element",
                                            "invalid element state"))

    # --- task 4: file:// ---
    with tempfile.TemporaryDirectory() as tmp:
        local = Path(tmp) / "local.html"
        local.write_text("<!doctype html><title>Local File</title>"
                         "<h1 id='lf'>Local</h1>")
        d.get(local.as_uri())
        c.check("file:// title == 'Local File' (task 4)",
                lambda: d.title == "Local File")
        c.check("file:// element findable",
                lambda: d.find_element(By.ID, "lf").text == "Local")
        c.check("file:// JS runs",
                lambda: d.execute_script("return document.title")
                == "Local File")
        c.check("file:// page_source",
                lambda: "Local" in d.page_source)

    # --- task 9: /wd/hub ---
    status, body, _ = h.raw("GET", "/wd/hub/status")
    c.check("GET /wd/hub/status -> 200 (task 9)", lambda: status == 200)
    status, body, _ = h.raw("GET", "/status")
    c.check("GET /status still 200", lambda: status == 200)

    # --- task 7: ignored chromeOptions, second session ---
    opts = ChromeOptions()
    # NB: add_experimental_option("extensions", [...]) is overwritten by
    # Selenium with []; add_encoded_extension is the real wire path.
    opts.add_encoded_extension("Zm9v")
    opts.add_experimental_option("prefs", {"some.unhonoured.pref": 1})
    d2 = webdriver.Remote(command_executor=h.driver_url, options=opts)
    try:
        ignored = d2.capabilities.get("rapidon:ignoredChromeOptions") or []
        c.check("extensions named in rapidon:ignoredChromeOptions",
                lambda: "extensions" in ignored)
        c.check("unhonoured prefs key named",
                lambda: any(str(i).startswith("prefs") for i in ignored))
    finally:
        d2.quit()

    # --- screenshot (render build; honest unsupported on norender) ---
    d.get(h.base + "/list")
    try:
        png = d.get_screenshot_as_png()
        c.check("screenshot PNG (render build)",
                lambda: png[:8] == b"\x89PNG\r\n\x1a\n" and len(png) > 100)
    except Exception as exc:
        c.check("screenshot honest unsupported (norender build)",
                lambda: "unsupported" in str(exc).lower()
                or "render feature" in str(exc).lower())


def _raises(exc_type, fn):
    try:
        fn()
    except exc_type:
        return True
    return False


if __name__ == "__main__":
    sys.exit(main())
