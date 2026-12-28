#!/usr/bin/env python3
"""React-like SPA + Next-like SSR fixtures (K2).

The test server serves structural simulations (component state +
client routing; __NEXT_DATA__ hydration + _next/data JSON) in plain
JS — no React/Next code vendored, no CDN. This example drives both
like real apps and prints capture evidence.

    cd ~/workspace/RAPIDON/python
    python3 examples/react_next_example.py
"""
from __future__ import annotations

import os
import sys
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import rapidon  # noqa: E402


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
            result = page.goto(base + "/react")
            print("react goto:", result.status_code, result.title)
            page.find_element(rapidon.By.ID, "react-counter").click()
            print("react counter:",
                  page.find_element(rapidon.By.ID, "react-counter").text)
            page.find_element(rapidon.By.ID, "react-nav-items").click()
            response = page.wait_for_response(
                url_contains="/api/items", status=200)
            print("react items:", page.url,
                  page.find_element(rapidon.By.ID, "react-view").text,
                  "| api count:", response.json()["count"])

            result = page.goto(base + "/next")
            print("next goto:", result.status_code,
                  page.find_element(rapidon.By.ID, "next-heading").text)
            page.find_element(rapidon.By.ID, "next-nav-items").click()
            response = page.wait_for_response(
                url_contains="/_next/data/", status=200)
            time.sleep(0.2)
            print("next items:", page.url,
                  page.find_element(rapidon.By.ID, "next-view").text,
                  "| props:", response.json()["pageProps"])
    finally:
        if server is not None:
            server.shutdown()
            server.server_close()
    print("react/next example finished OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
