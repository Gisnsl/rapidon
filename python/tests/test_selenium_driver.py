"""rapidon.selenium_driver(): one call -> Selenium session -> quit()
terminates the spawned rapidon-driver (task 13).

Real driver, real Selenium, real local test server; nothing mocked.
Skipped with the reason printed when Selenium is not installed (it is
not a RAPIDON dependency) or no rapidon-driver binary is available.
"""
import sys
import unittest
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import rapidon  # noqa: E402
from driver_helper import driver_binary, start_testserver  # noqa: E402

try:
    import selenium  # noqa: F401
    _SELENIUM = True
except ImportError:
    _SELENIUM = False


@unittest.skipUnless(_SELENIUM,
                     "selenium not installed (not a RAPIDON dependency); "
                     "selenium_driver untested this run")
@unittest.skipUnless(driver_binary(),
                     "no rapidon-driver binary available; "
                     "selenium_driver untested this run")
class SeleniumDriverTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def test_one_call_session_then_quit_kills_driver(self):
        driver = rapidon.selenium_driver(allow_private_network=True)
        process = driver.rapidon_driver_process
        try:
            # Honest identity, real session, real navigation.
            self.assertEqual(driver.capabilities["browserName"], "rapidon")
            self.assertIsNone(process.poll())
            driver.get(self.base + "/")
            self.assertEqual(driver.title, "RAPIDON Test Index")
            with urllib.request.urlopen(
                    driver.rapidon_driver_url + "/status",
                    timeout=2) as response:
                self.assertEqual(response.status, 200)
        finally:
            driver.quit()
        # quit() terminated the spawned driver: process reaped and the
        # port no longer answers. A second quit() is a no-op.
        self.assertIsNotNone(process.poll())
        with self.assertRaises(urllib.error.URLError):
            urllib.request.urlopen(driver.rapidon_driver_url + "/status",
                                   timeout=2)
        driver.quit()

    def test_explicit_bad_driver_path_is_an_error_not_a_fallback(self):
        with self.assertRaises(rapidon.DriverNotFoundError):
            rapidon.selenium_driver(
                driver_path="/nonexistent/rapidon-driver")


if __name__ == "__main__":
    unittest.main()
