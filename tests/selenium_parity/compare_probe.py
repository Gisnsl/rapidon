#!/usr/bin/env python3
"""LOCAL SUBSTITUTE for the missing original compare_probe.py.

The original compared RAPIDON against a live Chrome (22 checks, 16/22
matching at prompt time). That file never arrived and no Chrome run is
claimed here. This substitute runs the same *documented* Chrome-expected
values from the v2 prompt's task 1-10 evidence sections against
RAPIDON and reports match/mismatch per check — 22 checks, expected
values copied from the prompt, not measured from Chrome in this run.

    RAPIDON_DRIVER_PATH=./target/release-dist/rapidon-driver \
        python3 tests/selenium_parity/compare_probe.py
"""
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from _common import Checks, Harness  # noqa: E402

from selenium import webdriver  # noqa: E402
from selenium.common.exceptions import InvalidSelectorException  # noqa: E402
from selenium.webdriver.chrome.options import Options as ChromeOptions  # noqa: E402
from selenium.webdriver.common.by import By  # noqa: E402
from selenium.webdriver.common.keys import Keys  # noqa: E402
from selenium.webdriver.support.ui import Select  # noqa: E402


def main():
    c = Checks("compare_probe (local substitute, Chrome values from prompt)")
    with Harness() as h:
        d = webdriver.Remote(command_executor=h.driver_url,
                             options=ChromeOptions())
        try:
            run(c, h, d)
        finally:
            d.quit()
    return c.summary()


def run(c, h, d):
    d.get(h.base + "/list")
    # Task 1 evidence: Chrome returns these; RAPIDON returned 0.
    ev = lambda expr, typ=7: d.execute_script(  # noqa: E731
        "return document.evaluate(arguments[0], document, null,"
        " arguments[1], null).snapshotLength", expr, typ)
    c.check("Chrome: //li/following-sibling::li snapshotLength == 4",
            lambda: ev("//li/following-sibling::li") == 4)
    c.check("Chrome: //li/.. snapshotLength == 1",
            lambda: ev("//li/..") == 1)
    c.check("Chrome: //ul[@id='x']/li snapshotLength == 5",
            lambda: ev("//ul[@id='x']/li") == 5)
    c.check("Chrome: //li | //h1 snapshotLength == 6",
            lambda: ev("//li | //h1") == 6)
    c.check("Chrome: count(//li) numberValue == 5",
            lambda: d.execute_script(
                "return document.evaluate('count(//li)', document, null,"
                " 1, null).numberValue") == 5)
    c.check("Chrome: (//div)[1] snapshotLength == 1",
            lambda: ev("(//div)[1]") == 1)
    c.check("Chrome: //*[@id='xpath-target']/following-sibling::*[1] == 1",
            lambda: len(d.find_elements(
                By.XPATH,
                "//*[@id='xpath-target']/following-sibling::*[1]")) == 1)
    # Task 8 evidence: Chrome raises InvalidSelectorException.
    for bad in ("//div[", "//*[", "a//"):
        c.check(f"Chrome: find {bad!r} -> InvalidSelectorException",
                lambda b=bad: _raises(
                    InvalidSelectorException,
                    lambda: d.find_element(By.XPATH, b)))
    # Task 2 evidence: Chrome option display block, Select works.
    d.get(h.base + "/form")
    select = Select(d.find_element(By.ID, "color"))
    c.check("Chrome: option display == 'block'",
            lambda: select.options[0].value_of_css_property("display")
            == "block")
    c.check("Chrome: option is_displayed and clickable agree",
            lambda: select.options[0].is_displayed() is True)

    def by_text():
        select.select_by_visible_text("Red")
        return select.first_selected_option.text == "Red"
    c.check("Chrome: select_by_visible_text('Red') works", by_text)

    def by_index():
        select.select_by_index(0)
        return select.first_selected_option.text == "Red"
    c.check("Chrome: select_by_index(0) works", by_index)

    def by_value():
        select.select_by_value("blue")
        return select.first_selected_option.text == "Blue"
    c.check("Chrome: select_by_value('blue') works", by_value)
    # Task 3 evidence: Chrome Ctrl+A then Z -> "Z".
    text1 = d.find_element(By.ID, "text1")
    text1.clear()
    text1.send_keys("abcdef")
    text1.send_keys(Keys.CONTROL, "a")
    text1.send_keys("Z")
    c.check("Chrome: Ctrl+A then Z -> value 'Z'",
            lambda: text1.get_property("value") == "Z")
    text1.clear()
    text1.send_keys("abcdef")
    text1.send_keys(Keys.CONTROL, "a")
    text1.send_keys(Keys.BACKSPACE)
    c.check("Chrome: Ctrl+A then Backspace -> value ''",
            lambda: text1.get_property("value") == "")
    # Task 4 evidence: Chrome opens file://, title 'Local File'.
    with tempfile.TemporaryDirectory() as tmp:
        local = Path(tmp) / "local.html"
        local.write_text("<!doctype html><title>Local File</title><h1>x</h1>")
        d.get(local.as_uri())
        c.check("Chrome: file:// title == 'Local File'",
                lambda: d.title == "Local File")
    # Task 6 evidence: Chrome execute_cdp_cmd works.
    c.check("Chrome: execute_cdp_cmd Runtime.evaluate 1+1 == 2",
            lambda: d.execute_cdp_cmd(
                "Runtime.evaluate",
                {"expression": "1+1", "returnByValue": True}
            )["result"]["value"] == 2)
    c.check("Chrome: execute_cdp_cmd Page.getLayoutMetrics non-empty",
            lambda: bool(d.execute_cdp_cmd("Page.getLayoutMetrics", {})))
    # Task 5/9 evidence: endpoints exist (200), not 404 unknown command.
    d.get(h.base + "/form")
    user = d.find_element(By.ID, "user")
    status, _, _ = h.raw(
        "POST", f"/session/{d.session_id}/element/{user.id}/submit", {})
    c.check("ChromeDriver: POST element/submit -> 200",
            lambda: status == 200)
    status, _, _ = h.raw("GET", "/wd/hub/status")
    c.check("Selenium 3/Grid: GET /wd/hub/status -> 200",
            lambda: status == 200)


def _raises(exc_type, fn):
    try:
        fn()
    except exc_type:
        return True
    return False


if __name__ == "__main__":
    sys.exit(main())
