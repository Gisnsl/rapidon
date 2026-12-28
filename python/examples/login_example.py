#!/usr/bin/env python3
"""Complete login example: page objects + waits + capture + HAR export.

Runs against the local test server (started in-process unless
``RAPIDON_TESTSERVER_URL`` is set) and a real rapidon-driver
(``RAPIDON_DRIVER_PATH`` / ``RAPIDON_DRIVER_URL`` / target/release).

    cd ~/workspace/RAPIDON/python
    RAPIDON_DRIVER_PATH=../dist-variants/rapidon-driver-round3-render \
        python3 examples/login_example.py
"""
from __future__ import annotations

import os
import sys
import tempfile
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import rapidon  # noqa: E402


class LoginPage(rapidon.BasePage):
    USERNAME = (rapidon.By.ID, "username")
    PASSWORD = (rapidon.By.ID, "password")
    SUBMIT = (rapidon.By.ID, "login-btn")
    ERROR = (rapidon.By.ID, "login-error")
    WELCOME = (rapidon.By.ID, "welcome")

    def login(self, username: str, password: str) -> "LoginPage":
        self.type_text(self.USERNAME, username)
        self.type_text(self.PASSWORD, password)
        self.click(self.SUBMIT)
        return self


def main() -> int:
    base = os.environ.get("RAPIDON_TESTSERVER_URL")
    server = None
    if not base:
        import server as testserver
        server = testserver.make_server("127.0.0.1", 0)
        base = f"http://127.0.0.1:{server.server_address[1]}"
        threading.Thread(target=server.serve_forever,
                         daemon=True).start()
    print("test server:", base)
    try:
        with rapidon.launch(allow_private_network=True) as browser:
            page = browser.new_page()
            login = LoginPage(page, timeout=10)

            # Wrong password first: real 401 + error element.
            login.open(base + "/login").login("demo", "wrong")
            login.wait_text(login.ERROR, "Invalid credentials")
            print("wrong-password error shown:", login.text_of(login.ERROR))

            # Correct login (demo credentials of the test server).
            page.clear_capture()
            login.open(base + "/login").login("demo", "rapidon")
            login.wait_text(login.WELCOME, "Welcome, demo")
            print("login ok:", page.title, page.url)

            # The POST /login -> redirect -> GET /protected flow is in
            # the real capture; wait_for_response proves it.
            protected = page.wait_for_response(
                url_contains="/protected", status=200, timeout=5)
            print("captured /protected:", protected.status_code,
                  protected.url)

            # HAR export to a file + summary, then re-import it.
            with tempfile.TemporaryDirectory() as tmp:
                har_path = Path(tmp) / "login.har"
                document = page.export_har(har_path)
                print("har summary:", document.summary())
                reloaded = rapidon.load_har(har_path)
                assert len(reloaded) == len(document)
                posts = reloaded.filter(method="POST")
                # Observed with the round-3 driver: the POST /login
                # that answers with a redirect does not appear as its
                # own capture entry (only the GETs do). Printed, not
                # hidden — see the round-4 report.
                print("POST entries in HAR:", len(posts))
    finally:
        if server is not None:
            server.shutdown()
            server.server_close()
    print("login example finished OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
