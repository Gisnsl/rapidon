#!/usr/bin/env python3
"""Round 5f SDK example: identity profile, persistent userDataDir,
fingerprint self-check, same-session CDP, pageLoadStrategy, auth.

    python3 tests/testserver/server.py --port 8931 &
    python3 python/examples/identity_cdp_example.py

The SDK spawns rapidon-driver itself (with --auth-token, since
auth_token is passed) unless RAPIDON_DRIVER_URL points at a running
driver — in that case set RAPIDON_DRIVER_TOKEN to its token.
"""
import os
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import rapidon  # noqa: E402

BASE = os.environ.get("RAPIDON_TESTSERVER_URL", "http://127.0.0.1:8931")


def main():
    profile_dir = os.path.join(tempfile.mkdtemp(), "profile")
    profile = rapidon.Profile(
        platform="windows", browser_version="145",
        screen=(1600, 900), viewport=(1000, 700),
        user_data_dir=profile_dir, page_load_strategy="eager")
    token = os.environ.get("RAPIDON_DRIVER_TOKEN", "example-token")
    with rapidon.launch(allow_private_network=True, profile=profile,
                   auth_token=token) as browser:
        page = browser.new_page()
        result = page.goto(BASE + "/js")
        print("goto:", result.status_code, result.title)
        print("UA:", page.execute_script("return navigator.userAgent;"))
        fingerprint = browser.fingerprint()
        print("fingerprint consistent:", fingerprint["consistent"],
              "chromeMajor:", fingerprint["chromeMajor"],
              "mismatches:", fingerprint["mismatches"])
        print("cdp_url:", browser.cdp_url)
        cdp = browser.cdp()  # same page as WebDriver
        print("CDP Browser.getVersion:", cdp.get_version()["product"])
        print("CDP title:", cdp.evaluate("document.title"))
        page.execute_script(
            "localStorage.setItem('seen', 'yes'); return true;")
    # Relaunch with the same userDataDir: storage survived.
    with rapidon.launch(allow_private_network=True, profile=profile,
                   auth_token=token) as browser:
        page = browser.new_page()
        page.goto(BASE + "/js")
        print("persisted localStorage:",
              page.execute_script("return localStorage.getItem('seen');"))


if __name__ == "__main__":
    main()
