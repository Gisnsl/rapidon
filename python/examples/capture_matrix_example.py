#!/usr/bin/env python3
"""Capture objects + matrix example (D19/D20/F2).

Drives /capture-matrix (CSS/JS subresources, fetch, XHR, POST form,
redirect fetch, WebSocket echo, download) and prints the capture
objects: request.url/method/headers/body, response.status_code/
headers/text/json()/body, page.websocket_events().

    cd ~/workspace/RAPIDON/python
    python3 examples/capture_matrix_example.py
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
    print("test server:", base, "| native HTTP:", rapidon.native_available())
    try:
        with rapidon.launch(allow_private_network=True) as browser:
            page = browser.new_page()
            result = page.goto(base + "/capture-matrix")
            print("goto:", result.status_code, result.title)
            for button in ("fetch-btn", "xhr-btn", "post-btn",
                           "redirect-btn", "ws-btn"):
                page.find_element(rapidon.By.ID, button).click()
                time.sleep(0.35)
            for request in page.requests:
                print("REQ ", request.method, request.url,
                      "body=", request.body[:40])
            for response in page.responses:
                print("RESP", response.status_code, response.url,
                      response.mime_type)
            api = page.get_responses(url_contains="/api/items")[0]
            print("api json:", api.json())
            print("websocket events:",
                  [(e.kind, e.data) for e in page.websocket_events()])
            page.clear_downloads()
            page.find_element(rapidon.By.ID, "download-link").click()
            print("download:", page.wait_download("small.txt"))
            print("download bytes:", page.download_content("small.txt"))
        # Native HTTP session with capture objects (wheel install;
        # in an unbuilt source checkout the stdlib fallback is used
        # and capture is honestly unavailable).
        if not rapidon.native_available():
            print("http capture: native extension not built in this "
                  "checkout; install the unified wheel for it")
            print("capture matrix example finished OK")
            return 0
        with rapidon.Session(capture=True) as session:
            print("http backend:", session.backend)
            session.post(base + "/form-echo", data={"a": "1"})
            requests, responses = session.captured()
            print("http capture:", requests[0].method, requests[0].body,
                  responses[0].status_code, responses[0].json())
    finally:
        if server is not None:
            server.shutdown()
            server.server_close()
    print("capture matrix example finished OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
