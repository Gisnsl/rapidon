"""Round-4 SDK tests: BasePage, retry/capture waits, HAR import/export,
Selenium-shaped surface (Keys/Select/ShadowRoot/switch_to/wheel).

Driver tests run against a real rapidon-driver + test server (skipped
with reason when no driver). HAR/retry unit tests exercise the pure
client-side logic directly on real data structures.
"""
import tempfile
import unittest
from pathlib import Path

from driver_helper import driver_available, start_testserver

import rapidon

SAMPLE_HAR = {
    "log": {"version": "1.2",
            "creator": {"name": "RAPIDON", "version": "0.1.0"},
            "pages": [], "entries": [
                {"startedDateTime": "2023-11-14T22:13:20.000Z", "time": 12.0,
                 "request": {"method": "GET",
                             "url": "https://api.example.com/items",
                             "httpVersion": "", "headers": []},
                 "response": {"status": 200, "headers": [],
                              "content": {"size": 2, "mimeType": "application/json",
                                          "text": "{}"}},
                 "_resourceType": "fetch",
                 "_initiator": {"type": "script",
                                "url": "https://example.com/app.js",
                                "lineNumber": 42}},
                {"startedDateTime": "2023-11-14T22:13:21.000Z", "time": 1000.0,
                 "request": {"method": "GET",
                             "url": "wss://example.com/socket",
                             "httpVersion": "", "headers": []},
                 "response": {"status": 0, "headers": [],
                              "content": {"size": 0, "text": ""}},
                 "_resourceType": "websocket",
                 "_webSocketMessages": [
                     {"type": "send", "time": 1700000001.1, "opcode": 1,
                      "data": "hello"},
                     {"type": "receive", "time": 1700000001.2, "opcode": 1,
                      "data": "world"}],
                 "_webSocketConnection": {
                     "connectionId": "ws-1", "state": "closed",
                     "messagesSent": 1, "messagesReceived": 1,
                     "closeCode": 1000}},
                {"startedDateTime": "2023-11-14T22:13:22.000Z", "time": 5.0,
                 "request": {"method": "POST",
                             "url": "https://example.com/login",
                             "httpVersion": "", "headers": []},
                 "response": {"status": 401, "headers": [],
                              "content": {"size": 0, "text": ""}},
                 "_resourceType": "document"},
            ]}}


class HarUnitTest(unittest.TestCase):
    def test_load_filter_summary(self):
        doc = rapidon.load_har(SAMPLE_HAR)
        self.assertEqual(len(doc), 3)
        self.assertEqual(len(doc.filter(method="POST")), 1)
        self.assertEqual(len(doc.filter(domain="example.com")), 3)
        self.assertEqual(len(doc.filter(domain="api.example.com")), 1)
        self.assertEqual(len(doc.filter(status=200)), 1)
        self.assertEqual(len(doc.filter(only_errors=True)), 2)
        self.assertEqual(len(doc.filter(resource_type="websocket")), 1)
        self.assertEqual(len(doc.find("/items")), 1)
        summary = doc.summary()
        self.assertEqual(summary["entries"], 3)
        self.assertEqual(summary["by_status_class"]["2xx"], 1)
        self.assertEqual(summary["by_status_class"]["4xx"], 1)
        self.assertEqual(summary["websocket_connections"], 1)

    def test_websocket_and_initiator_extensions(self):
        doc = rapidon.load_har(SAMPLE_HAR)
        conns = doc.websocket_connections()
        self.assertEqual(len(conns), 1)
        self.assertEqual(conns[0]["url"], "wss://example.com/socket")
        self.assertEqual(conns[0]["connection"]["closeCode"], 1000)
        self.assertEqual([m["data"] for m in conns[0]["messages"]],
                         ["hello", "world"])
        initiators = doc.initiators()
        self.assertEqual(len(initiators), 1)
        self.assertEqual(initiators[0]["lineNumber"], 42)

    def test_load_rejects_non_har_and_roundtrips_file(self):
        with self.assertRaises(ValueError):
            rapidon.load_har({"log": {}})
        with self.assertRaises(FileNotFoundError):
            rapidon.load_har("/nonexistent/nope.har")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "x.har"
            rapidon.dump_har(SAMPLE_HAR, path)
            self.assertEqual(len(rapidon.load_har(path)), 3)
            self.assertEqual(len(rapidon.load_har(path.read_text())), 3)


class RetryUnitTest(unittest.TestCase):
    def test_retry_on_stale_eventually_succeeds(self):
        calls = {"n": 0}

        def flaky():
            calls["n"] += 1
            if calls["n"] < 3:
                raise rapidon.StaleElementReferenceException(
                    "stale element reference", "gone")
            return "ok"

        self.assertEqual(rapidon.retry_on_stale(flaky, attempts=3, delay=0), "ok")
        self.assertEqual(calls["n"], 3)

    def test_retry_on_stale_reraises_after_attempts(self):
        def always_stale():
            raise rapidon.StaleElementReferenceException(
                "stale element reference", "gone")

        with self.assertRaises(rapidon.StaleElementReferenceException):
            rapidon.retry_on_stale(always_stale, attempts=2, delay=0)

    def test_retry_decorator_and_other_errors_pass_through(self):
        @rapidon.retry_on_stale(attempts=2, delay=0)
        def boom():
            raise ValueError("not stale")

        with self.assertRaises(ValueError):
            boom()
        with self.assertRaises(ValueError):
            rapidon.retry_on_stale(lambda: 1, attempts=0)


class LoginPage(rapidon.BasePage):
    USERNAME = (rapidon.By.ID, "username")
    PASSWORD = (rapidon.By.ID, "password")
    SUBMIT = (rapidon.By.ID, "login-btn")
    WELCOME = (rapidon.By.ID, "welcome")

    def login(self, user, password):
        self.type_text(self.USERNAME, user)
        self.type_text(self.PASSWORD, password)
        self.click(self.SUBMIT)
        return self


@unittest.skipUnless(driver_available(),
                     "no rapidon-driver available; round4 driver tests skipped")
class Round4DriverTest(unittest.TestCase):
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

    def test_base_page_login_flow(self):
        login = LoginPage(self.page, timeout=10)
        login.open(self.base + "/login")
        self.assertTrue(login.is_present(login.USERNAME))
        self.assertFalse(login.is_present((rapidon.By.ID, "nope")))
        login.login("demo", "rapidon")
        login.wait_text(login.WELCOME, "Welcome, demo")
        self.assertEqual(login.text_of(login.WELCOME), "Welcome, demo")
        login.wait_url_contains("/protected")

    def test_wait_for_request_and_response_and_timeout(self):
        self.page.goto(self.base + "/spa")
        self.page.clear_capture()
        self.page.find_element(rapidon.By.ID, "nav-items").click()
        response = rapidon.wait_for_response(
            self.page, url_contains="/api/items", status=200, timeout=10)
        self.assertEqual(response["status"], 200)
        request = self.page.wait_for_request(
            url_contains="/api/items", method="GET", timeout=5)
        self.assertIn("/api/items", request["url"])
        with self.assertRaises(rapidon.WaitTimeoutException) as ctx:
            rapidon.wait_for_response(self.page, url_contains="/never-called",
                                 timeout=0.6, poll_frequency=0.1)
        self.assertIn("capture holds", str(ctx.exception))

    def test_export_har_file_and_reimport(self):
        self.page.goto(self.base + "/js")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "session.har"
            document = self.page.export_har(path)
            self.assertGreaterEqual(len(document), 1)
            reloaded = rapidon.load_har(path)
            self.assertEqual(len(reloaded), len(document))
            summary = reloaded.summary()
            self.assertGreaterEqual(summary["entries"], 1)
            # No WebSocket events are fed by the engine yet: the
            # imported live HAR must honestly report none.
            self.assertEqual(reloaded.websocket_connections(), [])
            filtered = self.page.export_har(url_contains="/js")
            self.assertGreaterEqual(len(filtered), 1)
            for entry in filtered:
                self.assertIn("/js", entry["request"]["url"])

    def test_select_helper(self):
        self.page.goto(self.base + "/elements")
        select = rapidon.Select(self.page.find_element(rapidon.By.ID, "color"))
        self.assertFalse(select.is_multiple)
        self.assertEqual(
            [o.get_attribute("value") for o in select.options],
            ["red", "green"])
        self.assertEqual(
            select.first_selected_option.get_attribute("value"), "green")
        select.select_by_value("red")
        self.assertEqual(
            select.first_selected_option.get_attribute("value"), "red")
        select.select_by_visible_text("Green")
        self.assertEqual(
            select.first_selected_option.get_attribute("value"), "green")
        select.select_by_index(0)
        self.assertEqual(
            select.first_selected_option.get_attribute("value"), "red")
        with self.assertRaises(rapidon.NoSuchElementException):
            select.select_by_value("blue")
        with self.assertRaises(ValueError):
            select.deselect_all()
        with self.assertRaises(ValueError):
            rapidon.Select(self.page.find_element(rapidon.By.ID, "text-input"))

    def test_shadow_root_open_and_closed(self):
        self.page.goto(self.base + "/shadow")
        host = self.page.find_element(rapidon.By.ID, "shadow-host")
        root = host.shadow_root
        button = root.find_element(rapidon.By.ID, "shadow-btn")
        self.assertEqual(button.text, "Shadow Button")
        self.assertEqual(
            root.find_element(rapidon.By.ID, "shadow-span").text, "Shadow Text")
        button.click()
        self.assertEqual(
            self.page.find_element(rapidon.By.ID, "shadow-result").text,
            "shadow clicked")
        # Final-8: closed shadow roots are implemented (driver-side
        # registry); assert the real closed tree is reachable instead
        # of the old NoSuchShadowRootException expectation.
        closed = self.page.find_element(rapidon.By.ID, "closed-host")
        closed_root = closed.shadow_root
        self.assertEqual(
            closed_root.find_element(rapidon.By.ID, "closed-span").text,
            "Closed Text")

    def test_switch_to_frame_alert_window(self):
        self.page.goto(self.base + "/frames")
        self.page.switch_to.frame("frameA")
        self.assertEqual(
            self.page.find_element(rapidon.By.ID, "inner-heading").text,
            "Inner Frame Heading")
        self.page.switch_to.default_content()
        self.assertEqual(
            self.page.find_element(rapidon.By.ID, "frames-heading").text,
            "Frames Test")

        self.page.goto(self.base + "/alerts")
        self.page.find_element(rapidon.By.ID, "alert-btn").click()
        alert = self.page.switch_to.alert
        self.assertEqual(alert.text, "Hello Alert")
        alert.accept()
        with self.assertRaises(rapidon.NoSuchAlertException):
            _ = self.page.switch_to.alert

        handle = self.browser.current_window_handle
        self.assertIn(handle, self.browser.window_handles)
        self.assertEqual(self.browser.name, "rapidon")

    def test_keys_enter_and_element_submit(self):
        self.page.goto(self.base + "/login")
        self.page.find_element(rapidon.By.ID, "username").send_keys("demo")
        password = self.page.find_element(rapidon.By.ID, "password")
        password.send_keys("rapidon" + rapidon.Keys.ENTER)
        welcome = rapidon.WebDriverWait(self.page, 10).until(
            rapidon.expected_conditions.text_to_be_present_in_element(
                (rapidon.By.ID, "welcome"), "Welcome, demo"))
        self.assertTrue(welcome)

    def test_action_chains_wheel_payload_and_perform(self):
        self.page.goto(self.base + "/actions")
        chains = rapidon.ActionChains(self.page).scroll_by_amount(0, 300)
        payload = chains.build()
        wheel = [s for s in payload if s["type"] == "wheel"]
        self.assertEqual(len(wheel), 1)
        self.assertEqual(wheel[0]["actions"][0]["deltaY"], 300)
        chains.perform()  # real driver wheel action, must not error

    def test_browser_delegations(self):
        self.browser.get(self.base + "/elements")
        self.assertEqual(self.browser.title, "Elements Test")
        self.browser.set_page_load_timeout(30)
        self.browser.set_script_timeout(30)
        timeouts = self.browser.get_timeouts()
        self.assertIn("pageLoad", timeouts)
        rect = self.browser.get_window_rect()
        self.assertIn("width", rect)
        self.assertIs(self.browser.page, self.browser._page)


if __name__ == "__main__":
    unittest.main()
