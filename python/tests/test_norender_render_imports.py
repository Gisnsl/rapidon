"""rapidon.norender / rapidon.render: Selenium usage, variant by import.

    from rapidon.norender import webdriver, By, Keys, Select
    driver = webdriver.Rapidon()

Import-surface and binary-resolution tests always run. Live tests use
the real variant binary + real Selenium + the local test server
(nothing mocked) and skip with the reason printed when Selenium or
that variant's binary is unavailable — a missing binary must be an
explicit DriverNotFoundError, never a silent run of the other build.
Point RAPIDON_NORENDER_DRIVER_PATH / RAPIDON_RENDER_DRIVER_PATH at the
built binaries to run the live legs.
"""
import os
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import rapidon  # noqa: E402
from rapidon import norender, render  # noqa: E402
from driver_helper import start_testserver  # noqa: E402

try:
    import selenium  # noqa: F401
    _SELENIUM = True
except ImportError:
    _SELENIUM = False

_MODULES = {"norender": norender, "render": render}
_OTHER = {"norender": "render", "render": "norender"}


def _live_binary(variant):
    try:
        return _MODULES[variant].find_binary()
    except rapidon.DriverNotFoundError:
        return None


class ImportSurfaceTest(unittest.TestCase):
    def test_both_modules_export_selenium_surface(self):
        for variant, module in _MODULES.items():
            with self.subTest(variant=variant):
                self.assertEqual(module.VARIANT, variant)
                for name in ("webdriver", "Driver", "By", "Keys",
                             "Select", "WebDriverWait",
                             "expected_conditions", "exceptions",
                             "ActionChains", "find_binary"):
                    self.assertTrue(hasattr(module, name), name)
                self.assertIs(module.webdriver.Rapidon, module.Driver)
                # Exactly webdriver.Rapidon(): the lowercase spelling
                # is not exposed on the public surface at all.
                self.assertFalse(hasattr(module.webdriver, "rapidon"))
                # Our product, our name: no foreign browser name on
                # the public surface.
                self.assertFalse(hasattr(module.webdriver, "Chrome"))
                self.assertFalse(hasattr(module, "ChromeOptions"))
                self.assertEqual(module.By.ID, "id")
                self.assertEqual(module.By.CSS_SELECTOR, "css selector")
                self.assertTrue(module.Keys.ENTER)
                self.assertTrue(
                    hasattr(module.exceptions, "NoSuchElementException"))
                self.assertTrue(hasattr(
                    module.expected_conditions,
                    "presence_of_element_located"))

    def test_variants_are_distinct_drivers(self):
        self.assertIsNot(norender.Driver, render.Driver)
        self.assertIsNot(norender.webdriver, render.webdriver)

    @unittest.skipUnless(_SELENIUM, "selenium not installed")
    def test_surface_is_seleniums_own_when_installed(self):
        # So `except exceptions.NoSuchElementException` catches exactly
        # what the Selenium session raises.
        from selenium.webdriver.common.by import By as SeleniumBy
        from selenium.common import exceptions as selenium_exceptions
        for module in _MODULES.values():
            self.assertIs(module.By, SeleniumBy)
            self.assertIs(module.exceptions, selenium_exceptions)
            self.assertIsNotNone(module.Options)
            self.assertIsNotNone(module.webdriver.Options())


class BinaryResolutionTest(unittest.TestCase):
    def test_explicit_bad_path_is_error_not_fallback(self):
        for module in _MODULES.values():
            with self.assertRaises(rapidon.DriverNotFoundError):
                module.find_binary("/nonexistent/rapidon-driver-x")

    def test_variant_env_var_wins_and_must_exist(self):
        for variant, module in _MODULES.items():
            env = {f"RAPIDON_{variant.upper()}_DRIVER_PATH":
                   "/nonexistent/rapidon-driver-" + variant}
            with mock.patch.dict(os.environ, env, clear=False):
                with self.assertRaises(rapidon.DriverNotFoundError) as ctx:
                    module.find_binary()
            self.assertIn(variant, str(ctx.exception))

    def test_generic_env_naming_other_variant_is_refused(self):
        # RAPIDON_DRIVER_PATH pointing at the norender build must not
        # silently serve `from rapidon.render import ...` (and reverse).
        for variant, module in _MODULES.items():
            other = _OTHER[variant]
            env = {"RAPIDON_DRIVER_PATH":
                   f"/opt/rapidon/rapidon-driver-{other}"}
            # Remove the variant-specific override so the generic one
            # is what gets judged.
            with mock.patch.dict(os.environ, env, clear=False):
                os.environ.pop(
                    f"RAPIDON_{variant.upper()}_DRIVER_PATH", None)
                with self.assertRaises(rapidon.DriverNotFoundError) as ctx:
                    module.find_binary()
            self.assertIn(other, str(ctx.exception))
            self.assertIn(variant, str(ctx.exception))

    def test_search_never_returns_other_variant(self):
        # With no env guidance, whatever the search finds (checkout
        # build, PATH, package dir) must name this variant; finding
        # nothing is an explicit error listing searched locations.
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("RAPIDON_")}
        # Resolution only: never trigger a real self-build here
        # (test_bootstrap covers that path).
        env["RAPIDON_NO_SELF_BUILD"] = "1"
        for variant, module in _MODULES.items():
            with mock.patch.dict(os.environ, env, clear=True):
                try:
                    found = module.find_binary()
                except rapidon.DriverNotFoundError as exc:
                    self.assertIn("searched", str(exc))
                    self.assertIn(f"rapidon-driver-{variant}",
                                  str(exc))
                else:
                    # Bundled layout names the variant in the path
                    # (bin/<platform>/<variant>/rapidon-driver).
                    self.assertIn(variant, found)


def _live_test_class(variant):
    module = _MODULES[variant]

    @unittest.skipUnless(
        _SELENIUM, "selenium not installed (not a RAPIDON dependency); "
                   f"{variant} live leg untested this run")
    @unittest.skipUnless(
        _live_binary(variant),
        f"no rapidon-driver-{variant} binary resolvable; "
        f"{variant} live leg untested this run")
    class LiveVariantTest(unittest.TestCase):
        @classmethod
        def setUpClass(cls):
            cls.server, cls.base = start_testserver()

        @classmethod
        def tearDownClass(cls):
            cls.server.shutdown()
            cls.server.server_close()

        def test_selenium_style_session(self):
            webdriver, By, Keys = module.webdriver, module.By, module.Keys
            driver = webdriver.Rapidon(allow_private_network=True)
            process = driver.rapidon_driver_process
            try:
                self.assertEqual(driver.rapidon_variant, variant)
                binary_path = driver.rapidon_driver_binary
                if variant == "render":
                    self.assertNotIn("norender", binary_path)
                else:
                    self.assertIn("norender", binary_path)
                self.assertEqual(driver.capabilities["browserName"],
                                 "rapidon")
                driver.get(self.base + "/elements")
                self.assertEqual(driver.title, "Elements Test")

                box = module.WebDriverWait(driver, 10).until(
                    module.expected_conditions
                    .presence_of_element_located((By.ID, "text-input")))
                box.clear()
                box.send_keys("hello rapidon", Keys.TAB)
                self.assertEqual(box.get_attribute("value"),
                                 "hello rapidon")

                driver.find_element(By.ID, "counter-btn").click()
                self.assertEqual(
                    driver.find_element(By.ID, "counter").text, "1")

                select = module.Select(
                    driver.find_element(By.ID, "color"))
                select.select_by_value("red")
                self.assertEqual(
                    select.first_selected_option.get_attribute("value"),
                    "red")

                with self.assertRaises(
                        module.exceptions.NoSuchElementException):
                    driver.find_element(By.ID, "no-such-element")

                if variant == "render":
                    png = driver.get_screenshot_as_png()
                    self.assertTrue(png.startswith(b"\x89PNG"), png[:8])
                    pdf = driver.print_page()
                    import base64
                    self.assertTrue(
                        base64.b64decode(pdf).startswith(b"%PDF"))
                else:
                    # Norender refuses screenshot honestly; it must
                    # not fabricate one.
                    with self.assertRaises(
                            module.exceptions.WebDriverException):
                        driver.get_screenshot_as_png()
            finally:
                driver.quit()
            self.assertIsNotNone(process.poll())

        def test_driver_class_entry_point(self):
            driver = module.Driver(allow_private_network=True)
            try:
                driver.get(self.base + "/")
                self.assertEqual(driver.title, "RAPIDON Test Index")
            finally:
                driver.quit()

    LiveVariantTest.__name__ = f"Live{variant.capitalize()}Test"
    LiveVariantTest.__qualname__ = LiveVariantTest.__name__
    return LiveVariantTest


LiveNorenderTest = _live_test_class("norender")
LiveRenderTest = _live_test_class("render")


if __name__ == "__main__":
    unittest.main()
