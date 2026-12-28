#!/usr/bin/env python3
"""Round 7 regression checks: Selenium Select + Ctrl+A editing.

1. `<option>` behaves as in Chrome: computed `display: block`,
   `is_displayed()` agrees with clickability, clicking an option
   updates `selected` and fires `input`/`change` on the `<select>`,
   and `Select.select_by_visible_text` / `select_by_index` /
   `select_by_value` / `options` / `first_selected_option` all work.
2. Ctrl+A then typing replaces the selection; Ctrl+A then
   Backspace/Delete clears it; Ctrl+A then Ctrl+C copies it all.

    cargo build --profile release-dist -p rapidon-webdriver
    PYTHONPATH=<selenium-4.55 site-packages> \
        ~/workspace/tools/python-standalone/bin/python3.12 \
        tests/round7_select_ctrl_test.py [path-to-rapidon-driver]

(Needs a Python with the full stdlib: `http.server`, `urllib`.)

Self-contained: starts the driver and a fixture HTTP server on
free ports. PASS/FAIL per check, non-zero exit on any failure.
"""
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

try:
    from selenium import webdriver
    from selenium.webdriver.chrome.options import Options as ChromeOptions
    from selenium.webdriver.common.by import By
    from selenium.webdriver.common.keys import Keys
    from selenium.webdriver.support.ui import Select
except ModuleNotFoundError:
    # Selenium is not a RAPIDON dependency; fall back to the local
    # harness venv used for the measured compatibility checks.
    fallback = (Path.home() / "workspace" / "chromium-termux" /
                "harness" / "selenium-venv" / "lib" / "python3.12" /
                "site-packages")
    if not fallback.is_dir():
        raise
    sys.path.insert(0, str(fallback))
    from selenium import webdriver
    from selenium.webdriver.chrome.options import Options as ChromeOptions
    from selenium.webdriver.common.by import By
    from selenium.webdriver.common.keys import Keys
    from selenium.webdriver.support.ui import Select

ROOT = Path(__file__).resolve().parents[1]
RESULTS = []


def check(name, condition, detail=""):
    RESULTS.append((name, bool(condition), detail))
    print(f"{'PASS' if condition else 'FAIL'} {name} "
          f"{detail if not condition else ''}")
    return bool(condition)


PAGE = """<!doctype html><title>round7</title>
<select id="color">
  <option value="red">Red</option>
  <option value="green" selected>Green</option>
  <option value="blue">Blue</option>
</select>
<select id="multi" multiple>
  <option value="a">Alpha</option>
  <option value="b">Beta</option>
  <option value="c">Gamma</option>
</select>
<input id="name" type="text">
<textarea id="notes"></textarea>
<script>
window.__selectEvents = [];
window.__copyEvents = 0;
const color = document.getElementById('color');
for (const type of ['input', 'change']) {
  color.addEventListener(type, () => {
    window.__selectEvents.push(type + ':' + color.value);
  });
}
document.getElementById('name').addEventListener('copy', () => {
  window.__copyEvents += 1;
});
</script>"""


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = PAGE.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def attempt(name, fn):
    """Run one scenario; an exception is a FAIL, never a crash."""
    try:
        detail = fn()
    except Exception as exc:  # noqa: BLE001 - report literal error
        check(name, False, f"{type(exc).__name__}: {exc}")
        return None
    check(name, True, detail or "")
    return detail


def main():
    driver_path = sys.argv[1] if len(sys.argv) > 1 else str(
        ROOT / "target" / "release-dist" / "rapidon-driver")
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    page_url = f"http://127.0.0.1:{server.server_address[1]}/"

    port = free_port()
    proc = subprocess.Popen(
        [driver_path, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    driver = None
    try:
        deadline = time.time() + 30
        while True:
            try:
                with urllib.request.urlopen(
                        f"http://127.0.0.1:{port}/status", timeout=2) as r:
                    if r.status == 200:
                        break
            except Exception:
                if time.time() > deadline:
                    raise RuntimeError("driver did not start")
                time.sleep(0.2)

        options = ChromeOptions()
        driver = webdriver.Remote(
            command_executor=f"http://127.0.0.1:{port}", options=options)
        driver.get(page_url)

        # ---- Task 2: Select -------------------------------------
        sel_el = driver.find_element(By.ID, "color")
        select = Select(sel_el)
        opts = select.options
        check("Select.options lists 3 options", len(opts) == 3,
              f"got {len(opts)}")
        check("first_selected_option is Green",
              select.first_selected_option.text == "Green",
              f"got {select.first_selected_option.text!r}")

        red = opts[0]
        css_display = red.value_of_css_property("display")
        check("option value_of_css_property('display') == 'block'",
              css_display == "block", f"got {css_display!r}")
        js_display = driver.execute_script(
            "return getComputedStyle(arguments[0]).display;", red)
        check("option getComputedStyle display == 'block'",
              js_display == "block", f"got {js_display!r}")
        check("option is_displayed() is True", red.is_displayed() is True,
              f"got {red.is_displayed()!r}")

        def click_blue():
            driver.execute_script("window.__selectEvents = [];")
            opts[2].click()
            assert opts[2].is_selected(), "Blue not selected after click"
            assert not opts[1].is_selected(), "Green still selected"
            assert sel_el.get_attribute("value") == "blue", \
                f"select value {sel_el.get_attribute('value')!r}"
            events = driver.execute_script("return window.__selectEvents;")
            assert events == ["input:blue", "change:blue"], \
                f"events {events!r}"
        attempt("option.click() selects + fires input/change", click_blue)

        def by_visible_text():
            select.select_by_visible_text("Red")
            assert select.first_selected_option.text == "Red"
        attempt("Select.select_by_visible_text('Red')", by_visible_text)

        def by_index():
            # Blue is selected at this point (or Green if the click
            # check above failed); index 0 is never pre-selected, so
            # this always exercises a real option click.
            select.select_by_index(0)
            assert select.first_selected_option.text == "Red"
        attempt("Select.select_by_index(0)", by_index)

        def by_value():
            select.select_by_value("blue")
            assert select.first_selected_option.get_attribute("value") \
                == "blue"
        attempt("Select.select_by_value('blue')", by_value)

        def multi_toggle():
            multi = Select(driver.find_element(By.ID, "multi"))
            multi.select_by_value("a")
            multi.select_by_value("c")
            chosen = [o.get_attribute("value")
                      for o in multi.all_selected_options]
            assert chosen == ["a", "c"], f"chosen {chosen!r}"
            multi.deselect_by_value("a")
            chosen = [o.get_attribute("value")
                      for o in multi.all_selected_options]
            assert chosen == ["c"], f"after deselect {chosen!r}"
        attempt("multi-select select/deselect by value", multi_toggle)

        # ---- Task 3: Ctrl+A -------------------------------------
        box = driver.find_element(By.ID, "name")

        def ctrl_a_type():
            box.clear()
            box.send_keys("abcdef")
            box.send_keys(Keys.CONTROL, "a")
            sel = driver.execute_script(
                "const el = arguments[0];"
                "return [el.selectionStart, el.selectionEnd];", box)
            assert sel == [0, 6], f"selection after Ctrl+A {sel!r}"
            box.send_keys("Z")
            value = box.get_attribute("value")
            assert value == "Z", f"value {value!r}"
        attempt("Ctrl+A then typing replaces selection", ctrl_a_type)

        def ctrl_a_backspace():
            box.clear()
            box.send_keys("abcdef")
            box.send_keys(Keys.CONTROL, "a")
            box.send_keys(Keys.BACKSPACE)
            value = box.get_attribute("value")
            assert value == "", f"value {value!r}"
        attempt("Ctrl+A then Backspace clears", ctrl_a_backspace)

        def ctrl_a_delete():
            box.clear()
            box.send_keys("abcdef")
            box.send_keys(Keys.CONTROL, "a")
            box.send_keys(Keys.DELETE)
            value = box.get_attribute("value")
            assert value == "", f"value {value!r}"
        attempt("Ctrl+A then Delete clears", ctrl_a_delete)

        def ctrl_a_copy():
            box.clear()
            box.send_keys("abcdef")
            driver.execute_script(
                "window.__copyEvents = 0;"
                "return navigator.clipboard.writeText('sentinel');")
            box.send_keys(Keys.CONTROL, "a")
            box.send_keys(Keys.CONTROL, "c")
            copied = driver.execute_async_script(
                "const cb = arguments[arguments.length - 1];"
                "navigator.clipboard.readText().then(cb, e => cb('ERR:' + e));")
            assert copied == "abcdef", f"clipboard {copied!r}"
            copies = driver.execute_script("return window.__copyEvents;")
            assert copies == 1, f"copy events {copies!r}"
            value = box.get_attribute("value")
            assert value == "abcdef", f"value changed {value!r}"
        attempt("Ctrl+A then Ctrl+C copies all", ctrl_a_copy)

        def ctrl_v_paste_and_ctrl_x_cut():
            # Found by the final-verification parity probe: Ctrl+C
            # copied but Ctrl+V pasted nothing. Paste must insert the
            # session clipboard at the caret (replacing a selection);
            # cut must copy + delete the selection.
            box.clear()
            box.send_keys("abcdef")
            box.send_keys(Keys.CONTROL, "a")
            box.send_keys(Keys.CONTROL, "c")
            box.clear()
            box.send_keys(Keys.CONTROL, "v")
            value = box.get_attribute("value")
            assert value == "abcdef", f"paste value {value!r}"
            box.send_keys(Keys.CONTROL, "a")
            box.send_keys(Keys.CONTROL, "x")
            value = box.get_attribute("value")
            assert value == "", f"cut value {value!r}"
            box.send_keys(Keys.CONTROL, "v")
            value = box.get_attribute("value")
            assert value == "abcdef", f"paste-after-cut {value!r}"
        attempt("Ctrl+V pastes, Ctrl+X cuts", ctrl_v_paste_and_ctrl_x_cut)

        def ctrl_a_textarea():
            notes = driver.find_element(By.ID, "notes")
            notes.clear()
            notes.send_keys("hello world")
            notes.send_keys(Keys.CONTROL, "a")
            notes.send_keys("bye")
            value = notes.get_attribute("value")
            assert value == "bye", f"value {value!r}"
        attempt("Ctrl+A then typing replaces in textarea",
                ctrl_a_textarea)

        def append_still_works():
            box.clear()
            box.send_keys("abc")
            box.send_keys("def")
            value = box.get_attribute("value")
            assert value == "abcdef", f"value {value!r}"
        attempt("plain send_keys still appends", append_still_works)
    finally:
        if driver is not None:
            try:
                driver.quit()
            except Exception:
                pass
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
        server.shutdown()

    passed = sum(1 for _, ok, _ in RESULTS if ok)
    print(f"{passed}/{len(RESULTS)} passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
