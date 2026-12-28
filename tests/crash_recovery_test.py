#!/usr/bin/env python3
"""Crash-recovery behaviour of the Python SDK (docs/CRASH_AUDIT.md).

The engine (V8) runs inside the rapidon-driver subprocess, never in
the Python process. This suite proves the containment contract by
actually killing the driver (SIGKILL and SIGABRT — the same signals a
fatal V8 OOM raises) mid-session and checking that:

  * Python stays alive and gets a clear DriverProcessExitedError,
  * quit()/close() after the crash is idempotent and never raises,
  * no zombie/orphan driver process is left behind,
  * a fresh launch() immediately works again,
  * API-after-quit raises InvalidSessionIdException, not a raw
    socket error,
  * concurrent quit() from several threads is safe.

Run: RAPIDON_DRIVER_PATH=target/rapidon-driver-norender \
         python3 tests/crash_recovery_test.py
"""
from __future__ import annotations

import os
import signal
import sys
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
sys.path.insert(0, str(ROOT / "tests" / "testserver"))

import server as testserver  # noqa: E402
import rapidon  # noqa: E402
from rapidon.exceptions import (DriverProcessExitedError,  # noqa: E402
                                InvalidSessionIdException)

FAILURES: list[str] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    print(f"{'PASS' if ok else 'FAIL'} {name} {detail}".rstrip())
    if not ok:
        FAILURES.append(name)


def launch(base: str):
    return rapidon.launch(driver_path=os.environ.get("RAPIDON_DRIVER_PATH"),
                     allow_private_network=True)


def kill_case(base: str, sig: int, name: str) -> None:
    browser = launch(base)
    page = browser.new_page()
    page.goto(f"{base}/elements")
    assert page.title is not None
    proc = browser._process
    assert proc is not None, "launch() must own a driver process here"
    pid = proc.pid
    os.kill(pid, sig)
    proc.wait(timeout=10)
    try:
        page.title
        check(f"{name}.clear-exception", False, "no exception raised")
    except DriverProcessExitedError as exc:
        check(f"{name}.clear-exception", exc.returncode is not None,
              f"returncode={exc.returncode}")
    except Exception as exc:  # noqa: BLE001
        check(f"{name}.clear-exception", False,
              f"wrong type {type(exc).__name__}: {exc}")
    try:
        browser.quit()
        browser.quit()
        browser.close()
        check(f"{name}.quit-after-crash-idempotent", True)
    except Exception as exc:  # noqa: BLE001
        check(f"{name}.quit-after-crash-idempotent", False, repr(exc))
    check(f"{name}.no-zombie", not Path(f"/proc/{pid}").exists(),
          f"pid={pid}")
    # Recovery: a fresh browser works immediately.
    browser2 = launch(base)
    try:
        page2 = browser2.new_page()
        page2.goto(f"{base}/elements")
        check(f"{name}.relaunch-works", page2.title is not None,
              repr(page2.title))
    finally:
        browser2.quit()


def selenium_case(base: str) -> None:
    """The documented entry point: from rapidon.norender import
    webdriver, By; driver = webdriver.Rapidon(). Killing its driver
    process must surface as a clear Selenium WebDriverException."""
    try:
        import selenium  # noqa: F401
        from selenium.common.exceptions import (InvalidSessionIdException
                                                as SelInvalidSession,
                                                WebDriverException)
    except ImportError:
        print("SKIP selenium (not installed)")
        return
    from rapidon.norender import By, webdriver

    driver = webdriver.Rapidon(
        driver_path=os.environ["RAPIDON_DRIVER_PATH"],
        allow_private_network=True)
    driver.get(f"{base}/elements")
    el = driver.find_element(By.CSS_SELECTOR, "div")
    assert el is not None
    proc = driver.rapidon_driver_process
    os.kill(proc.pid, signal.SIGKILL)
    proc.wait(timeout=10)
    try:
        driver.title
        check("selenium.clear-exception", False, "no exception")
    except WebDriverException as exc:
        check("selenium.clear-exception",
              "rapidon-driver process exited" in str(exc),
              str(exc)[:100])
    try:
        driver.quit()
        driver.quit()
        check("selenium.quit-after-crash-idempotent", True)
    except Exception as exc:  # noqa: BLE001
        check("selenium.quit-after-crash-idempotent", False, repr(exc))
    try:
        driver.title
        check("selenium.after-quit", False, "no exception")
    except SelInvalidSession:
        check("selenium.after-quit", True)
    except Exception as exc:  # noqa: BLE001
        check("selenium.after-quit", False,
              f"wrong type {type(exc).__name__}: {exc}")
    # Fresh driver through the same entry point works.
    driver2 = webdriver.Rapidon(
        driver_path=os.environ["RAPIDON_DRIVER_PATH"],
        allow_private_network=True)
    try:
        driver2.get(f"{base}/elements")
        check("selenium.relaunch-works", driver2.title is not None,
              repr(driver2.title))
    finally:
        driver2.quit()


def main() -> int:
    if not os.environ.get("RAPIDON_DRIVER_PATH"):
        print("set RAPIDON_DRIVER_PATH to a rapidon-driver binary")
        return 2
    srv = testserver.make_server("127.0.0.1", 0)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{srv.server_address[1]}"
    try:
        selenium_case(base)
        kill_case(base, signal.SIGKILL, "sigkill")
        kill_case(base, signal.SIGABRT, "sigabrt")

        # API after quit.
        browser = launch(base)
        page = browser.new_page()
        page.goto(f"{base}/elements")
        el = page.find_element(rapidon.By.CSS_SELECTOR, "div")
        browser.quit()
        browser.quit()  # double quit: no-op
        for label, fn in (("title", lambda: page.title),
                          ("element-text", lambda: el.text),
                          ("goto", lambda: page.goto(f"{base}/"))):
            try:
                fn()
                check(f"after-quit.{label}", False, "no exception")
            except InvalidSessionIdException:
                check(f"after-quit.{label}", True)
            except Exception as exc:  # noqa: BLE001
                check(f"after-quit.{label}", False,
                      f"wrong type {type(exc).__name__}: {exc}")

        # Concurrent quit from many threads + commands racing quit.
        browser = launch(base)
        page = browser.new_page()
        page.goto(f"{base}/elements")
        errors: list[str] = []

        def quitter() -> None:
            try:
                browser.quit()
            except Exception as exc:  # noqa: BLE001
                errors.append(repr(exc))

        def commander() -> None:
            for _ in range(50):
                try:
                    page.title
                except (InvalidSessionIdException,
                        DriverProcessExitedError):
                    return
                except Exception as exc:  # noqa: BLE001
                    errors.append(f"command: {type(exc).__name__}: {exc}")
                    return

        threads = ([threading.Thread(target=quitter) for _ in range(8)]
                   + [threading.Thread(target=commander) for _ in range(4)])
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=60)
        check("concurrent-quit", not errors
              and not any(t.is_alive() for t in threads),
              f"errors={errors[:3]}")
    finally:
        srv.shutdown()
    print(f"RESULT: {'FAIL ' + str(FAILURES) if FAILURES else 'ALL PASS'}")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    raise SystemExit(main())
