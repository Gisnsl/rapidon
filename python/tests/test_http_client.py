"""Real tests: rapidon.get/post/Session against the local RAPIDON test server.

The server is started in-process on an ephemeral port; every request below
is a real HTTP round-trip. No mocks.
"""
import sys
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))          # python/
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))                    # server.py

import rapidon  # noqa: E402
import server as testserver  # noqa: E402


class HttpClientTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = testserver.make_server("127.0.0.1", 0)
        cls.base = f"http://127.0.0.1:{cls.server.server_address[1]}"
        cls.thread = threading.Thread(target=cls.server.serve_forever,
                                      daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def test_get_index(self):
        r = rapidon.get(self.base + "/")
        self.assertEqual(r.status_code, 200)
        self.assertIn("RAPIDON Test Server", r.text)
        self.assertIn("text/html", r.headers.get("Content-Type", ""))

    def test_get_json_api(self):
        r = rapidon.get(self.base + "/api/items")
        self.assertEqual(r.json()["count"], 3)
        self.assertEqual(r.json()["items"][0]["name"], "alpha")

    def test_post_json_echo(self):
        r = rapidon.post(self.base + "/api/echo", json={"hello": "world", "n": 7})
        self.assertEqual(r.json()["method"], "POST")
        self.assertEqual(r.json()["json"], {"hello": "world", "n": 7})

    def test_post_form_echo(self):
        r = rapidon.post(self.base + "/form-echo", data={"a": "1", "b": "two"})
        self.assertEqual(r.json()["form"], {"a": "1", "b": "two"})

    def test_params(self):
        r = rapidon.get(self.base + "/api/echo", params={"q": "x y"})
        self.assertEqual(r.json()["query"], {"q": "x y"})

    def test_redirect_chain_followed(self):
        r = rapidon.get(self.base + "/redirect/1")
        self.assertEqual(r.status_code, 200)
        self.assertTrue(r.url.endswith("/redirect/final"))
        self.assertIn("Redirect final", r.text)

    def test_set_cookie_and_session_persistence(self):
        with rapidon.Session() as s:
            r = s.get(self.base + "/set-cookie",
                      params={"name": "flavor", "value": "mint"})
            self.assertEqual(r.cookies.get("flavor"), "mint")
            r2 = s.get(self.base + "/cookies")
            self.assertEqual(r2.json()["cookies"].get("flavor"), "mint")

    def test_login_flow_protected_page(self):
        with rapidon.Session() as s:
            blocked = s.get(self.base + "/protected")
            self.assertTrue(blocked.url.endswith("/login"))
            r = s.post(self.base + "/login",
                       data={"username": "demo", "password": "rapidon"})
            self.assertEqual(r.status_code, 200)
            self.assertTrue(r.url.endswith("/protected"))
            self.assertIn("Welcome, demo", r.text)

    def test_login_wrong_password(self):
        r = rapidon.post(self.base + "/login",
                    data={"username": "demo", "password": "wrong"})
        self.assertEqual(r.status_code, 401)
        self.assertIn("Invalid credentials", r.text)

    def test_gzip_decoded(self):
        r = rapidon.get(self.base + "/gzip")
        # stdlib keeps the header; native (reqwest) strips it after
        # decompression. Either way the body must be decoded JSON.
        self.assertIn(r.headers.get("Content-Encoding"), ("gzip", None))
        self.assertTrue(r.json()["gzip"])

    def test_404_is_response_not_exception(self):
        r = rapidon.get(self.base + "/no-such-page")
        self.assertEqual(r.status_code, 404)
        self.assertFalse(r.ok)
        with self.assertRaises(rapidon.HTTPStatusError):
            r.raise_for_status()

    def test_slow_endpoint_and_timeout(self):
        r = rapidon.get(self.base + "/slow", params={"seconds": "0.2"}, timeout=5)
        self.assertTrue(r.json()["slow"])
        with self.assertRaises(rapidon.RapidonTimeoutError):
            rapidon.get(self.base + "/slow", params={"seconds": "3"}, timeout=0.3)

    def test_connection_refused_is_clear_error(self):
        with self.assertRaises(rapidon.RapidonConnectionError):
            rapidon.get("http://127.0.0.1:1/", timeout=2)


if __name__ == "__main__":
    unittest.main()
