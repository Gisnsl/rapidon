#!/usr/bin/env python3
"""Async API example (launch_async / AsyncPage / AsyncElement).

    rapidon-driver --port 4444 --allow-private-network &
    python3 tests/testserver/server.py --port 8931 &
    RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
        python3 python/examples/async_example.py
"""
import asyncio
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import rapidon  # noqa: E402

BASE = os.environ.get("RAPIDON_TESTSERVER_URL", "http://127.0.0.1:8931")


async def main():
    browser = await rapidon.launch_async(allow_private_network=True, bidi=True)
    try:
        page = browser.new_page()
        result = await page.goto(BASE + "/elements")
        print("goto:", result.status_code, result.title)
        print("title:", await page.title())
        http = await rapidon.aget(BASE + "/api/items")
        print("aget:", http.status_code, http.backend, http.json()["count"])
        box = await page.find_element(rapidon.By.ID, "text-input")
        await box.send_keys("hello async")
        print("value:", await box.get_attribute("value"))
        await page.set_clipboard("async clipboard")
        print("clipboard:", await page.get_clipboard())
        print("log types:", await page.log_types())
        print("bidi status:", browser.bidi().session_status())
    finally:
        await browser.close()


if __name__ == "__main__":
    asyncio.run(main())
