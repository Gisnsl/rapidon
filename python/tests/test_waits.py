"""WebDriverWait + expected conditions against a real driver.

Note on delayed DOM: this engine fires JS timers while it is actively
waiting (navigation / execute_async_script), not while idle between
commands, so the delayed-element test mutates the DOM from another
thread through the same real session — the wait still has to poll the
live driver until the element genuinely appears.
"""
import threading
import time
import unittest

from driver_helper import driver_available, start_testserver

import rapidon
from rapidon import expected_conditions as EC


@unittest.skipUnless(driver_available(),
                     "no rapidon-driver available; wait tests skipped")
class WebDriverWaitTest(unittest.TestCase):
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

    def test_presence_waits_for_delayed_element(self):
        self.page.goto(self.base + "/elements")

        def add_later():
            time.sleep(0.6)
            self.page.execute_script(
                "var d=document.createElement('div');d.id='late-el';"
                "d.textContent='arrived';document.body.appendChild(d);")

        threading.Thread(target=add_later).start()
        started = time.monotonic()
        element = rapidon.WebDriverWait(self.page, 5, poll_frequency=0.1).until(
            EC.presence_of_element_located((rapidon.By.ID, "late-el")))
        self.assertEqual(element.text, "arrived")
        self.assertGreaterEqual(time.monotonic() - started, 0.5)

    def test_visibility_and_clickable(self):
        self.page.goto(self.base + "/elements")
        box = rapidon.WebDriverWait(self.page, 5).until(
            EC.visibility_of_element_located((rapidon.By.CLASS_NAME, "box")))
        self.assertEqual(box.text, "Box One")
        button = rapidon.WebDriverWait(self.page, 5).until(
            EC.element_to_be_clickable((rapidon.By.ID, "counter-btn")))
        button.click()
        self.assertTrue(rapidon.WebDriverWait(self.page, 5).until(
            EC.text_to_be_present_in_element((rapidon.By.ID, "counter"), "1")))

    def test_invisibility_and_until_not(self):
        self.page.goto(self.base + "/elements")
        self.assertTrue(rapidon.WebDriverWait(self.page, 5).until(
            EC.invisibility_of_element_located((rapidon.By.ID, "hidden-div"))))
        self.assertTrue(rapidon.WebDriverWait(self.page, 5).until(
            EC.invisibility_of_element_located((rapidon.By.ID, "no-such-id"))))
        self.assertFalse(rapidon.WebDriverWait(self.page, 5).until_not(
            EC.presence_of_all_elements_located((rapidon.By.ID, "no-such-id"))))

    def test_disabled_is_not_clickable_and_times_out(self):
        self.page.goto(self.base + "/elements")
        with self.assertRaises(rapidon.TimeoutException) as ctx:
            rapidon.WebDriverWait(self.page, 0.8, poll_frequency=0.1).until(
                EC.element_to_be_clickable((rapidon.By.ID, "disabled-btn")),
                message="disabled button to become clickable")
        self.assertEqual(ctx.exception.timeout, 0.8)
        self.assertIn("disabled button", str(ctx.exception))

    def test_timeout_carries_last_error(self):
        self.page.goto(self.base + "/")
        with self.assertRaises(rapidon.WaitTimeoutException) as ctx:
            rapidon.WebDriverWait(self.page, 0.6, poll_frequency=0.1).until(
                EC.presence_of_element_located((rapidon.By.ID, "never-there")))
        self.assertIsInstance(ctx.exception.last_error,
                              rapidon.NoSuchElementException)

    def test_title_and_url_conditions(self):
        self.page.goto(self.base + "/js")
        wait = rapidon.WebDriverWait(self.page, 5)
        self.assertTrue(wait.until(EC.title_is("JS DOM Test")))
        self.assertTrue(wait.until(EC.title_contains("DOM")))
        self.assertTrue(wait.until(EC.url_contains("/js")))
        self.assertTrue(wait.until(EC.url_matches(r"/js$")))
        self.assertTrue(wait.until(EC.url_to_be(self.base + "/js")))

    def test_text_in_value_and_selected(self):
        self.page.goto(self.base + "/elements")
        wait = rapidon.WebDriverWait(self.page, 5)
        self.assertTrue(wait.until(EC.text_to_be_present_in_element_value(
            (rapidon.By.ID, "text-input"), "preset")))
        self.assertTrue(wait.until(
            EC.element_located_to_be_selected((rapidon.By.ID, "choice-a"))))
        elements = wait.until(EC.presence_of_all_elements_located(
            (rapidon.By.CLASS_NAME, "box")))
        self.assertEqual([e.text for e in elements],
                         ["Box One", "Box Two"])

    def test_staleness_after_navigation(self):
        self.page.goto(self.base + "/elements")
        box = self.page.find_element(rapidon.By.ID, "text-input")
        self.page.goto(self.base + "/")
        self.assertTrue(rapidon.WebDriverWait(self.page, 5).until(
            EC.staleness_of(box)))

    def test_wait_on_browser_object(self):
        self.browser.get(self.base + "/login")
        element = rapidon.WebDriverWait(self.browser, 5).until(
            EC.presence_of_element_located((rapidon.By.ID, "username")))
        self.assertEqual(element.tag_name, "input")
        self.assertTrue(rapidon.WebDriverWait(self.browser, 5).until(
            EC.url_contains("/login")))


class WaitUnitTest(unittest.TestCase):
    """Polling mechanics with plain callables (no driver needed)."""

    def test_until_returns_first_truthy(self):
        calls = {"n": 0}

        def condition(_driver):
            calls["n"] += 1
            return "done" if calls["n"] >= 3 else False

        result = rapidon.WebDriverWait(object(), 5,
                                  poll_frequency=0.01).until(condition)
        self.assertEqual(result, "done")
        self.assertEqual(calls["n"], 3)

    def test_non_ignored_exception_propagates(self):
        def condition(_driver):
            raise ValueError("boom")

        with self.assertRaises(ValueError):
            rapidon.WebDriverWait(object(), 5,
                             poll_frequency=0.01).until(condition)


if __name__ == "__main__":
    unittest.main()
