#!/usr/bin/env python3
"""SPA example: hash routing + fetch, waited on via DOM and capture.

    cd ~/workspace/RAPIDON/python
    RAPIDON_DRIVER_PATH=../dist-variants/rapidon-driver-round3-render \
        python3 examples/spa_example.py
"""
from __future__ import annotations

import os
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import rapidon  # noqa: E402


class SpaPage(rapidon.BasePage):
    HEADING = (rapidon.By.ID, "spa-heading")
    VIEW = (rapidon.By.ID, "view")
    NAV_HOME = (rapidon.By.ID, "nav-home")
    NAV_ITEMS = (rapidon.By.ID, "nav-items")
    NAV_ABOUT = (rapidon.By.ID, "nav-about")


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
            spa = SpaPage(page, timeout=10)
            spa.open(base + "/spa")
            spa.wait_text(spa.HEADING, "SPA home")
            print("home view:", spa.text_of(spa.VIEW))

            # Items route fetches /api/items; wait on the capture
            # first, then on the rendered DOM.
            page.clear_capture()
            spa.click(spa.NAV_ITEMS)
            response = spa.wait_for_response(
                url_contains="/api/items", status=200)
            print("api response captured:", response.status_code,
                  response.url, response.json()["count"])
            spa.wait_text(spa.VIEW, "alpha")
            print("items view:", spa.text_of(spa.VIEW))
            spa.wait_url_contains("#/items")

            spa.click(spa.NAV_ABOUT)
            spa.wait_text(spa.VIEW, "about view")
            print("about view:", spa.text_of(spa.VIEW))

            spa.click(spa.NAV_HOME)
            spa.wait_text(spa.VIEW, "home view")
            print("back home:", spa.text_of(spa.HEADING))
    finally:
        if server is not None:
            server.shutdown()
            server.server_close()
    print("spa example finished OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
