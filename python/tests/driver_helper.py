"""Shared helpers for browser SDK tests (real driver, no mocks)."""
from __future__ import annotations

import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2]
                       / "tests" / "testserver"))

import server as testserver  # noqa: E402


def driver_binary() -> str | None:
    candidate = os.environ.get("RAPIDON_DRIVER_PATH") or \
        shutil.which("rapidon-driver")
    if candidate and Path(candidate).is_file():
        return candidate
    # Prefer the release-dist build: target/release can hold a
    # stale driver from an older round (it returned the pre-round-9
    # proxy capability {"proxyType": "direct"} and failed
    # test_proxy_per_session against current source).
    for rel in ("target/release-dist/rapidon-driver",
                "target/release/rapidon-driver"):
        path = Path(__file__).resolve().parents[2] / rel
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
    return None


def driver_available() -> bool:
    return bool(os.environ.get("RAPIDON_DRIVER_URL")) or \
        driver_binary() is not None


def start_testserver() -> tuple[object, str]:
    server = testserver.make_server("127.0.0.1", 0)
    base = os.environ.get(
        "RAPIDON_TESTSERVER_URL",
        f"http://127.0.0.1:{server.server_address[1]}")
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, base


def spawn_shared_driver() -> tuple[str, subprocess.Popen | None]:
    """One driver process tests can open several sessions against.

    Returns ``(driver_url, process)``; ``process`` is None when an
    external ``RAPIDON_DRIVER_URL`` is used (caller must not kill it).
    """
    external = os.environ.get("RAPIDON_DRIVER_URL")
    if external:
        return external, None
    binary = driver_binary()
    assert binary, "no driver binary"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    process = subprocess.Popen(
        [binary, "--port", str(port), "--allow-private-network"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    url = f"http://127.0.0.1:{port}"
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(url + "/status", timeout=2):
                return url, process
        except Exception:
            time.sleep(0.1)
    process.terminate()
    raise RuntimeError(f"driver did not answer /status at {url}")
