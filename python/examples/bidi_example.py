#!/usr/bin/env python3
"""WebDriver BiDi example: events + script.evaluate.

    rapidon-driver --port 4444 --allow-private-network &
    python3 tests/testserver/server.py --port 8931 &
    RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
        python3 python/examples/bidi_example.py
"""
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import rapidon  # noqa: E402

BASE = os.environ.get("RAPIDON_TESTSERVER_URL", "http://127.0.0.1:8931")


def main():
    with rapidon.launch(allow_private_network=True, bidi=True) as browser:
        bidi = browser.bidi()
        print("status:", bidi.session_status())
        bidi.subscribe(["browsingContext.load", "log.entryAdded"])
        page = browser.new_page()
        page.goto(BASE + "/js")
        event = bidi.wait_for_event("browsingContext.load", timeout=10)
        print("load event:", event["params"]["url"])
        print("title via BiDi:", bidi.script_evaluate("document.title"))
        page.execute_script("console.log('hello from page'); return 1")
        event = bidi.wait_for_event("log.entryAdded", timeout=10)
        print("log event:", event["params"]["text"])
        print("contexts:", [c["url"] for c in bidi.get_tree()])


if __name__ == "__main__":
    main()
