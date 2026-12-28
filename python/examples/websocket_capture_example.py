#!/usr/bin/env python3
"""WebSocket fixture + capture example (K3/D9).

The test server now has a real RFC 6455 echo endpoint
(``ws://.../ws/echo``, welcome frame + echo + ping/pong + close).
This example drives the /websocket page, then prints the captured
WebSocket events (``page.websocket_events()`` / HAR
``_webSocketMessages``) and the HAR import half.

    cd ~/workspace/RAPIDON/python
    python3 examples/websocket_capture_example.py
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
            result = page.goto(base + "/websocket")
            print("goto:", result.status_code, result.title)
            page.find_element(rapidon.By.ID, "ws-connect-btn").click()
            time.sleep(0.5)
            print("status:", page.find_element(rapidon.By.ID, "ws-status").text)
            page.find_element(rapidon.By.ID, "ws-send-btn").click()
            time.sleep(0.5)
            print("messages:",
                  page.find_element(rapidon.By.ID, "ws-messages").text)
            page.find_element(rapidon.By.ID, "ws-close-btn").click()
            time.sleep(0.5)
            print("status:", page.find_element(rapidon.By.ID, "ws-status").text)
            events = page.websocket_events()
            print("captured websocket events:",
                  [(e.kind, e.data, e.url) for e in events])
            live = page.export_har()
            print("HAR websocket connections:",
                  len(live.websocket_connections()))
    finally:
        if server is not None:
            server.shutdown()
            server.server_close()
    print("websocket example finished OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
