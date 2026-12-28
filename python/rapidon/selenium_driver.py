"""One-call Selenium entry point: ``rapidon.selenium_driver()``.

Spawns a real ``rapidon-driver`` process on a free loopback port,
waits for ``GET /status``, and returns a ready Selenium
``webdriver.Remote`` session against it. ``driver.quit()`` deletes
the Selenium session *and* terminates the spawned driver process, so
no driver is left running.

Selenium is deliberately **not** a dependency of this package
(``pyproject.toml`` declares no dependencies): it is imported lazily
inside :func:`selenium_driver`, and a missing install raises
``ImportError`` saying exactly what to install. Nothing here fakes a
session: if no driver binary exists, the driver exits early, or
session creation fails, the spawned process is cleaned up and the
real error propagates.
"""
from __future__ import annotations

import atexit
import json
import os
import subprocess
import threading
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

from .browser import _find_driver_binary, _free_port, _wait_ready
from .capture import pair_exchanges
from .exceptions import CaptureNotAvailableError, DriverNotFoundError

__all__ = ["selenium_driver"]


def _terminate(process: subprocess.Popen) -> None:
    """Terminate a spawned driver, escalating to kill; never raises."""
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass  # already killed; nothing more this process can do


def selenium_driver(*, driver_path: str | os.PathLike | None = None,
                    options: Any = None,
                    allow_private_network: bool = False,
                    startup_timeout: float = 15.0) -> Any:
    """Start ``rapidon-driver`` and return a Selenium ``webdriver.Remote``.

    >>> import rapidon
    >>> driver = rapidon.selenium_driver(allow_private_network=True)
    >>> driver.get("http://127.0.0.1:8931/")
    >>> driver.quit()   # session deleted, driver process terminated

    ``driver_path`` names the binary explicitly (an explicit path that
    is not an executable file is an error, never a silent fallback);
    otherwise the binary is resolved like :func:`rapidon.launch` does:
    ``$RAPIDON_DRIVER_PATH``, ``PATH``, ``./rapidon-driver``, then the
    checkout's ``target/release-dist`` / ``target/release`` build.
    ``options`` is any Selenium options object (default: stock
    ``ChromeOptions``; the driver accepts ``browserName: "chrome"`` as
    a routing alias and answers ``browserName: "rapidon"`` — it never
    claims to be Chrome). ``allow_private_network`` starts the driver
    with ``--allow-private-network`` (local testing; off by default,
    the SSRF guard stays on). ``startup_timeout`` bounds the wait for
    ``GET /status``.

    The returned driver carries ``driver.requests`` /
    ``driver.responses`` (in-engine network capture, same objects as
    ``page.requests`` on the native API) plus two extra attributes:
    ``rapidon_driver_url`` (the spawned driver's base URL) and
    ``rapidon_driver_process`` (its ``subprocess.Popen``). ``quit()``
    is idempotent, and an ``atexit`` hook terminates the driver if
    the interpreter exits without ``quit()``.
    """
    try:
        from selenium import webdriver
        from selenium.common.exceptions import (InvalidSessionIdException,
                                                WebDriverException)
        from selenium.webdriver.chrome.options import Options as ChromeOptions
    except ImportError as exc:
        raise ImportError(
            "rapidon.selenium_driver() needs Selenium, which is not a "
            "RAPIDON dependency: install it with `pip install selenium` "
            "and retry") from exc

    if driver_path is not None:
        binary = str(driver_path)
        if not (Path(binary).is_file() and os.access(binary, os.X_OK)):
            raise DriverNotFoundError(
                f"driver_path={binary!r} is not an executable file; "
                "point it at a built rapidon-driver binary")
    else:
        found = _find_driver_binary(None)
        if found is None:
            raise DriverNotFoundError(
                "no rapidon-driver binary available: pass "
                "driver_path=..., set RAPIDON_DRIVER_PATH, put "
                "rapidon-driver on PATH, or build it so "
                "target/release-dist/rapidon-driver exists")
        binary = found

    if options is None:
        options = ChromeOptions()

    class _RapidonRemote(webdriver.Remote):  # type: ignore[misc,valid-type]
        """webdriver.Remote that owns its rapidon-driver process."""

        rapidon_driver_url: str
        rapidon_driver_process: subprocess.Popen
        _rapidon_atexit_hook: Any = None
        _rapidon_quit_done = False
        _rapidon_quit_lock = threading.Lock()

        def execute(self, driver_command: Any,
                    params: Any = None) -> Any:
            # API after quit / after driver-process death must be a
            # clear Selenium exception, not a raw urllib3 retry error
            # against a dead port. The engine lives in the driver
            # subprocess, so its death never takes Python with it;
            # the session is simply gone and a new driver is needed.
            if self._rapidon_quit_done and driver_command != "quit":
                raise InvalidSessionIdException(
                    "invalid session id: this driver was already "
                    "quit; create a new webdriver.Rapidon()")
            try:
                return super().execute(driver_command, params)
            except Exception as exc:
                process = getattr(self, "rapidon_driver_process", None)
                if process is not None and process.poll() is not None:
                    raise WebDriverException(
                        f"rapidon-driver process exited (returncode "
                        f"{process.returncode}) during "
                        f"{driver_command!r}; the session is gone "
                        f"and cannot be resumed — create a new "
                        f"webdriver.Rapidon(). The Python process "
                        f"itself is unaffected.") from exc
                raise

        def _capture(self, kind: str) -> list:
            """Raw capture entries from the RAPIDON extension endpoint.

            ``GET /session/{id}/rapidon/network/{requests|responses}``
            — in-engine capture, not MITM. Raises
            :class:`~rapidon.exceptions.CaptureNotAvailableError`
            when the driver does not serve it; never a fake list.
            """
            url = (f"{self.rapidon_driver_url}/session/"
                   f"{self.session_id}/rapidon/network/{kind}")
            try:
                with urllib.request.urlopen(url, timeout=30) as resp:
                    payload = json.loads(resp.read().decode("utf-8"))
            except Exception as exc:
                raise CaptureNotAvailableError(
                    f"network capture unavailable: rapidon-driver "
                    f"did not serve GET /session/<id>/rapidon/"
                    f"network/{kind} ({exc})") from exc
            return list(payload.get("value") or [])

        @property
        def requests(self) -> list:
            """Captured requests (``.url``/``.method``/``.headers``/
            ``.body``/``.response``), same objects as
            ``page.requests`` on the native API."""
            return pair_exchanges(self._capture("requests"),
                                  self._capture("responses"))[0]

        @property
        def responses(self) -> list:
            """Captured responses (``.status_code``/``.headers``/
            ``.text``/``.json()``/``.request``)."""
            return pair_exchanges(self._capture("requests"),
                                  self._capture("responses"))[1]

        def quit(self) -> None:  # noqa: D102 - documented on the factory
            with self._rapidon_quit_lock:
                if self._rapidon_quit_done:
                    return
                self._rapidon_quit_done = True
                try:
                    super().quit()
                except Exception:
                    # Driver already dead/gone: quit() is cleanup and
                    # must not raise; the process is reaped below.
                    pass
                finally:
                    if self._rapidon_atexit_hook is not None:
                        atexit.unregister(self._rapidon_atexit_hook)
                        self._rapidon_atexit_hook = None
                    _terminate(self.rapidon_driver_process)

        def __enter__(self) -> "_RapidonRemote":
            return self

        def __exit__(self, *exc: Any) -> None:
            self.quit()

    # A free port can be taken between probing and binding; retry a
    # few times when the driver exits early instead of failing the
    # whole call on that race.
    last_error: Exception | None = None
    for _attempt in range(3):
        port = _free_port()
        command = [binary, "--port", str(port)]
        if allow_private_network:
            command.append("--allow-private-network")
        process = subprocess.Popen(
            command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        base_url = f"http://127.0.0.1:{port}"
        try:
            _wait_ready(base_url, process, timeout=startup_timeout)
        except Exception as exc:
            exited_early = process.poll() is not None
            _terminate(process)
            last_error = exc
            if not exited_early:
                raise  # answered badly / timed out: not a port race
            continue
        try:
            driver = _RapidonRemote(command_executor=base_url,
                                    options=options)
        except Exception:
            _terminate(process)
            raise
        driver.rapidon_driver_url = base_url
        driver.rapidon_driver_process = process

        def _cleanup(process: subprocess.Popen = process) -> None:
            _terminate(process)

        driver._rapidon_atexit_hook = _cleanup
        atexit.register(_cleanup)
        return driver
    raise DriverNotFoundError(
        f"rapidon-driver exited early on 3 attempts "
        f"(last error: {last_error})")
