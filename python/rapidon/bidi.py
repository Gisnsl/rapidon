"""WebDriver BiDi client for rapidon-driver (stdlib only).

Real WebSocket (RFC 6455) over a socket — no third-party packages,
matching the SDK's zero-dependency rule. Connect through a browser
launched with ``bidi=True``::

    browser = rapidon.launch(bidi=True, allow_private_network=True)
    bidi = browser.bidi()                 # BiDiClient
    bidi.subscribe(["log.entryAdded", "browsingContext.load"])
    page = browser.new_page()
    page.goto("http://127.0.0.1:8931/js")
    for event in bidi.events(timeout=2):
        print(event["method"], event["params"])
    result = bidi.script_evaluate("1 + 2")
    print(result)                          # {"type": "number", "value": 3}

Or standalone against a driver (BiDi ``session.new``)::

    bidi = rapidon.BiDiClient.connect("ws://127.0.0.1:4444/bidi")
    session = bidi.session_new()

Events are delivered from a reader thread into a queue; command
responses are matched by id. Errors raise :class:`BiDiException`
with the spec ``error`` string preserved.
"""
from __future__ import annotations

import base64
import hashlib
import json as _json
import os
import queue
import socket
import struct
import threading
import time
import urllib.parse
from typing import Any, Iterable, Iterator, Mapping, Optional

from .exceptions import BiDiException, RapidonConnectionError

__all__ = ["BiDiClient"]


class BiDiClient:
    """One WebDriver BiDi WebSocket connection."""

    def __init__(self, sock: socket.socket, url: str):
        self._sock = sock
        self.url = url
        self._next_id = 0
        self._pending: dict[int, queue.Queue] = {}
        self._events: queue.Queue = queue.Queue()
        self._lock = threading.Lock()
        self._closed = False
        self._buffer = bytearray()
        self._reader = threading.Thread(
            target=self._read_loop, name="rapidon-bidi", daemon=True)
        self._reader.start()

    # -- connection ---------------------------------------------------
    @classmethod
    def connect(cls, url: str, timeout: float = 30.0,
                auth_token: str | None = None) -> "BiDiClient":
        parsed = urllib.parse.urlparse(url)
        if parsed.scheme not in ("ws", "wss"):
            raise ValueError(f"BiDi URL must be ws:// or wss://, got {url!r}")
        if parsed.scheme == "wss":
            raise RapidonConnectionError(
                "wss:// BiDi is not supported by this client; "
                "rapidon-driver serves ws:// on loopback")
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path += "?" + parsed.query
        try:
            sock = socket.create_connection((host, port), timeout=timeout)
        except OSError as exc:
            raise RapidonConnectionError(
                f"cannot connect to BiDi endpoint {url}: {exc}") from exc
        key = base64.b64encode(os.urandom(16)).decode()
        auth_headers = ""
        if auth_token:
            # Driver auth (round 5f I2): header form, so the token
            # never lands in a URL that might be logged.
            auth_headers = (f"Authorization: Bearer {auth_token}\r\n"
                            f"X-Rapidon-Token: {auth_token}\r\n")
        request = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            f"{auth_headers}\r\n")
        sock.sendall(request.encode())
        response = b""
        while b"\r\n\r\n" not in response:
            chunk = sock.recv(4096)
            if not chunk:
                sock.close()
                raise RapidonConnectionError(
                    f"BiDi endpoint {url} closed during handshake: "
                    f"{response[:200]!r}")
            response += chunk
        head, _, rest = response.partition(b"\r\n\r\n")
        status_line = head.split(b"\r\n", 1)[0].decode("latin-1")
        if " 101 " not in status_line:
            sock.close()
            raise RapidonConnectionError(
                f"BiDi handshake failed for {url}: {status_line} "
                f"{rest[:200]!r}")
        expected = base64.b64encode(hashlib.sha1(
            (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()
        ).digest()).decode()
        if expected.encode() not in head:
            sock.close()
            raise RapidonConnectionError(
                f"BiDi handshake for {url} returned a bad "
                "Sec-WebSocket-Accept")
        client = cls(sock, url)
        if rest:
            client._buffer = bytearray(rest)
        return client

    # -- framing --------------------------------------------------------

    def _read_exact(self, count: int) -> bytes:
        while len(self._buffer) < count:
            chunk = self._sock.recv(65536)
            if not chunk:
                raise ConnectionError("BiDi connection closed")
            self._buffer.extend(chunk)
        out = bytes(self._buffer[:count])
        del self._buffer[:count]
        return out

    def _read_loop(self) -> None:
        fragment = b""
        try:
            while not self._closed:
                header = self._read_exact(2)
                fin = header[0] & 0x80
                opcode = header[0] & 0x0F
                length = header[1] & 0x7F
                if length == 126:
                    length = struct.unpack(">H", self._read_exact(2))[0]
                elif length == 127:
                    length = struct.unpack(">Q", self._read_exact(8))[0]
                payload = self._read_exact(length) if length else b""
                if opcode == 0x8:  # close
                    break
                if opcode == 0x9:  # ping -> pong
                    self._send_frame(0xA, payload)
                    continue
                if opcode in (0x1, 0x0):
                    fragment += payload
                    if not fin:
                        continue
                    text = fragment.decode("utf-8")
                    fragment = b""
                    self._dispatch(_json.loads(text))
        except Exception:
            pass
        finally:
            self._closed = True
            for pending in self._pending.values():
                pending.put(None)

    def _dispatch(self, message: Mapping[str, Any]) -> None:
        if message.get("type") == "event":
            self._events.put(dict(message))
            return
        message_id = message.get("id")
        pending = self._pending.pop(int(message_id), None) \
            if isinstance(message_id, int) else None
        if pending is not None:
            pending.put(dict(message))

    def _send_frame(self, opcode: int, payload: bytes) -> None:
        mask = os.urandom(4)
        header = bytearray([0x80 | opcode])
        if len(payload) < 126:
            header.append(0x80 | len(payload))
        elif len(payload) <= 0xFFFF:
            header.append(0x80 | 126)
            header.extend(struct.pack(">H", len(payload)))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack(">Q", len(payload)))
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        with self._lock:
            self._sock.sendall(bytes(header) + mask + masked)

    # -- commands -------------------------------------------------------
    def command(self, method: str,
                params: Mapping[str, Any] | None = None,
                timeout: float = 60.0) -> dict[str, Any]:
        """Send one BiDi command; returns the ``result`` object."""
        if self._closed:
            raise RapidonConnectionError("BiDi connection is closed")
        self._next_id += 1
        message_id = self._next_id
        pending: queue.Queue = queue.Queue()
        self._pending[message_id] = pending
        self._send_frame(0x1, _json.dumps({
            "id": message_id,
            "method": method,
            "params": dict(params or {}),
        }).encode())
        try:
            response = pending.get(timeout=timeout)
        except queue.Empty:
            self._pending.pop(message_id, None)
            raise RapidonConnectionError(
                f"BiDi command {method} timed out after {timeout}s") from None
        if response is None:
            raise RapidonConnectionError(
                f"BiDi connection closed while waiting for {method}")
        if response.get("type") == "error":
            raise BiDiException(
                str(response.get("error", "unknown error")),
                str(response.get("message", "")))
        return dict(response.get("result") or {})

    # session
    def session_status(self) -> dict[str, Any]:
        return self.command("session.status")

    def session_new(self, capabilities: Mapping[str, Any] | None = None,
                    ) -> dict[str, Any]:
        return self.command("session.new", {
            "capabilities": dict(capabilities or {})})

    def session_end(self) -> None:
        try:
            self.command("session.end")
        finally:
            self.close()

    def subscribe(self, events: Iterable[str],
                  contexts: Iterable[str] | None = None) -> str:
        params: dict[str, Any] = {"events": list(events)}
        if contexts is not None:
            params["contexts"] = list(contexts)
        result = self.command("session.subscribe", params)
        return str(result.get("subscription") or "")

    def unsubscribe(self, events: Iterable[str] | None = None,
                    subscriptions: Iterable[str] | None = None) -> None:
        params: dict[str, Any] = {}
        if events is not None:
            params["events"] = list(events)
        if subscriptions is not None:
            params["subscriptions"] = list(subscriptions)
        self.command("session.unsubscribe", params)

    # browsingContext
    def get_tree(self) -> list[dict[str, Any]]:
        return list(self.command("browsingContext.getTree")
                    .get("contexts") or [])

    def create_context(self, context_type: str = "tab",
                       background: bool | None = None) -> str:
        params: dict[str, Any] = {"type": context_type}
        if background is not None:
            params["background"] = background
        return str(self.command("browsingContext.create", params)
                   .get("context") or "")

    def close_context(self, context: str) -> None:
        self.command("browsingContext.close", {"context": context})

    def navigate(self, context: str, url: str,
                 wait: str = "complete") -> dict[str, Any]:
        return self.command("browsingContext.navigate", {
            "context": context, "url": url, "wait": wait})

    def reload(self, context: str) -> dict[str, Any]:
        return self.command("browsingContext.reload", {"context": context})

    def activate(self, context: str) -> None:
        self.command("browsingContext.activate", {"context": context})

    def capture_screenshot(self, context: str) -> bytes:
        result = self.command("browsingContext.captureScreenshot",
                              {"context": context})
        return base64.b64decode(str(result.get("data") or ""))

    def locate_nodes(self, context: str, locator: Mapping[str, Any],
                     max_node_count: int | None = None) -> list[dict[str, Any]]:
        params: dict[str, Any] = {"context": context,
                                  "locator": dict(locator)}
        if max_node_count is not None:
            params["maxNodeCount"] = max_node_count
        return list(self.command("browsingContext.locateNodes", params)
                    .get("nodes") or [])

    # script
    def script_evaluate(self, expression: str, context: str | None = None,
                        await_promise: bool = False) -> dict[str, Any]:
        """Evaluate JS; returns the BiDi remote value dict."""
        if context is None:
            tree = self.get_tree()
            if not tree:
                raise BiDiException("no such frame", "no browsing context")
            context = str(tree[0]["context"])
        result = self.command("script.evaluate", {
            "expression": expression,
            "target": {"context": context},
            "awaitPromise": await_promise,
        })
        if result.get("type") == "exception":
            details = result.get("exceptionDetails") or {}
            raise BiDiException("javascript error",
                                str(details.get("text") or "script error"))
        return dict(result.get("result") or {})

    def script_call_function(self, declaration: str,
                             arguments: Iterable[Mapping[str, Any]] = (),
                             context: str | None = None,
                             await_promise: bool = False) -> dict[str, Any]:
        if context is None:
            tree = self.get_tree()
            if not tree:
                raise BiDiException("no such frame", "no browsing context")
            context = str(tree[0]["context"])
        result = self.command("script.callFunction", {
            "functionDeclaration": declaration,
            "arguments": [dict(a) for a in arguments],
            "target": {"context": context},
            "awaitPromise": await_promise,
        })
        if result.get("type") == "exception":
            details = result.get("exceptionDetails") or {}
            raise BiDiException("javascript error",
                                str(details.get("text") or "script error"))
        return dict(result.get("result") or {})

    def add_preload_script(self, declaration: str) -> str:
        result = self.command("script.addPreloadScript", {
            "functionDeclaration": declaration})
        return str(result.get("script") or "")

    def remove_preload_script(self, script_id: str) -> None:
        self.command("script.removePreloadScript", {"script": script_id})

    def get_realms(self) -> list[dict[str, Any]]:
        return list(self.command("script.getRealms").get("realms") or [])

    # events
    def next_event(self, timeout: float = 10.0) -> Optional[dict[str, Any]]:
        """Next subscribed event, or None on timeout."""
        try:
            return self._events.get(timeout=timeout)
        except queue.Empty:
            return None

    def events(self, timeout: float = 2.0) -> Iterator[dict[str, Any]]:
        """Yield events until ``timeout`` seconds pass with none."""
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            event = self.next_event(timeout=remaining)
            if event is None:
                return
            yield event
            deadline = time.monotonic() + timeout

    def wait_for_event(self, method: str,
                       timeout: float = 10.0) -> dict[str, Any]:
        """Wait for one event by method name (others are queued back)."""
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
        raise BiDiException(
            "timeout", f"no {method} event within {timeout}s")

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        try:
            self._send_frame(0x8, b"")
        except Exception:
            pass
        try:
            self._sock.close()
        except Exception:
            pass

    def __enter__(self) -> "BiDiClient":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()
        return None
