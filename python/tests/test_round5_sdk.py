"""Round 5 SDK tests: BiDi client, virtual authenticator, round-4
driver surface in sync+async SDK. Real driver, no mocks."""
import asyncio
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import rapidon  # noqa: E402
from driver_helper import (driver_available, spawn_shared_driver,  # noqa: E402
                           start_testserver)


@unittest.skipUnless(driver_available(), "no rapidon-driver binary")
class Round5SdkTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server, cls.base = start_testserver()
        cls.driver_url, cls.process = spawn_shared_driver()

    @classmethod
    def tearDownClass(cls):
        if cls.process is not None:
            cls.process.terminate()
        cls.server.shutdown()

    def launch(self, **kwargs):
        return rapidon.launch(self.driver_url, allow_private_network=True,
                         **kwargs)

    def test_bidi_client_events_and_script(self):
        with self.launch(bidi=True) as browser:
            self.assertTrue(browser.bidi_url.startswith("ws://"))
            bidi = browser.bidi()
            self.assertTrue(bidi.session_status()["ready"])
            bidi.subscribe(["browsingContext.load", "log.entryAdded"])
            page = browser.new_page()
            page.goto(self.base + "/js")
            event = bidi.wait_for_event("browsingContext.load", timeout=10)
            self.assertTrue(event["params"]["url"].endswith("/js"))
            result = bidi.script_evaluate("document.title")
            self.assertEqual(result, {"type": "string",
                                      "value": "JS DOM Test"})
            result = bidi.script_call_function(
                "(a, b) => a * b",
                [{"type": "number", "value": 6},
                 {"type": "number", "value": 7}])
            self.assertEqual(result, {"type": "number", "value": 42})
            page.execute_script("console.log('sdk-bidi-log'); return 1")
            event = bidi.wait_for_event("log.entryAdded", timeout=10)
            self.assertIn("sdk-bidi-log", event["params"]["text"])
            tree = bidi.get_tree()
            self.assertEqual(len(tree), 1)
            # Network interception (round 5h): a matching fetch pauses
            # before it is sent and provideResponse answers it.
            import threading
            bidi.subscribe(["network.beforeRequestSent"])
            intercept = bidi.command("network.addIntercept", {
                "phases": ["beforeRequestSent"],
                "urlPatterns": [{"type": "string",
                                 "pattern": "/sdk-intercepted"}],
            })["intercept"]
            self.assertTrue(intercept)
            fetched = {}

            def do_fetch():
                fetched["value"] = page.execute_async_script(
                    "const cb = arguments[arguments.length - 1];"
                    "fetch('/sdk-intercepted').then(r => r.text())"
                    ".then(t => cb(t))"
                    ".catch(e => cb('ERR ' + e.message));")

            thread = threading.Thread(target=do_fetch)
            thread.start()
            # Buffered events from earlier in the session (the /js
            # navigation) are delivered on subscribe (round 9,
            # spec semantics); wait for the blocked one specifically.
            event = bidi.wait_for_event("network.beforeRequestSent",
                                        timeout=15)
            while not event["params"].get("isBlocked"):
                event = bidi.wait_for_event(
                    "network.beforeRequestSent", timeout=15)
            self.assertTrue(event["params"]["isBlocked"])
            self.assertEqual(event["params"]["intercepts"], [intercept])
            bidi.command("network.provideResponse", {
                "request": event["params"]["request"]["request"],
                "statusCode": 200,
                "headers": [{"name": "content-type",
                             "value": {"type": "string",
                                       "value": "text/plain"}}],
                "body": {"type": "string", "value": "sdk-provided"}})
            thread.join(timeout=20)
            self.assertEqual(fetched.get("value"), "sdk-provided")
            bidi.command("network.removeIntercept",
                         {"intercept": intercept})
            # Response-phase pause is implemented (round5-k/6b):
            # registering a responseStarted intercept succeeds.
            response_intercept = bidi.command(
                "network.addIntercept",
                {"phases": ["responseStarted"],
                 "urlPatterns": []})["intercept"]
            self.assertTrue(response_intercept)
            bidi.command("network.removeIntercept",
                         {"intercept": response_intercept})

    def test_bidi_requires_launch_flag(self):
        with self.launch() as browser:
            self.assertIsNone(browser.bidi_url)
            with self.assertRaises(rapidon.UnsupportedOperationException):
                browser.bidi()

    def test_virtual_authenticator_sdk(self):
        with self.launch() as browser:
            page = browser.new_page()
            auth_id = page.add_virtual_authenticator(
                has_resident_key=True, has_user_verification=True,
                is_user_verified=True)
            page.goto(self.base + "/")
            created = page.execute_async_script("""
                const cb = arguments[arguments.length - 1];
                const challenge = new Uint8Array(32);
                crypto.getRandomValues(challenge);
                navigator.credentials.create({publicKey: {
                  challenge,
                  rp: {name: "T", id: location.hostname},
                  user: {id: new TextEncoder().encode("u1"),
                         name: "u", displayName: "U"},
                  pubKeyCredParams: [{type: "public-key", alg: -7}],
                }}).then(c => cb(c.id))
                  .catch(e => cb("ERR " + e.name + ": " + e.message));
            """)
            self.assertNotIn("ERR", str(created))
            credentials = page.get_credentials(auth_id)
            self.assertEqual(len(credentials), 1)
            assertion = page.execute_async_script("""
                const cb = arguments[arguments.length - 1];
                const challenge = new Uint8Array(32);
                crypto.getRandomValues(challenge);
                navigator.credentials.get({publicKey: {
                  challenge, rpId: location.hostname,
                }}).then(c => cb(c.id))
                  .catch(e => cb("ERR " + e.name + ": " + e.message));
            """)
            self.assertEqual(assertion, created)
            self.assertEqual(page.get_credentials(auth_id)[0]["signCount"], 1)
            page.remove_virtual_authenticator(auth_id)
            self.assertEqual(page.virtual_authenticators(), [])

    def test_round4_surface_sync(self):
        with self.launch() as browser:
            page = browser.new_page()
            page.goto(self.base + "/elements")
            self.assertEqual(page.log_types(), ["browser"])
            page.execute_script("console.log('sdk-log'); return 1")
            page.goto(self.base + "/elements")
            page.execute_script("console.log('sdk-log-2'); return 1")
            messages = [e["message"] for e in page.get_log()]
            self.assertTrue(any("sdk-log" in m for m in messages),
                            messages)
            page.set_clipboard("clip-text")
            self.assertEqual(page.get_clipboard(), "clip-text")
            page.storage_set("k1", "v1")
            self.assertEqual(page.storage_get("k1"), "v1")
            self.assertEqual(page.storage_all().get("k1"), "v1")
            page.storage_remove("k1")
            self.assertIsNone(page.storage_get("k1"))
            rule = page.mock_url("*/api/items", body='{"mocked": true}',
                                 headers={"Content-Type": "application/json"})
            body = page.execute_async_script("""
                const cb = arguments[arguments.length - 1];
                fetch('/api/items').then(r => r.text()).then(cb)
                  .catch(e => cb('ERR ' + e));
            """)
            self.assertIn("mocked", str(body))
            page.delete_intercept_rule(rule)
            page.set_permission("geolocation", "granted")
            self.assertEqual(page.get_permissions().get("geolocation"),
                             "granted")
            page.set_media(color_scheme="dark")
            self.assertEqual(page.get_media()["colorScheme"], "dark")
            page.set_media(color_scheme="light")
            self.assertIn(page.get_orientation(),
                          ("portrait-primary", "landscape-primary"))
            element = page.find_element(rapidon.By.CSS_SELECTOR, "input")
            self.assertTrue(element.aria_role)

    def test_async_round5_surface(self):
        async def run():
            browser = await rapidon.launch_async(
                self.driver_url, allow_private_network=True, bidi=True)
            try:
                self.assertTrue(browser.bidi_url.startswith("ws://"))
                page = browser.new_page()
                await page.goto(self.base + "/elements")
                self.assertEqual(await page.title(), "Elements Test")
                await page.set_clipboard("async-clip")
                self.assertEqual(await page.get_clipboard(), "async-clip")
                await page.storage_set("ak", "av")
                self.assertEqual(await page.storage_get("ak"), "av")
                auth_id = await page.add_virtual_authenticator()
                self.assertTrue(auth_id)
                await page.remove_virtual_authenticator(auth_id)
                handles = await page.window_handles()
                self.assertEqual(len(handles), 1)
                element = await page.find_element(rapidon.By.CSS_SELECTOR,
                                                  "input")
                self.assertTrue(await element.aria_role())
                await page.set_offline(True)
                self.assertTrue(
                    (await page.get_network_conditions())["offline"])
                await page.set_offline(False)
            finally:
                await browser.close()
        asyncio.run(run())


if __name__ == "__main__":
    unittest.main()
