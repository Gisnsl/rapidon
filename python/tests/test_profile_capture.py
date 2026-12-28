"""Profile/proxy per session, capture filters, scoped search, windows,
frames/alerts/actions/print/upload surfaces (real driver).

For commands a driver build may not implement yet, the test accepts
either a real effect or the classified ``UnsupportedOperationException``
— never a silent fake. When the driver gains the feature, the effect
branch starts asserting it.
"""
import tempfile
import threading
import time
import unittest
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from driver_helper import (driver_available, spawn_shared_driver,
                           start_testserver)

import rapidon
from rapidon import expected_conditions as EC
from rapidon.browser import _filter_capture
from rapidon.exceptions import webdriver_error


@unittest.skipUnless(driver_available(),
                     "no rapidon-driver available; profile tests skipped")
class ProfileTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def test_user_agent_and_viewport_applied(self):
        with rapidon.launch(allow_private_network=True,
                       profile=rapidon.Profile(user_agent="RapidonTest/9.9",
                                          viewport=(800, 600))) as browser:
            page = browser.new_page()
            page.goto(self.base + "/")
            self.assertEqual(
                page.execute_script("return navigator.userAgent;"),
                "RapidonTest/9.9")
            self.assertEqual(
                page.execute_script(
                    "return [window.innerWidth, window.innerHeight];"),
                [800, 600])
            rect = page.get_window_rect()
            self.assertEqual((rect["width"], rect["height"]), (800, 600))

    def test_locale_timezone_not_silently_ignored(self):
        for kwargs in ({"locale": "ar-SA"},
                       {"timezone": "Asia/Riyadh"}):
            try:
                browser = rapidon.launch(allow_private_network=True, **kwargs)
            except rapidon.UnsupportedOperationException:
                continue  # honest refusal: the documented behaviour
            try:
                # If a future driver applies it, it must echo it back.
                echoed = browser.capabilities.get("rapidon:options") or {}
                for name, wanted in kwargs.items():
                    self.assertEqual(echoed.get(name), wanted)
            finally:
                browser.quit()

    def test_proxy_per_session(self):
        seen: list[str] = []

        class Proxy(BaseHTTPRequestHandler):
            def log_message(self, *args):  # noqa: D102
                pass

            def do_GET(self):  # noqa: N802 - stdlib name
                seen.append(self.path)
                with urllib.request.urlopen(self.path, timeout=10) as resp:
                    body = resp.read()
                    self.send_response(resp.status)
                    self.send_header(
                        "Content-Type",
                        resp.headers.get("Content-Type", "text/html"))
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

        proxy_server = ThreadingHTTPServer(("127.0.0.1", 0), Proxy)
        threading.Thread(target=proxy_server.serve_forever,
                         daemon=True).start()
        proxy_url = f"http://127.0.0.1:{proxy_server.server_address[1]}"
        driver_url, process = spawn_shared_driver()
        try:
            proxied = rapidon.launch(driver_url, allow_private_network=True,
                                proxy=proxy_url)
            direct = rapidon.launch(driver_url, allow_private_network=True)
            try:
                self.assertEqual(
                    proxied.capabilities["proxy"]["proxyType"], "manual")
                # No proxy requested: the capability default is the
                # empty object (round 9, WPT new_session semantics);
                # "direct" is echoed only on explicit request. The
                # bypass itself is proven behaviourally below
                # (seen == [] after direct.get).
                self.assertEqual(direct.capabilities["proxy"], {})
                proxied.get(self.base + "/")
                self.assertEqual(proxied.title, "RAPIDON Test Index")
                self.assertTrue(
                    any(url.startswith(self.base) for url in seen), seen)
                seen.clear()
                direct.get(self.base + "/")
                self.assertEqual(direct.title, "RAPIDON Test Index")
                self.assertEqual(seen, [])  # direct session bypassed proxy
            finally:
                proxied.quit()
                direct.quit()
        finally:
            if process is not None:
                process.terminate()
                process.wait(timeout=5)
            proxy_server.shutdown()
            proxy_server.server_close()

    def test_dead_proxy_fails_navigation_not_direct(self):
        with rapidon.launch(allow_private_network=True,
                       proxy="http://127.0.0.1:9") as browser:
            with self.assertRaises(rapidon.WebDriverException):
                browser.get(self.base + "/")


@unittest.skipUnless(driver_available(),
                     "no rapidon-driver available; capture tests skipped")
class CaptureFilterTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()
        cls.browser = rapidon.launch(allow_private_network=True)
        cls.page = cls.browser.new_page()
        cls.page.clear_capture()
        cls.page.goto(cls.base + "/spa")
        cls.page.find_element(rapidon.By.ID, "nav-items").click()
        rapidon.WebDriverWait(cls.page, 5).until(
            EC.text_to_be_present_in_element((rapidon.By.ID, "view"), "alpha"))

    @classmethod
    def tearDownClass(cls):
        cls.browser.quit()
        cls.server.shutdown()
        cls.server.server_close()

    def test_filter_by_url_and_method(self):
        api = self.page.get_requests(url_contains="/api/items",
                                     method="GET")
        self.assertTrue(api)
        self.assertTrue(all("/api/items" in r["url"] for r in api))
        self.assertEqual(self.page.get_requests(method="DELETE"), [])

    def test_filter_by_domain_and_status(self):
        host = self.base.split("//", 1)[1].split(":", 1)[0]
        self.assertTrue(self.page.get_requests(domain=host))
        self.assertEqual(
            self.page.get_requests(domain="example.invalid"), [])
        ok = self.page.get_requests(status=200)
        self.assertTrue(ok)
        self.assertEqual(self.page.get_responses(status=404), [])
        self.assertTrue(self.page.get_responses(status=[200, 201]))

    def test_resource_type_filter_matches_only_exposed_field(self):
        # Completed entries from this engine carry no resourceType; the
        # filter must not invent one.
        for entry in self.page.get_requests(resource_type="Document"):
            self.assertEqual(entry.get("resourceType"), "Document")

    def test_har_filtered(self):
        full = self.page.har()["log"]["entries"]
        filtered = self.page.har_filtered(
            url_contains="/api/items")["log"]["entries"]
        self.assertGreaterEqual(len(full), 2)
        self.assertEqual(len(filtered), 1)
        self.assertTrue(
            filtered[0]["request"]["url"].endswith("/api/items"))
        self.assertEqual(
            self.page.har_filtered(status=404)["log"]["entries"], [])


class CaptureFilterUnitTest(unittest.TestCase):
    def test_filter_logic(self):
        entries = [
            {"url": "https://api.example.com/a", "method": "GET",
             "status": 200, "resourceType": "Fetch"},
            {"url": "https://example.com/b", "method": "POST",
             "status": 404, "resourceType": "Document"},
            {"url": "https://other.test/c", "method": "GET",
             "status": 200, "resourceType": "Fetch"},
        ]
        self.assertEqual(
            len(_filter_capture(entries, domain="example.com")), 2)
        self.assertEqual(
            len(_filter_capture(entries, resource_type="fetch")), 2)
        self.assertEqual(
            len(_filter_capture(entries, method="post", status=404)), 1)


@unittest.skipUnless(driver_available(),
                     "no rapidon-driver available; surface tests skipped")
class SurfaceTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()
        cls.browser = rapidon.launch(allow_private_network=True)
        cls.page = cls.browser.new_page()

    @classmethod
    def tearDownClass(cls):
        cls.browser.quit()
        cls.server.shutdown()
        cls.server.server_close()

    def test_scoped_find_and_element_conversion(self):
        self.page.goto(self.base + "/elements")
        body = self.page.find_element(rapidon.By.TAG_NAME, "body")
        boxes = body.find_elements(rapidon.By.CLASS_NAME, "box")
        self.assertEqual([b.text for b in boxes], ["Box One", "Box Two"])
        self.assertEqual(
            body.find_element(rapidon.By.ID, "xpath-target").text,
            "XPath Target Text")
        box = self.page.find_element(rapidon.By.ID, "text-input")
        self.assertEqual(box.tag_name, "input")
        self.assertEqual(
            self.page.execute_script("return arguments[0].id;", box),
            "text-input")
        returned = self.page.execute_script(
            "return document.getElementById('counter');")
        self.assertIsInstance(returned, rapidon.Element)
        self.assertEqual(returned.text, "0")
        self.assertEqual(self.page.active_element.tag_name, "body")

    def test_implicit_wait_honoured(self):
        self.page.goto(self.base + "/")
        self.page.implicitly_wait(1.5)
        try:
            started = time.monotonic()
            with self.assertRaises(rapidon.NoSuchElementException):
                self.page.find_element(rapidon.By.ID, "never-there")
            self.assertGreaterEqual(time.monotonic() - started, 1.2)
        finally:
            self.page.implicitly_wait(0)

    def test_window_rect_and_state_commands(self):
        self.page.goto(self.base + "/")
        rect = self.page.set_window_rect(900, 700)
        self.assertEqual((rect["width"], rect["height"]), (900, 700))
        for command in (self.page.maximize_window,
                        self.page.minimize_window,
                        self.page.fullscreen_window):
            result = command()
            self.assertIn("width", result)  # headless no-op returns rect

    def test_frames_alerts_classified(self):
        self.page.goto(self.base + "/")
        self.page.switch_to_default_content()  # top level always works
        self.page.switch_to_parent_frame()
        try:
            self.page.switch_to_frame(0)
            self.page.switch_to_default_content()
        except (rapidon.UnsupportedOperationException,
                rapidon.NoSuchFrameException):
            pass  # classified, not faked
        with self.assertRaises(rapidon.NoSuchAlertException):
            _ = self.page.alert_text
        with self.assertRaises((rapidon.NoSuchAlertException,
                                rapidon.UnsupportedOperationException)):
            self.page.accept_alert()

    def test_actions_print_upload_element_screenshot(self):
        self.page.goto(self.base + "/elements")
        counter = self.page.find_element(rapidon.By.ID, "counter")
        try:
            rapidon.ActionChains(self.page).click(
                self.page.find_element(rapidon.By.ID, "counter-btn")).perform()
            self.assertEqual(counter.text, "1")  # real effect
        except rapidon.UnsupportedOperationException:
            self.assertEqual(counter.text, "0")  # nothing simulated
        try:
            pdf = self.page.print_page()
            self.assertTrue(pdf.startswith(b"%PDF"))
        except rapidon.UnsupportedOperationException:
            pass
        try:
            # Button has a real layout box; inline spans can be 0x0 in
            # the engine layout (documented limit) and correctly raise
            # element-not-interactable for element screenshots.
            png = self.page.find_element(rapidon.By.ID, "counter-btn").screenshot()
            self.assertTrue(png.startswith(b"\x89PNG"))
        except rapidon.UnsupportedOperationException:
            pass
        self.page.execute_script(
            "var i=document.createElement('input');i.type='file';"
            "i.id='file-input';document.body.appendChild(i);")
        with tempfile.NamedTemporaryFile(
                "w", suffix=".txt", delete=False) as handle:
            handle.write("upload me")
            path = handle.name
        try:
            self.page.find_element(
                rapidon.By.ID, "file-input").upload_file(path)
            self.assertEqual(self.page.execute_script(
                "return document.getElementById('file-input')"
                ".files.length;"), 1)
        except rapidon.UnsupportedOperationException:
            pass
        finally:
            Path(path).unlink(missing_ok=True)

    def test_new_window_classified_or_real(self):
        self.page.goto(self.base + "/")
        original = self.page.window_handle
        try:
            result = self.page.new_window("tab")
        except rapidon.UnsupportedOperationException:
            self.assertEqual(self.page.window_handles, [original])
            return
        self.assertIn(result.get("handle"), self.page.window_handles)
        self.page.switch_to_window(original)

    def test_cookie_get_single(self):
        self.page.goto(self.base + "/")
        self.page.add_cookie({"name": "round3", "value": "v1",
                              "path": "/"})
        self.assertEqual(self.page.get_cookie("round3")["value"], "v1")
        self.page.delete_cookie("round3")
        with self.assertRaises(rapidon.NoSuchCookieException):
            self.page.get_cookie("round3")

    def test_context_managers_clean_up(self):
        browser = rapidon.launch(allow_private_network=True)
        with browser:
            browser.get(self.base + "/")
            self.assertEqual(browser.title, "RAPIDON Test Index")
        self.assertTrue(browser.closed)
        with self.assertRaises((rapidon.InvalidSessionIdException,
                                rapidon.RapidonConnectionError)):
            _ = browser.title

        browser2 = rapidon.launch(allow_private_network=True)
        with browser2.new_page() as page:
            page.goto(self.base + "/")
            self.assertEqual(page.title, "RAPIDON Test Index")
        # Single-window driver: closing the page ends the session.
        self.assertTrue(browser2.closed)
        browser2.quit()  # idempotent


class ExceptionMappingUnitTest(unittest.TestCase):
    def test_w3c_error_mapping(self):
        cases = {
            "no such element": rapidon.NoSuchElementException,
            "stale element reference": rapidon.StaleElementReferenceException,
            "invalid session id": rapidon.InvalidSessionIdException,
            "invalid argument": rapidon.InvalidArgumentException,
            "invalid selector": rapidon.InvalidSelectorException,
            "unsupported operation": rapidon.UnsupportedOperationException,
            "unknown command": rapidon.UnknownCommandException,
            "no such window": rapidon.NoSuchWindowException,
            "no such frame": rapidon.NoSuchFrameException,
            "no such alert": rapidon.NoSuchAlertException,
            "no such cookie": rapidon.NoSuchCookieException,
            "element not interactable":
                rapidon.ElementNotInteractableException,
            "session not created": rapidon.SessionNotCreatedException,
            "timeout": rapidon.WebDriverTimeoutException,
            "script timeout": rapidon.WebDriverTimeoutException,
            "javascript error": rapidon.JavaScriptException,
        }
        for error, cls in cases.items():
            exc = webdriver_error(error, "msg", 500)
            self.assertIsInstance(exc, cls, error)
            self.assertEqual(exc.error, error)
        unknown = webdriver_error("something new", "msg", 500)
        self.assertIs(type(unknown), rapidon.WebDriverException)

    def test_action_chains_payload(self):
        chains = rapidon.ActionChains(page=None)  # type: ignore[arg-type]
        payload = chains.move_by_offset(10, 20).click().send_keys(
            "hi").pause(0.5).build()
        self.assertEqual([s["type"] for s in payload], ["pointer", "key"])
        pointer_types = [a["type"] for a in payload[0]["actions"]]
        self.assertEqual(pointer_types, ["pointerMove", "pointerDown",
                                         "pointerUp", "pause"])


if __name__ == "__main__":
    unittest.main()
