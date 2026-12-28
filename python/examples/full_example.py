#!/usr/bin/env python3
"""RAPIDON Python SDK — complete working example.

Runs against the local test server (started in-process unless
``RAPIDON_TESTSERVER_URL`` is set) and a real rapidon-driver (spawned
from ``RAPIDON_DRIVER_PATH`` / ``target/release`` unless
``RAPIDON_DRIVER_URL`` points at a running one).

    cd ~/workspace/RAPIDON/python
    RAPIDON_DRIVER_PATH=../target/release/rapidon-driver \
        python3 examples/full_example.py

On this VM prefix with
``PYTHONPATH=~/workspace/tools/python-stdlib/usr/lib/python3.12``.
"""
from __future__ import annotations

import asyncio
import os
import sys
import threading
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import rapidon  # noqa: E402
from rapidon import expected_conditions as EC  # noqa: E402


def sync_demo(base: str) -> None:
    profile = rapidon.Profile(user_agent="RapidonExample/1.0",
                         viewport=(1024, 768))
    with rapidon.launch(allow_private_network=True,
                   profile=profile) as browser:
        page = browser.new_page()

        # Login flow with explicit waits. goto returns the real
        # navigation result (status from capture).
        result = page.goto(base + "/login")
        print("goto:", result.status_code, result.title, result.url)
        wait = rapidon.WebDriverWait(page, 10, poll_frequency=0.2)
        wait.until(EC.presence_of_element_located(
            (rapidon.By.ID, "username"))).send_keys("demo")
        page.find_element(rapidon.By.ID, "password").send_keys("rapidon")
        wait.until(EC.element_to_be_clickable(
            (rapidon.By.ID, "login-btn"))).click()
        wait.until(EC.text_to_be_present_in_element(
            (rapidon.By.ID, "welcome"), "Welcome, demo"))
        print("login ok:", page.title, page.url)

        # Scoped search + element state.
        page.goto(base + "/elements")
        body = page.find_element(rapidon.By.TAG_NAME, "body")
        boxes = body.find_elements(rapidon.By.CLASS_NAME, "box")
        print("boxes:", [box.text for box in boxes])
        print("hidden displayed:",
              page.find_element(rapidon.By.ID, "hidden-div").is_displayed())

        # Network capture with filters + HAR.
        page.clear_capture()
        page.goto(base + "/spa")
        page.find_element(rapidon.By.ID, "nav-items").click()
        wait.until(EC.text_to_be_present_in_element(
            (rapidon.By.ID, "view"), "alpha"))
        api = page.get_responses(url_contains="/api/items", status=200)
        print("api responses:",
              [(r.status_code, r.url, r.json()["count"]) for r in api])
        print("api requests:",
              [(q.method, q.url, q.response.status_code)
               for q in page.get_requests(url_contains="/api/items")])
        har = page.har_filtered(method="GET")
        print("har entries:", len(har["log"]["entries"]))

        # Locale/timezone profile is applied and verified.
        with rapidon.launch(allow_private_network=True, locale="ar-SA",
                       timezone="Asia/Riyadh") as localized:
            lpage = localized.new_page()
            lpage.goto(base + "/")
            print("locale:", lpage.execute_script(
                "return navigator.language;"))


async def async_demo(base: str) -> None:
    async with await rapidon.launch_async(
            allow_private_network=True) as browser:
        page = browser.new_page()
        result = await page.goto(base + "/js")
        print("async goto:", result.status_code, result.title)
        button = await page.wait_until(
            EC.element_to_be_clickable((rapidon.By.ID, "mutate-btn")),
            timeout=10)
        await button.click()
        heading = await page.find_element(rapidon.By.ID, "heading")
        print("async heading:", await heading.text())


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
        sync_demo(base)
        asyncio.run(async_demo(base))
    finally:
        if server is not None:
            server.shutdown()
            server.server_close()
    print("example finished OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
