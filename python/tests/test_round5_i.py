"""Round 5 agent I (ط) tests: Python SDK exposure of round-5f
capabilities — userDataDir, platform, browserVersion, screen,
fingerprint, CDP endpoint, auth token, pageLoadStrategy,
acceptInsecureCerts — sync + async, against the real driver and
test server. No mocks. Timing proof for pageLoadStrategy
none/eager lives in tests/round5_f_driver_test.py (C22); here the
SDK wiring + capability echo + usable page are asserted.
"""
import asyncio
import os
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import rapidon  # noqa: E402
from driver_helper import driver_available, start_testserver  # noqa: E402


class ProfileValidationTest(unittest.TestCase):
    """Client-side validation, no driver needed."""

    def test_invalid_platform_strategy_screen(self):
        with self.assertRaises(ValueError):
            rapidon.launch(platform="plan9")
        with self.assertRaises(ValueError):
            rapidon.launch(page_load_strategy="whenever")
        with self.assertRaises(ValueError):
            rapidon.launch(screen=(0, 900))
        with self.assertRaises(ValueError):
            rapidon.launch(profile=rapidon.Profile(viewport=(800,)))


@unittest.skipUnless(driver_available(), "no rapidon-driver binary")
class Round5fSdkTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def launch(self, **kwargs):
        kwargs.setdefault("allow_private_network", True)
        external = os.environ.get("RAPIDON_DRIVER_URL")
        if external:
            kwargs.setdefault("driver_url", external)
        return rapidon.launch(**kwargs)

    def test_identity_screen_fingerprint_cdp_sync(self):
        with self.launch(platform="windows", browser_version=145,
                         screen=(1600, 900),
                         viewport=(1000, 700)) as browser:
            page = browser.new_page()
            result = page.goto(self.base + "/js")
            self.assertEqual(result.status_code, 200)
            ident = page.execute_script(
                "return {ua: navigator.userAgent,"
                " platform: navigator.platform,"
                " uad: navigator.userAgentData"
                "   ? navigator.userAgentData.platform : null,"
                " screen: [screen.width, screen.height]};")
            self.assertIn("Chrome/145", ident["ua"])
            self.assertIn("Windows", ident["ua"])
            self.assertEqual(ident["platform"], "Win32")
            self.assertEqual(ident["uad"], "Windows")
            self.assertEqual(ident["screen"], [1600, 900])
            echoed = browser.capabilities["rapidon:options"]
            self.assertEqual(echoed["platform"], "windows")
            self.assertEqual(echoed["browserVersion"], "145")
            # Fingerprint self-check (E10).
            fingerprint = browser.fingerprint()
            self.assertTrue(fingerprint["consistent"], fingerprint)
            self.assertEqual(fingerprint["chromeMajor"], "145")
            self.assertEqual(fingerprint["mismatches"], [])
            self.assertEqual(page.fingerprint()["chromeMajor"], "145")
            # CDP endpoint on the same session/page (H1).
            self.assertTrue(browser.cdp_url
                            and "/cdp" in browser.cdp_url)
            cdp = browser.cdp()
            self.assertIn("rapidon",
                          cdp.get_version()["product"])
            self.assertEqual(
                cdp.evaluate("document.title"), "JS DOM Test")
            cdp.navigate_page(self.base + "/elements")
            self.assertTrue(page.url.endswith("/elements"))
            with self.assertRaises(rapidon.CDPException) as ctx:
                cdp.command("Bogus.method")
            self.assertEqual(ctx.exception.error, "-32601")

    def test_user_data_dir_persistence(self):
        with tempfile.TemporaryDirectory() as tmp:
            profile_dir = Path(tmp) / "profile"
            with self.launch(user_data_dir=profile_dir) as browser:
                page = browser.new_page()
                page.goto(self.base + "/set-cookie"
                          "?name=persist&value=abc123")
                page.execute_script(
                    "localStorage.setItem('k', 'v42'); return true;")
            self.assertTrue((profile_dir / "cookies.json").exists())
            # New driver process (spawned) or new session: storage
            # must survive via the profile directory alone.
            with self.launch(
                    profile=rapidon.Profile(
                        user_data_dir=str(profile_dir))) as browser:
                page = browser.new_page()
                page.goto(self.base + "/js")
                self.assertEqual(page.execute_script(
                    "return localStorage.getItem('k');"), "v42")
                cookies = {c["name"]: c["value"]
                           for c in page.get_cookies()}
                self.assertEqual(cookies.get("persist"), "abc123")

    def test_page_load_strategies(self):
        for strategy in ("none", "eager", "normal"):
            with self.launch(
                    page_load_strategy=strategy) as browser:
                self.assertEqual(
                    browser.capabilities["pageLoadStrategy"], strategy)
                page = browser.new_page()
                page.goto(self.base + "/js")
                # Page fully usable after any strategy.
                self.assertEqual(page.title, "JS DOM Test")
                self.assertEqual(page.execute_script(
                    "return 6 * 7;"), 42)

    def test_accept_insecure_certs(self):
        openssl = shutil.which("openssl")
        if not openssl:
            self.skipTest("openssl not available for self-signed cert")
        with tempfile.TemporaryDirectory() as tmp:
            cert = os.path.join(tmp, "cert.pem")
            key = os.path.join(tmp, "key.pem")
            subprocess.run(
                [openssl, "req", "-x509", "-newkey", "rsa:2048",
                 "-keyout", key, "-out", cert, "-days", "1", "-nodes",
                 "-subj", "/CN=127.0.0.1",
                 "-addext", "subjectAltName=IP:127.0.0.1"],
                check=True, capture_output=True)

            class Handler(BaseHTTPRequestHandler):
                def do_GET(self):
                    body = b"<title>tls</title>ok"
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

                def log_message(self, *args):
                    pass

            httpd = HTTPServer(("127.0.0.1", 0), Handler)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(cert, key)
            httpd.socket = context.wrap_socket(httpd.socket,
                                               server_side=True)
            threading.Thread(target=httpd.serve_forever,
                             daemon=True).start()
            url = f"https://127.0.0.1:{httpd.server_address[1]}/"
            try:
                # Default: verification on, self-signed rejected.
                with self.launch() as browser:
                    with self.assertRaises(Exception):
                        browser.new_page().goto(url)
                # Opt-in per session: accepted, echo verified.
                with self.launch(
                        accept_insecure_certs=True) as browser:
                    self.assertIs(
                        browser.capabilities["acceptInsecureCerts"],
                        True)
                    page = browser.new_page()
                    page.goto(url)
                    self.assertEqual(page.title, "tls")
            finally:
                httpd.shutdown()
                httpd.server_close()

    @unittest.skipIf(os.environ.get("RAPIDON_DRIVER_URL"),
                     "auth spawn test needs SDK-spawned driver")
    def test_auth_token_spawn_and_reject(self):
        with rapidon.launch(allow_private_network=True,
                       auth_token="s3cret-token") as browser:
            page = browser.new_page()
            page.goto(self.base + "/js")
            self.assertEqual(page.title, "JS DOM Test")
            base_url = browser._client.base_url
            # CDP handshake carries the token (header form).
            self.assertIn("rapidon",
                          browser.cdp().get_version()["product"])
            # No token / wrong token: 401, no session.
            for bad in (None, "wrong-token"):
                with self.assertRaises(rapidon.WebDriverException) as ctx:
                    rapidon.launch(base_url, allow_private_network=True,
                              auth_token=bad or "")
                self.assertEqual(ctx.exception.status, 401)
            # CDP without token is refused at upgrade.
            with self.assertRaises(rapidon.RapidonConnectionError):
                rapidon.CDPClient.connect(browser.cdp_url)
            with rapidon.CDPClient.connect(
                    browser.cdp_url,
                    auth_token="s3cret-token") as cdp:
                self.assertIn("rapidon",
                              cdp.get_version()["product"])

    def test_async_identity_fingerprint_cdp(self):
        async def run():
            kwargs = {"allow_private_network": True,
                      "platform": "linux", "browser_version": "145",
                      "screen": (1600, 900),
                      "page_load_strategy": "eager"}
            external = os.environ.get("RAPIDON_DRIVER_URL")
            if external:
                kwargs["driver_url"] = external
            async with await rapidon.launch_async(**kwargs) as browser:
                page = browser.new_page()
                result = await page.goto(self.base + "/js")
                self.assertEqual(result.status_code, 200)
                fingerprint = await browser.fingerprint()
                self.assertTrue(fingerprint["consistent"], fingerprint)
                self.assertEqual(fingerprint["chromeMajor"], "145")
                self.assertTrue(browser.cdp_url
                                and "/cdp" in browser.cdp_url)
                self.assertIn(
                    "rapidon",
                    browser.cdp().get_version()["product"])
                ua = await page.execute_script(
                    "return navigator.userAgent;")
                self.assertIn("Chrome/145", ua)
                self.assertIn("Linux", ua)
        asyncio.run(run())


if __name__ == "__main__":
    unittest.main()
