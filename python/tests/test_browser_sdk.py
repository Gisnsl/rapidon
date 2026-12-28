"""Browser SDK tests against a real rapidon-driver + the test server.

Skipped (with the reason printed) unless a driver is actually available:
RAPIDON_DRIVER_URL set, RAPIDON_DRIVER_PATH set, or a rapidon-driver binary
on PATH / target/release. Nothing here is mocked; a green run means a real
driver drove real pages.
"""
import os
import shutil
import sys
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import rapidon  # noqa: E402
import server as testserver  # noqa: E402


def _driver_available() -> bool:
    if os.environ.get("RAPIDON_DRIVER_URL") or \
            os.environ.get("RAPIDON_DRIVER_PATH"):
        return True
    if shutil.which("rapidon-driver"):
        return True
    release = (Path(__file__).resolve().parents[2]
               / "target" / "release" / "rapidon-driver")
    return release.is_file() and os.access(release, os.X_OK)


@unittest.skipUnless(
    _driver_available(),
    "no rapidon-driver available (set RAPIDON_DRIVER_URL or build "
    "target/release/rapidon-driver); browser SDK untested this run")
class BrowserSdkTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = testserver.make_server("127.0.0.1", 0)
        cls.base = os.environ.get(
            "RAPIDON_TESTSERVER_URL",
            f"http://127.0.0.1:{cls.server.server_address[1]}")
        cls.thread = threading.Thread(target=cls.server.serve_forever,
                                      daemon=True)
        cls.thread.start()
        cls.browser = rapidon.launch(capture_network=True,
                                allow_private_network=True)

    @classmethod
    def tearDownClass(cls):
        cls.browser.quit()
        cls.server.shutdown()
        cls.server.server_close()

    def test_goto_title_url(self):
        page = self.browser.new_page()
        page.goto(self.base + "/")
        self.assertEqual(page.title, "RAPIDON Test Index")
        self.assertTrue(page.url.endswith("/"))

    def test_find_by_locators_and_type(self):
        page = self.browser.new_page()
        page.goto(self.base + "/elements")
        box = page.find_element(rapidon.By.ID, "text-input")
        box.clear()
        box.send_keys("hello rapidon")
        self.assertEqual(box.get_attribute("value"), "hello rapidon")
        self.assertTrue(page.find_elements(rapidon.By.CLASS_NAME, "box"))
        self.assertTrue(page.find_element(rapidon.By.NAME, "only-by-name"))
        self.assertEqual(
            page.find_element(rapidon.By.XPATH,
                              "//span[@id='xpath-target']").text,
            "XPath Target Text")
        self.assertFalse(
            page.find_element(rapidon.By.ID, "hidden-div").is_displayed())
        self.assertFalse(
            page.find_element(rapidon.By.ID, "disabled-btn").is_enabled())

    def test_click_and_js_dom(self):
        page = self.browser.new_page()
        page.goto(self.base + "/js")
        page.find_element(rapidon.By.ID, "mutate-btn").click()
        self.assertEqual(page.find_element(rapidon.By.ID, "heading").text,
                         "After JS")

    def test_execute_script_and_screenshot(self):
        page = self.browser.new_page()
        page.goto(self.base + "/")
        self.assertEqual(page.execute_script("return 1 + 2;"), 3)
        png = page.screenshot()
        self.assertTrue(png.startswith(b"\x89PNG"))

    def test_login_via_browser(self):
        page = self.browser.new_page()
        page.goto(self.base + "/login")
        page.find_element(rapidon.By.ID, "username").send_keys("demo")
        page.find_element(rapidon.By.ID, "password").send_keys("rapidon")
        page.find_element(rapidon.By.ID, "login-btn").click()
        self.assertIn("Welcome, demo", page.text)

    def test_capture_requests_responses_har(self):
        page = self.browser.new_page()
        page.clear_capture()
        page.goto(self.base + "/spa")
        page.find_element(rapidon.By.ID, "nav-items").click()
        self.assertIn("alpha", page.find_element(rapidon.By.ID, "view").text)
        requests = page.requests
        urls = [r["url"] for r in requests]
        self.assertTrue(any(u.endswith("/spa") for u in urls), urls)
        self.assertTrue(any(u.endswith("/api/items") for u in urls), urls)
        responses = page.responses
        api = [r for r in responses if r["url"].endswith("/api/items")]
        self.assertTrue(api, responses)
        self.assertEqual(api[-1]["status"], 200)
        self.assertIn("alpha", api[-1]["body"])
        har = page.har()
        entries = har["log"]["entries"]
        self.assertEqual(har["log"]["version"], "1.2")
        self.assertTrue(any(
            e["request"]["url"].endswith("/api/items")
            and e["response"]["status"] == 200 for e in entries), entries)

    def test_cookies_roundtrip(self):
        page = self.browser.new_page()
        page.goto(self.base + "/")
        page.add_cookie({"name": "rapidon_test", "value": "cookie-value",
                         "path": "/"})
        cookies = {c["name"]: c for c in page.get_cookies()}
        self.assertIn("rapidon_test", cookies)
        self.assertEqual(cookies["rapidon_test"]["value"], "cookie-value")
        page.delete_cookie("rapidon_test")
        names = [c["name"] for c in page.get_cookies()]
        self.assertNotIn("rapidon_test", names)

    def test_execute_async_script(self):
        page = self.browser.new_page()
        page.goto(self.base + "/js")
        result = page.execute_async_script(
            "var cb = arguments[arguments.length - 1];"
            "setTimeout(function() { cb(6 * 7); }, 50);")
        self.assertEqual(result, 42)
        result = page.execute_async_script(
            "var cb = arguments[arguments.length - 1];"
            "fetch('/api/items').then(function(r) { return r.json(); })"
            ".then(function(d) { cb(d.count); });")
        self.assertEqual(result, 3)

    def test_timeouts_roundtrip(self):
        page = self.browser.new_page()
        page.set_timeouts(implicit=123, page_load=45678, script=9012)
        timeouts = page.get_timeouts()
        self.assertEqual(timeouts["implicit"], 123)
        self.assertEqual(timeouts["pageLoad"], 45678)
        self.assertEqual(timeouts["script"], 9012)
        page.set_timeouts(implicit=0, page_load=300000, script=30000)

    def test_locators_css_tag_link_text_and_window(self):
        page = self.browser.new_page()
        page.goto(self.base + "/elements")
        self.assertEqual(
            page.find_element(rapidon.By.CSS_SELECTOR, ".box").text, "Box One")
        self.assertEqual(
            page.find_element(rapidon.By.TAG_NAME, "span").text,
            "XPath Target Text")
        link = page.find_element(rapidon.By.LINK_TEXT, "Go to JS page")
        self.assertTrue(link.get_attribute("href").endswith("/js"))
        self.assertTrue(page.find_element(
            rapidon.By.PARTIAL_LINK_TEXT, "Another Link"))
        self.assertIn("Elements Test", page.source)
        self.assertTrue(page.window_handle)
        self.assertEqual(page.window_handles, [page.window_handle])
        rect = page.get_window_rect()
        self.assertGreater(rect["width"], 0)
        self.assertGreater(rect["height"], 0)

    def test_stale_element_after_navigation(self):
        page = self.browser.new_page()
        page.goto(self.base + "/elements")
        box = page.find_element(rapidon.By.ID, "text-input")
        page.goto(self.base + "/")
        with self.assertRaises(rapidon.StaleElementReferenceException):
            _ = box.text

    def test_no_such_element(self):
        page = self.browser.new_page()
        page.goto(self.base + "/")
        with self.assertRaises(rapidon.NoSuchElementException):
            page.find_element(rapidon.By.ID, "does-not-exist")


class SdkSurfaceTest(unittest.TestCase):
    """Driver-independent surface checks (always run)."""

    def test_by_constants(self):
        self.assertEqual(rapidon.By.ID, "id")
        self.assertEqual(rapidon.By.CSS_SELECTOR, "css selector")
        self.assertEqual(rapidon.By.XPATH, "xpath")

    def test_launch_without_driver_fails_loudly(self):
        if _driver_available():
            self.skipTest("driver present; loud-failure path not applicable")
        with self.assertRaises(rapidon.DriverNotFoundError):
            rapidon.launch(driver_url=None, driver_path="/nonexistent/rapidon-driver")


if __name__ == "__main__":
    unittest.main()
