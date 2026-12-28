"""FedCM is a declared permanent limitation (task 12, docs/WEBDRIVER.md).

Every W3C FedCM WebDriver command must fail explicitly and stably:
HTTP 500, error ``unsupported operation``, a message naming FedCM /
IdentityCredential — never a faked dialog, account list or success.
The session must stay usable afterwards. Real driver, no mocks;
skipped with the reason printed when no driver binary is available.
"""
import json
import sys
import unittest
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from driver_helper import driver_binary, spawn_shared_driver  # noqa: E402

# The eight FedCM extension commands (W3C FedCM, "User Agent
# Automation"): method, path suffix, request body.
FEDCM_COMMANDS = [
    ("POST", "fedcm/canceldialog", {}),
    ("POST", "fedcm/selectaccount", {"accountIndex": 0}),
    ("POST", "fedcm/clickdialogbutton", {"dialogButton": "ConfirmIdpLoginContinue"}),
    ("GET", "fedcm/accountlist", None),
    ("GET", "fedcm/gettitle", None),
    ("GET", "fedcm/getdialogtype", None),
    ("POST", "fedcm/setdelayenabled", {"enabled": False}),
    ("POST", "fedcm/resetcooldown", {}),
]


def _http(method, url, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        url, data=data, method=method,
        headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"{}")


@unittest.skipUnless(driver_binary(),
                     "no rapidon-driver binary available; "
                     "FedCM behaviour untested this run")
class FedCmUnsupportedTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.driver_url, cls.process = spawn_shared_driver()
        status, body = _http("POST", cls.driver_url + "/session", {
            "capabilities": {"alwaysMatch": {"browserName": "rapidon"}}})
        assert status == 200, body
        cls.session_id = body["value"]["sessionId"]
        cls.capabilities = body["value"].get("capabilities") or {}

    @classmethod
    def tearDownClass(cls):
        _http("DELETE", f"{cls.driver_url}/session/{cls.session_id}")
        if cls.process is not None:
            cls.process.terminate()
            cls.process.wait(timeout=5)

    def test_no_fedcm_support_advertised(self):
        # The driver must not claim the FedCM extension capability.
        self.assertNotEqual(
            self.capabilities.get("fedcm:extensionEnabled"), True)

    def test_every_fedcm_command_fails_explicitly_and_stably(self):
        for method, suffix, payload in FEDCM_COMMANDS:
            with self.subTest(command=suffix):
                url = (f"{self.driver_url}/session/{self.session_id}"
                       f"/{suffix}")
                status, body = _http(method, url, payload)
                self.assertEqual(status, 500, body)
                value = body["value"]
                self.assertEqual(value["error"], "unsupported operation")
                self.assertIn("FedCM", value["message"])
                self.assertIn("IdentityCredential", value["message"])
                # Stable: the identical call returns the identical
                # error and message (no state, no flakiness).
                status2, body2 = _http(method, url, payload)
                self.assertEqual(status2, status)
                self.assertEqual(body2["value"]["error"], value["error"])
                self.assertEqual(body2["value"]["message"],
                                 value["message"])

    def test_page_api_absent_and_session_survives(self):
        base = f"{self.driver_url}/session/{self.session_id}"
        status, body = _http("POST", base + "/execute/sync", {
            "script": "return typeof IdentityCredential",
            "args": []})
        self.assertEqual(status, 200, body)
        self.assertEqual(body["value"], "undefined")
        # The FedCM errors above did not damage the session.
        status, body = _http("GET", base + "/title")
        self.assertEqual(status, 200, body)


if __name__ == "__main__":
    unittest.main()
