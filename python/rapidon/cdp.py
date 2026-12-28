"""Chrome DevTools Protocol client for rapidon-driver (stdlib only).

Round 5f gave rapidon-driver its own CDP endpoint over the *same*
session/page as WebDriver: ``ws://host/session/{id}/cdp`` (echoed in
session capabilities as ``rapidon:cdpUrl``), plus browser-level
``ws://host/cdp`` with ``GET /json/version`` + ``GET /json/list``
discovery for Playwright/Puppeteer-shaped clients.

    browser = rapidon.launch(allow_private_network=True,
                         platform="windows", browser_version="145")
    print(browser.cdp_url)
    with browser.cdp() as cdp:            # CDPClient, same page
        print(cdp.command("Browser.getVersion"))
        result = cdp.command("Runtime.evaluate",
                             {"expression": "document.title"})
        print(result["result"]["value"])

Or standalone::

    cdp = rapidon.CDPClient.connect("ws://127.0.0.1:4444/cdp",
                               auth_token="...")  # if driver requires it

Unknown methods raise :class:`CDPException` with code ``-32601`` —
the driver never fakes success. Events (``Page.loadEventFired`` etc.)
are queued; read them with :meth:`CDPClient.next_event` /
:meth:`CDPClient.wait_for_event`. Honest limits are in
``docs/CDP.md`` (e.g. Playwright ``connectOverCDP`` connects and
discovers the context, but its ``page.goto`` load wait times out;
``Emulation.setUserAgentOverride`` after launch is rejected because
identity is fixed at session creation).
"""
from __future__ import annotations

import queue
import time
from typing import Any, Mapping, Optional

from .bidi import BiDiClient
from .exceptions import CDPException, RapidonConnectionError

__all__ = ["CDPClient"]


class CDPClient(BiDiClient):
    """One CDP WebSocket connection (session- or browser-level)."""

    @classmethod
    def connect(cls, url: str, timeout: float = 30.0,
                auth_token: str | None = None) -> "CDPClient":
        client = super().connect(url, timeout=timeout,
                                 auth_token=auth_token)
        assert isinstance(client, CDPClient)
        return client

    def _dispatch(self, message: Mapping[str, Any]) -> None:
        # CDP events carry method+params and no id; BiDi events carry
        # type="event". Responses carry the command id.
        if "id" not in message and "method" in message:
            self._events.put(dict(message))
            return
        super()._dispatch(message)

    def command(self, method: str,
                params: Mapping[str, Any] | None = None,
                timeout: float = 60.0,
                session_id: str | None = None) -> dict[str, Any]:
        """Send one CDP command; returns the ``result`` object.

        ``session_id`` is the flatten-mode target session id for
        browser-level connections (``Target.attachToTarget`` with
        ``flatten: true``); omit it on a per-session endpoint.
        """
        if self._closed:
            raise RapidonConnectionError("CDP connection is closed")
        self._next_id += 1
        message_id = self._next_id
        pending: queue.Queue = queue.Queue()
        self._pending[message_id] = pending
        payload: dict[str, Any] = {
            "id": message_id,
            "method": method,
            "params": dict(params or {}),
        }
        if session_id is not None:
            payload["sessionId"] = session_id
        import json as _json
        self._send_frame(0x1, _json.dumps(payload).encode())
        try:
            response = pending.get(timeout=timeout)
        except queue.Empty:
            self._pending.pop(message_id, None)
            raise RapidonConnectionError(
                f"CDP command {method} timed out after {timeout}s"
            ) from None
        if response is None:
            raise RapidonConnectionError(
                f"CDP connection closed while waiting for {method}")
        error = response.get("error")
        if error:
            if isinstance(error, dict):
                raise CDPException(str(error.get("code", "-32000")),
                                   str(error.get("message", "")))
            raise CDPException("-32000", str(error))
        result = response.get("result") or {}
        if isinstance(result, dict):
            return dict(result)
        return {"result": result}

    # Convenience wrappers over the measured-supported surface
    # (docs/CDP.md matrix); everything else goes through command().
    def get_version(self) -> dict[str, Any]:
        return self.command("Browser.getVersion")

    def get_targets(self) -> list[dict[str, Any]]:
        return list(self.command("Target.getTargets")
                    .get("targetInfos") or [])

    def evaluate(self, expression: str,
                 await_promise: bool = False) -> Any:
        """Runtime.evaluate; returns the JS value (returnByValue)."""
        result = self.command("Runtime.evaluate", {
            "expression": expression,
            "returnByValue": True,
            "awaitPromise": await_promise,
        })
        if result.get("exceptionDetails"):
            details = result["exceptionDetails"]
            raise CDPException(
                "-32000",
                str(details.get("text") or "script error"))
        remote = result.get("result") or {}
        return remote.get("value")

    def navigate_page(self, url: str) -> dict[str, Any]:
        return self.command("Page.navigate", {"url": url})

    def next_event(self, timeout: float = 10.0) -> Optional[dict[str, Any]]:
        try:
            return self._events.get(timeout=timeout)
        except queue.Empty:
            return None

    def wait_for_event(self, method: str,
                       timeout: float = 10.0) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        skipped: list[dict[str, Any]] = []
        try:
            while time.monotonic() < deadline:
                event = self.next_event(
                    timeout=max(0.0, deadline - time.monotonic()))
                if event is None:
                    break
                if event.get("method") == method:
                    return event
                skipped.append(event)
        finally:
            for event in skipped:
                self._events.put(event)
        raise CDPException("-32000",
                           f"no {method} event within {timeout}s")
