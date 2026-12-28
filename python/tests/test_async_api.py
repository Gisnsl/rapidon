"""Async API against a real driver; event loop must stay unblocked."""
import asyncio
import time
import unittest

from driver_helper import driver_available, start_testserver

import rapidon
from rapidon import expected_conditions as EC


@unittest.skipUnless(driver_available(),
                     "no rapidon-driver available; async tests skipped")
class AsyncApiTest(unittest.IsolatedAsyncioTestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    async def test_goto_find_click_title(self):
        async with await rapidon.launch_async(
                allow_private_network=True) as browser:
            page = browser.new_page()
            await page.goto(self.base + "/js")
            self.assertEqual(await page.title(), "JS DOM Test")
            self.assertTrue((await page.url()).endswith("/js"))
            button = await page.find_element(rapidon.By.ID, "mutate-btn")
            await button.click()
            heading = await page.find_element(rapidon.By.ID, "heading")
            self.assertEqual(await heading.text(), "After JS")
            self.assertTrue(await heading.is_displayed())
        self.assertTrue(browser.sync.closed)

    async def test_event_loop_not_blocked_during_script(self):
        ticks = 0
        stop = False

        async def heartbeat():
            nonlocal ticks
            while not stop:
                ticks += 1
                await asyncio.sleep(0.05)

        task = asyncio.create_task(heartbeat())
        try:
            async with await rapidon.launch_async(
                    allow_private_network=True) as browser:
                page = browser.new_page()
                await page.goto(self.base + "/js")
                before = ticks
                started = time.monotonic()
                result = await page.execute_async_script(
                    "var cb=arguments[arguments.length-1];"
                    "setTimeout(function(){cb(42);},800);")
                elapsed = time.monotonic() - started
                self.assertEqual(result, 42)
                self.assertGreaterEqual(elapsed, 0.7)
                # The heartbeat kept running while the driver waited.
                self.assertGreaterEqual(ticks - before, 5)
        finally:
            stop = True
            await task

    async def test_wait_until_and_capture(self):
        async with await rapidon.launch_async(
                allow_private_network=True) as browser:
            page = browser.new_page()
            await page.goto(self.base + "/spa")
            nav = await page.wait_until(
                EC.element_to_be_clickable((rapidon.By.ID, "nav-items")),
                timeout=5)
            self.assertIsInstance(nav, rapidon.AsyncElement)
            await nav.click()
            await page.wait_until(
                EC.text_to_be_present_in_element((rapidon.By.ID, "view"),
                                                 "alpha"),
                timeout=5)
            api = await page.get_responses(url_contains="/api/items")
            self.assertTrue(api)
            self.assertEqual(api[-1]["status"], 200)
            har = await page.har()
            self.assertEqual(har["log"]["version"], "1.2")

    async def test_wait_until_timeout(self):
        async with await rapidon.launch_async(
                allow_private_network=True) as browser:
            page = browser.new_page()
            await page.goto(self.base + "/")
            with self.assertRaises(rapidon.TimeoutException):
                await page.wait_until(
                    EC.presence_of_element_located((rapidon.By.ID, "never")),
                    timeout=0.6, poll_frequency=0.1)

    async def test_concurrent_tasks_share_session_safely(self):
        async with await rapidon.launch_async(
                allow_private_network=True) as browser:
            page = browser.new_page()
            await page.goto(self.base + "/")
            results = await asyncio.gather(
                page.execute_script("return 1 + 1;"),
                page.execute_script("return 2 + 2;"),
                page.title(),
            )
            self.assertEqual(results, [2, 4, "RAPIDON Test Index"])


if __name__ == "__main__":
    unittest.main()
