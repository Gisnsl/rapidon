"""Retry and capture-wait helpers.

``retry_on_stale`` re-runs an action when the driver reports a stale
element reference (the DOM node was replaced between find and use) —
the standard Selenium flakiness pattern, except the retry re-runs
*your* callable, which should re-find the element each attempt.

``wait_for_request`` / ``wait_for_response`` poll the real driver
capture (``Page.get_requests`` / ``get_responses``) until a matching
entry appears. They never fabricate an entry: on timeout they raise
:class:`WaitTimeoutException` saying how many entries were seen.
"""
from __future__ import annotations

import functools
import time
from typing import Any, Callable, Iterable, TypeVar

from .exceptions import (StaleElementReferenceException,
                         WaitTimeoutException)

__all__ = ["retry_on_stale", "wait_for_request", "wait_for_response"]

T = TypeVar("T")


def retry_on_stale(fn: Callable[[], T] | None = None, *,
                   attempts: int = 3, delay: float = 0.2,
                   exceptions: tuple[type[BaseException], ...] = (
                       StaleElementReferenceException,)) -> Any:
    """Run ``fn()``, retrying on stale-element (or ``exceptions``).

    Usable directly or as a decorator::

        text = retry_on_stale(lambda: page.find_element(By.ID, "x").text)

        @retry_on_stale(attempts=5)
        def click_save(): ...

    The callable must re-find elements on each attempt — retrying a
    closure over an already-stale element reference will keep
    failing, and after ``attempts`` tries the last exception is
    re-raised unchanged.
    """
    if attempts < 1:
        raise ValueError("attempts must be >= 1")
    if delay < 0:
        raise ValueError("delay must be >= 0")

    def run(callable_: Callable[[], T]) -> T:
        last: BaseException | None = None
        for attempt in range(attempts):
            try:
                return callable_()
            except exceptions as exc:
                last = exc
                if attempt + 1 < attempts and delay:
                    time.sleep(delay)
        assert last is not None  # attempts >= 1
        raise last

    if fn is None:
        def decorator(func: Callable[..., T]) -> Callable[..., T]:
            @functools.wraps(func)
            def wrapper(*args: Any, **kwargs: Any) -> T:
                return run(lambda: func(*args, **kwargs))
            return wrapper
        return decorator
    return run(fn)


def _wait_for_capture(page: Any, kind: str, *, timeout: float,
                      poll_frequency: float,
                      filters: dict[str, Any]) -> Any:
    if timeout < 0:
        raise ValueError("timeout must be >= 0")
    if poll_frequency <= 0:
        raise ValueError("poll_frequency must be > 0")
    getter = page.get_requests if kind == "request" else page.get_responses
    deadline = time.monotonic() + timeout
    seen = 0
    while True:
        matches = getter(**filters)
        if matches:
            return matches[-1]
        # Count what capture actually holds, for an honest timeout.
        seen = len(page.requests if kind == "request" else page.responses)
        if time.monotonic() >= deadline:
            break
        time.sleep(min(poll_frequency,
                       max(0.0, deadline - time.monotonic())))
    raise WaitTimeoutException(
        f"timed out after {timeout:g}s waiting for a captured {kind} "
        f"matching {filters!r} (capture holds {seen} {kind}s)",
        timeout=timeout)


def wait_for_request(page: Any, *, url_contains: str | None = None,
                     method: str | None = None,
                     status: int | Iterable[int] | None = None,
                     domain: str | None = None,
                     resource_type: str | None = None,
                     timeout: float = 10.0,
                     poll_frequency: float = 0.2) -> Any:
    """Wait until capture holds a matching request; return the latest.

    Filters are exactly ``Page.get_requests``' (client-side over the
    real capture). Note: ``resource_type`` only matches entries the
    driver exposes it on (currently still-pending requests).
    """
    filters = {k: v for k, v in (
        ("url_contains", url_contains), ("method", method),
        ("status", status), ("domain", domain),
        ("resource_type", resource_type)) if v is not None}
    return _wait_for_capture(page, "request", timeout=timeout,
                             poll_frequency=poll_frequency,
                             filters=filters)


def wait_for_response(page: Any, *, url_contains: str | None = None,
                      method: str | None = None,
                      status: int | Iterable[int] | None = None,
                      domain: str | None = None,
                      resource_type: str | None = None,
                      timeout: float = 10.0,
                      poll_frequency: float = 0.2) -> Any:
    """Wait until capture holds a matching response; return the latest."""
    filters = {k: v for k, v in (
        ("url_contains", url_contains), ("method", method),
        ("status", status), ("domain", domain),
        ("resource_type", resource_type)) if v is not None}
    return _wait_for_capture(page, "response", timeout=timeout,
                             poll_frequency=poll_frequency,
                             filters=filters)
