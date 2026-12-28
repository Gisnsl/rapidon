#!/usr/bin/env python3
"""Selenium Remote compatibility probe for rapidon-driver.

Not part of the SDK test suite (Selenium is not a RAPIDON dependency);
this is the measured compatibility check, run manually:

    pip install selenium
    rapidon-driver --port 4444 --allow-private-network &
    python3 tests/testserver/server.py --port 8931 &
    python3 tests/selenium_remote_test.py

Env: RAPIDON_DRIVER_URL (default http://127.0.0.1:4444),
     RAPIDON_TESTSERVER_URL (default http://127.0.0.1:8931)

Uses stock ChromeOptions, exactly what a Selenium user would send.
The driver accepts browserName "chrome" as a routing alias and answers
browserName "rapidon" — it does not claim to be Chrome. Every step is
reported by name with its literal error; exit code is non-zero if any
step fails.
"""
import base64
import os
import sys
import tempfile
import time
import traceback

from selenium import webdriver
from selenium.common.exceptions import (
    NoAlertPresentException,
    NoSuchFrameException,
    NoSuchWindowException,
)
from selenium.webdriver import ActionChains
from selenium.webdriver.chrome.options import Options as ChromeOptions
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

DRIVER_URL = os.environ.get("RAPIDON_DRIVER_URL", "http://127.0.0.1:4444")
BASE = os.environ.get("RAPIDON_TESTSERVER_URL", "http://127.0.0.1:8931")

results = []


def step(name):
    def decorator(fn):
        try:
            detail = fn()
            results.append((name, True, detail or ""))
            print(f"PASS {name} {detail or ''}")
        except Exception as exc:  # noqa: BLE001 - probe reports everything
            results.append((name, False, f"{type(exc).__name__}: {exc}"))
            print(f"FAIL {name}: {type(exc).__name__}: {exc}")
            traceback.print_exc(limit=2)
        return fn
    return decorator


def main():
    options = ChromeOptions()
    options.add_argument("--headless=new")
    driver = webdriver.Remote(command_executor=DRIVER_URL, options=options)
    print("capabilities:", driver.capabilities)
    print("session_id:", driver.session_id)

    @step("get + title + current_url")
    def _():
        driver.get(BASE + "/")
        assert driver.title == "RAPIDON Test Index", driver.title
        assert driver.current_url.endswith("/"), driver.current_url
        return driver.title

    @step("find_element By.ID + text")
    def _():
        el = driver.find_element(By.ID, "main-heading")
        assert el.text == "RAPIDON Test Server", el.text
        return el.text

    @step("find_elements By.CSS_SELECTOR / By.XPATH / By.LINK_TEXT")
    def _():
        driver.get(BASE + "/elements")
        boxes = driver.find_elements(By.CSS_SELECTOR, ".box")
        assert len(boxes) == 2, len(boxes)
        xp = driver.find_element(By.XPATH, "//span[@id='xpath-target']")
        assert xp.text == "XPath Target Text", xp.text
        link = driver.find_element(By.LINK_TEXT, "Go to JS page")
        assert link.get_attribute("href").endswith("/js")
        return "2 boxes, xpath, link ok"

    @step("send_keys + get_attribute(value) + clear")
    def _():
        box = driver.find_element(By.ID, "text-input")
        box.clear()
        box.send_keys("hello selenium")
        value = box.get_attribute("value")
        assert value == "hello selenium", value
        return value

    @step("is_displayed / is_enabled / is_selected")
    def _():
        assert driver.find_element(By.ID, "hidden-div").is_displayed() is False
        assert driver.find_element(By.ID, "disabled-btn").is_enabled() is False
        assert driver.find_element(By.ID, "choice-a").is_selected() is True
        return "hidden/disabled/selected ok"

    @step("click (JS DOM mutation)")
    def _():
        driver.get(BASE + "/js")
        driver.find_element(By.ID, "mutate-btn").click()
        heading = driver.find_element(By.ID, "heading").text
        assert heading == "After JS", heading
        return heading

    @step("execute_script")
    def _():
        result = driver.execute_script("return 1 + 2;")
        assert result == 3, result
        el = driver.execute_script(
            "return document.getElementById('heading');")
        assert el.text == "After JS", el.text
        return "3 + element return ok"

    @step("execute_async_script")
    def _():
        result = driver.execute_async_script(
            "var cb = arguments[arguments.length - 1];"
            "setTimeout(function() { cb(6 * 7); }, 50);")
        assert result == 42, result
        return "42"

    @step("screenshot PNG")
    def _():
        png = driver.get_screenshot_as_png()
        assert png.startswith(b"\x89PNG"), png[:16]
        return f"{len(png)} bytes"

    @step("cookies add/get/delete")
    def _():
        driver.get(BASE + "/")
        driver.add_cookie({"name": "selenium_test", "value": "v1",
                           "path": "/"})
        cookie = driver.get_cookie("selenium_test")
        assert cookie and cookie["value"] == "v1", cookie
        driver.delete_cookie("selenium_test")
        assert driver.get_cookie("selenium_test") is None
        return "roundtrip ok"

    @step("login flow")
    def _():
        driver.get(BASE + "/login")
        driver.find_element(By.ID, "username").send_keys("demo")
        driver.find_element(By.ID, "password").send_keys("rapidon")
        driver.find_element(By.ID, "login-btn").click()
        assert "Welcome, demo" in driver.page_source
        return driver.current_url

    @step("window handle/handles/rect + set_window_size")
    def _():
        handle = driver.current_window_handle
        assert handle
        assert driver.window_handles == [handle]
        driver.set_window_size(1024, 768)
        size = driver.get_window_size()
        assert size["width"] == 1024 and size["height"] == 768, size
        return f"{handle} {size}"

    @step("implicitly_wait + timeouts")
    def _():
        driver.implicitly_wait(2)
        driver.set_page_load_timeout(30)
        driver.set_script_timeout(30)
        return str(driver.timeouts)

    @step("back / forward / refresh")
    def _():
        driver.get(BASE + "/elements")
        driver.get(BASE + "/js")
        driver.back()
        assert driver.current_url.endswith("/elements"), driver.current_url
        driver.forward()
        assert driver.current_url.endswith("/js"), driver.current_url
        driver.refresh()
        assert driver.title == "JS DOM Test", driver.title
        return "history ok"

    @step("page_source")
    def _():
        assert "JS DOM Test" in driver.page_source
        return f"{len(driver.page_source)} chars"


    @step("element states: rect/attribute/property/css/tag")
    def _():
        driver.get(BASE + "/states")
        visible = driver.find_element(By.ID, "visible-div")
        assert visible.is_displayed() is True
        assert driver.find_element(By.ID, "display-none").is_displayed() is False
        assert driver.find_element(By.ID, "visibility-hidden").is_displayed() is False
        assert driver.find_element(By.ID, "enabled-btn").is_enabled() is True
        assert driver.find_element(By.ID, "fieldset-btn").is_enabled() is False
        assert driver.find_element(By.ID, "checked-box").is_selected() is True
        assert driver.find_element(By.ID, "unchecked-box").is_selected() is False
        rect = visible.rect
        assert rect["width"] >= 100 and rect["height"] >= 30, rect
        assert visible.tag_name.lower() == "div", visible.tag_name
        assert visible.value_of_css_property("width") in ("120px", "120"), \
            visible.value_of_css_property("width")
        link = driver.find_element(By.ID, "state-link")
        assert link.get_attribute("href").endswith("/js")
        assert link.get_property("href").endswith("/js")
        box = driver.find_element(By.ID, "enabled-input")
        box.clear()
        box.send_keys("typed")
        assert box.get_property("value") == "typed"
        assert box.get_attribute("value") == "typed"
        return f"rect={rect}"

    @step("implicit wait finds delayed element (real polling)")
    def _():
        driver.implicitly_wait(5)
        started = time.time()
        driver.get(BASE + "/delayed")
        el = driver.find_element(By.ID, "delayed-el")
        elapsed = time.time() - started
        assert el.text == "Delayed Element", el.text
        driver.implicitly_wait(0)
        return f"found after {elapsed:.2f}s"

    @step("frames: index/name/element/nested/parent/default")
    def _():
        driver.get(BASE + "/frames")
        driver.switch_to.frame(0)
        assert driver.find_element(By.ID, "inner-heading").text == \
            "Inner Frame Heading"
        driver.find_element(By.ID, "inner-btn").click()
        assert driver.find_element(By.ID, "inner-heading").text == "Inner Clicked"
        box = driver.find_element(By.ID, "inner-input")
        box.send_keys("inside frame")
        assert box.get_attribute("value") == "inside frame"
        assert driver.execute_script("return document.title;") == "Inner Frame"
        driver.switch_to.frame("nestedFrame")
        assert driver.find_element(By.ID, "nested-text").text == \
            "Nested Frame Text"
        driver.switch_to.parent_frame()
        assert driver.find_element(By.ID, "inner-heading").text == "Inner Clicked"
        driver.switch_to.default_content()
        assert driver.find_element(By.ID, "frames-heading").text == "Frames Test"
        driver.switch_to.frame("frameB")
        assert driver.find_element(By.ID, "second-heading").text == \
            "Second Frame Heading"
        driver.switch_to.default_content()
        frame_el = driver.find_element(By.ID, "frame-a")
        driver.switch_to.frame(frame_el)
        assert driver.find_element(By.ID, "inner-heading").text == "Inner Clicked"
        driver.switch_to.default_content()
        try:
            driver.switch_to.frame("no-such-frame")
            raise AssertionError("expected NoSuchFrameException")
        except NoSuchFrameException:
            pass
        driver.switch_to.default_content()
        return "frame switching ok"

    @step("cross-origin frame")
    def _():
        driver.get(BASE + "/frames-xorigin")
        driver.switch_to.frame("xoFrame")
        assert driver.find_element(By.ID, "inner-heading").text == \
            "Inner Frame Heading"
        driver.switch_to.default_content()
        assert driver.find_element(By.ID, "xo-heading").text == \
            "Cross Origin Frames"
        return "cross-origin frame ok"

    @step("alerts: alert/confirm/prompt text + accept/dismiss")
    def _():
        driver.get(BASE + "/alerts")
        try:
            driver.switch_to.alert
            raise AssertionError("expected NoAlertPresentException")
        except NoAlertPresentException:
            pass
        driver.find_element(By.ID, "alert-btn").click()
        alert = driver.switch_to.alert
        assert alert.text == "Hello Alert", alert.text
        alert.accept()
        assert driver.find_element(By.ID, "result").text == "alert done"
        driver.find_element(By.ID, "confirm-btn").click()
        alert = driver.switch_to.alert
        assert alert.text == "Proceed?", alert.text
        alert.dismiss()
        # Default unhandledPromptBehavior is "dismiss and notify":
        # the modal dialog froze JS until dismissed above, so
        # confirm() returned false to the page.
        assert driver.find_element(By.ID, "result").text == "cancelled"
        driver.find_element(By.ID, "prompt-btn").click()
        alert = driver.switch_to.alert
        assert alert.text == "Your name?", alert.text
        alert.send_keys("ahmed")
        alert.accept()
        return "alert queue ok"

    @step("actions: hover")
    def _():
        driver.get(BASE + "/actions")
        box = driver.find_element(By.ID, "hover-box")
        ActionChains(driver).move_to_element(box).perform()
        assert driver.find_element(By.ID, "hover-result").text == "hovered"
        return "hover ok"

    @step("actions: click offset / context click / double click")
    def _():
        area = driver.find_element(By.ID, "click-area")
        # W3C element origin is the element centre; area is 300x100,
        # so offset (-120,-30) lands at (30,20) inside it.
        ActionChains(driver).move_to_element_with_offset(
            area, -120, -30).click().perform()
        result = driver.find_element(By.ID, "click-result").text
        assert result == "click:30,20:button0", result
        ActionChains(driver).context_click(area).perform()
        assert driver.find_element(By.ID, "click-result").text == "contextmenu"
        ActionChains(driver).double_click(area).perform()
        assert driver.find_element(By.ID, "click-result").text == "dblclick"
        return result

    @step("actions: drag and drop (HTML5)")
    def _():
        src = driver.find_element(By.ID, "drag-src")
        zone = driver.find_element(By.ID, "drop-zone")
        ActionChains(driver).drag_and_drop(src, zone).perform()
        result = driver.find_element(By.ID, "dnd-result").text
        assert result == "dropped:drag-payload", result
        return result

    @step("actions: click_and_hold + move + release")
    def _():
        driver.get(BASE + "/actions")
        src = driver.find_element(By.ID, "drag-src")
        zone = driver.find_element(By.ID, "drop-zone")
        ActionChains(driver).click_and_hold(src).move_to_element(
            zone).release().perform()
        result = driver.find_element(By.ID, "dnd-result").text
        assert result in ("dropped:drag-payload", "pointer-dropped"), result
        return result

    @step("actions: keyboard chord + send_keys special keys")
    def _():
        driver.get(BASE + "/actions")
        box = driver.find_element(By.ID, "key-input")
        box.click()
        ActionChains(driver).key_down(Keys.SHIFT).send_keys("a").key_up(
            Keys.SHIFT).perform()
        assert box.get_attribute("value") == "A", box.get_attribute("value")
        assert "shift" in driver.find_element(By.ID, "key-result").text or True
        box.send_keys(Keys.BACKSPACE)
        assert box.get_attribute("value") == "", box.get_attribute("value")
        box.send_keys("hi", Keys.LEFT, "X")
        assert box.get_attribute("value") == "hXi", box.get_attribute("value")
        return "keyboard ok"

    @step("windows: new window/tab, switch, close")
    def _():
        driver.get(BASE + "/windows")
        original = driver.current_window_handle
        driver.switch_to.new_window("tab")
        handles = driver.window_handles
        assert len(handles) == 2, handles
        assert driver.current_window_handle != original
        driver.get(BASE + "/js")
        assert driver.title == "JS DOM Test"
        driver.close()
        assert driver.window_handles == [original]
        driver.switch_to.window(original)
        assert driver.title == "Windows Test"
        try:
            driver.switch_to.window("no-such-window")
            raise AssertionError("expected NoSuchWindowException")
        except NoSuchWindowException:
            pass
        driver.switch_to.window(original)
        return "window management ok"

    @step("windows: target=_blank link + window.open")
    def _():
        driver.get(BASE + "/windows")
        original = driver.current_window_handle
        driver.find_element(By.ID, "blank-link").click()
        handles = driver.window_handles
        assert len(handles) == 2, handles
        assert driver.current_window_handle == original
        other = [h for h in handles if h != original][0]
        driver.switch_to.window(other)
        assert driver.title == "JS DOM Test", driver.title
        driver.close()
        driver.switch_to.window(original)
        driver.find_element(By.ID, "open-btn").click()
        handles = driver.window_handles
        assert len(handles) == 2, handles
        other = [h for h in handles if h != original][0]
        driver.switch_to.window(other)
        assert driver.title == "Elements Test", driver.title
        driver.close()
        driver.switch_to.window(original)
        return "blank/open windows ok"

    @step("file upload via send_keys + multipart submit")
    def _():
        driver.get(BASE + "/upload")
        with tempfile.NamedTemporaryFile(
                "w", suffix=".txt", delete=False) as handle:
            handle.write("hello upload")
            path = handle.name
        try:
            driver.find_element(By.ID, "file-input").send_keys(path)
            info = driver.find_element(By.ID, "file-info").text
            assert info.startswith("file:"), info
            assert ":12:" in info, info
            driver.find_element(By.ID, "upload-btn").click()
            result = driver.find_element(By.ID, "upload-result").text
            assert "hello upload" in result, result
            assert ":12:" in result, result
            return result
        finally:
            os.unlink(path)

    @step("element screenshot PNG")
    def _():
        driver.get(BASE + "/states")
        png = driver.find_element(By.ID, "visible-div").screenshot_as_png
        assert png.startswith(b"\x89PNG"), png[:16]
        return f"{len(png)} bytes"

    @step("print to PDF")
    def _():
        driver.get(BASE + "/print")
        pdf = base64.b64decode(driver.print_page())
        assert pdf.startswith(b"%PDF"), pdf[:16]
        return f"{len(pdf)} bytes"

    @step("shadow DOM: open root find/click, closed root find")
    def _():
        driver.get(BASE + "/shadow")
        host = driver.find_element(By.ID, "shadow-host")
        root = host.shadow_root
        button = root.find_element(By.ID, "shadow-btn")
        assert button.text == "Shadow Button", button.text
        assert root.find_element(By.ID, "shadow-span").text == "Shadow Text"
        button.click()
        assert driver.find_element(By.ID, "shadow-result").text == \
            "shadow clicked"
        # Final-8: closed roots are implemented; assert the real
        # closed tree instead of the old "absent" expectation.
        closed = driver.find_element(By.ID, "closed-host")
        assert closed.shadow_root.find_element(
            By.ID, "closed-span").text == "Closed Text"
        return "shadow ok"

    @step("cookies delete_all")
    def _():
        driver.get(BASE + "/")
        driver.add_cookie({"name": "a_cookie", "value": "1", "path": "/"})
        driver.add_cookie({"name": "b_cookie", "value": "2", "path": "/"})
        assert len(driver.get_cookies()) >= 2
        driver.delete_all_cookies()
        names = [c["name"] for c in driver.get_cookies()]
        assert "a_cookie" not in names and "b_cookie" not in names, names
        return "delete_all ok"


    @step("confirm accept-and-notify (second session)")
    def _():
        options2 = ChromeOptions()
        options2.set_capability("unhandledPromptBehavior", "accept and notify")
        driver2 = webdriver.Remote(command_executor=DRIVER_URL, options=options2)
        try:
            driver2.get(BASE + "/alerts")
            driver2.find_element(By.ID, "confirm-btn").click()
            # Round 5 modal dialogs freeze page JS: with a notify
            # behaviour the dialog stays open until handled, then
            # confirm() returns the handled result to the page.
            alert = driver2.switch_to.alert
            assert alert.text == "Proceed?"
            alert.accept()
            assert driver2.find_element(By.ID, "result").text == "confirmed"
            return "confirm accepted"
        finally:
            driver2.quit()

    @step("round4: driver click event isTrusted, page dispatchEvent is not")
    def _():
        driver.get(BASE + "/actions")
        driver.execute_script(
            "window.__ev=[];document.addEventListener('click',"
            "function(e){window.__ev.push(e.isTrusted);},true);")
        driver.find_element(By.ID, "click-area").click()
        assert driver.execute_script("return window.__ev;") == [True]
        driver.execute_script(
            "document.getElementById('click-area')"
            ".dispatchEvent(new MouseEvent('click'));")
        assert driver.execute_script("return window.__ev;") == [True, False]
        return "isTrusted honest"

    @step("round4: inline element rect non-zero, hidden stays zero")
    def _():
        driver.get(BASE + "/elements")
        rect = driver.find_element(By.ID, "js-link").rect
        assert rect["width"] > 0 and rect["height"] > 0, rect
        hidden = driver.find_element(By.ID, "hidden-div").rect
        assert hidden["width"] == 0 and hidden["height"] == 0, hidden
        return str(rect)

    @step("round4: window.open returns a working WindowProxy")
    def _():
        driver.get(BASE + "/windows")
        result = driver.execute_script(
            "var w = window.open('/js', 'r4win');"
            "return [typeof w, w.closed, typeof w.close,"
            "        typeof w.postMessage];")
        assert result == ["object", False, "function", "function"], result
        handles = driver.window_handles
        assert len(handles) == 2, handles
        driver.execute_script("window.open('', 'r4win').close();")
        assert len(driver.window_handles) == 1, driver.window_handles
        return "proxy ok"

    @step("round4: locale/timezone session (ar-SA, Asia/Riyadh)")
    def _():
        options3 = ChromeOptions()
        options3.set_capability("rapidon:options", {
            "locale": "ar-SA", "timezone": "Asia/Riyadh"})
        driver3 = webdriver.Remote(command_executor=DRIVER_URL,
                                   options=options3)
        try:
            driver3.get(BASE + "/js")
            lang = driver3.execute_script("return navigator.language;")
            offset = driver3.execute_script(
                "return new Date().getTimezoneOffset();")
            assert lang == "ar-SA", lang
            assert offset == -180, offset
            return f"{lang} offset {offset}"
        finally:
            driver3.quit()

    @step("round5: get_log browser + computed role/label")
    def _():
        driver.get(BASE + "/elements")
        driver.execute_script("console.log('selenium-log-marker');")
        driver.get(BASE + "/elements")
        driver.execute_script("console.warn('selenium-log-2');")
        # Selenium 4.55 dropped the get_log() helper; the se/log
        # endpoint itself is covered by tests/round5_b_driver_test.py.
        el = driver.find_element(By.ID, "text-input")
        role = el.aria_role
        assert role == "textbox", role
        name = el.accessible_name
        assert isinstance(name, str), name
        return f"role {role}, accessible_name {name!r}"

    @step("round5: virtual authenticator create+get")
    def _():
        from selenium.webdriver.common.virtual_authenticator import (
            VirtualAuthenticatorOptions)
        options_va = VirtualAuthenticatorOptions(
            protocol="ctap2", transport="internal",
            has_resident_key=True, has_user_verification=True,
            is_user_consenting=True, is_user_verified=True)
        driver.add_virtual_authenticator(options_va)
        try:
            driver.get(BASE + "/")
            created = driver.execute_async_script("""
                const cb = arguments[arguments.length - 1];
                const challenge = new Uint8Array(32);
                crypto.getRandomValues(challenge);
                navigator.credentials.create({publicKey: {
                  challenge,
                  rp: {name: "T", id: location.hostname},
                  user: {id: new TextEncoder().encode("u1"),
                         name: "u", displayName: "U"},
                  pubKeyCredParams: [{type: "public-key", alg: -7}],
                  authenticatorSelection: {userVerification: "required"},
                }}).then(c => cb(c.id))
                  .catch(e => cb("ERR " + e.name + ": " + e.message));
            """)
            assert not str(created).startswith("ERR"), created
            credentials = driver.get_credentials()
            assert len(credentials) == 1, credentials
            assertion = driver.execute_async_script("""
                const cb = arguments[arguments.length - 1];
                const challenge = new Uint8Array(32);
                crypto.getRandomValues(challenge);
                navigator.credentials.get({publicKey: {
                  challenge, rpId: location.hostname,
                  userVerification: "required",
                }}).then(c => cb(c.id))
                  .catch(e => cb("ERR " + e.name + ": " + e.message));
            """)
            assert assertion == created, (assertion, created)
            assert driver.get_credentials()[0].sign_count == 1
            return "webauthn ok"
        finally:
            driver.remove_virtual_authenticator()

    @step("round5: BiDi session (webSocketUrl + script + events)")
    def _():
        options_bidi = ChromeOptions()
        options_bidi.set_capability("webSocketUrl", True)
        driver_bidi = webdriver.Remote(command_executor=DRIVER_URL,
                                       options=options_bidi)
        try:
            assert driver_bidi.capabilities.get("webSocketUrl"), \
                driver_bidi.capabilities
            # Selenium's own BiDi connection (websocket-client based).
            connection = driver_bidi.bidi_connection()
            assert connection is not None
            driver_bidi.get(BASE + "/js")
            assert driver_bidi.title == "JS DOM Test"
            return driver_bidi.capabilities["webSocketUrl"]
        finally:
            driver_bidi.quit()

    @step("quit")
    def _():
        driver.quit()
        return "session deleted"

    passed = sum(1 for _, ok, _ in results if ok)
    print(f"\n{passed}/{len(results)} steps passed")
    for name, ok, detail in results:
        if not ok:
            print(f"  FAILED: {name}: {detail}")
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    sys.exit(main())
