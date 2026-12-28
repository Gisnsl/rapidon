"""Capture objects: the spec §6 object API over driver capture.

``page.requests[i].url`` / ``.method`` / ``.headers`` / ``.body`` and
``page.responses[i].status_code`` / ``.headers`` / ``.text`` /
``.json()`` / ``.body`` are real objects, not bare dicts.

Backward compatibility: every capture object is also a ``dict``
subclass holding the driver's raw payload verbatim, so existing code
using ``entry["url"]``, ``entry.get("status")``, ``entry["body"]``
(the raw captured body *string*), ``dict(entry)`` or JSON
serialisation keeps working unchanged. Attribute access is the typed
view: ``.body``/``.content`` are ``bytes``, ``.text`` is ``str``,
``.headers`` is a case-insensitive :class:`Headers` mapping.

Nothing here synthesises data: fields the engine does not expose
(e.g. transport request headers, ``resourceType`` on completed
entries) stay absent/``None`` exactly as the driver reported them.
"""
from __future__ import annotations

import json as _json
from typing import Any, Iterable, Iterator, Mapping, Optional

from .exceptions import HTTPStatusError, RapidonError

__all__ = ["Headers", "CapturedRequest", "CapturedResponse",
           "CaptureRequest", "CaptureResponse", "NavigationResult",
           "WebSocketEvent"]


class Headers(dict):
    """Case-insensitive HTTP headers mapping (a real ``dict``).

    Original casing is preserved for iteration/serialisation; lookup,
    ``get`` and ``in`` ignore case, as HTTP requires.
    """

    def __init__(self, data: Mapping[str, Any] | Iterable[tuple[str, Any]]
                 | None = None):
        super().__init__()
        if data:
            items = data.items() if isinstance(data, Mapping) else data
            for key, value in items:
                self[str(key)] = str(value)

    def _key(self, name: str) -> str | None:
        wanted = str(name).lower()
        for key in dict.keys(self):
            if key.lower() == wanted:
                return key
        return None

    def __getitem__(self, name: str) -> str:
        key = self._key(name)
        if key is None:
            raise KeyError(name)
        return dict.__getitem__(self, key)

    def __contains__(self, name: object) -> bool:
        return isinstance(name, str) and self._key(name) is not None

    def get(self, name: str, default: Any = None) -> Any:  # type: ignore[override]
        key = self._key(name)
        return default if key is None else dict.__getitem__(self, key)

    def __setitem__(self, name: str, value: Any) -> None:
        existing = self._key(name)
        if existing is not None and existing != name:
            dict.__delitem__(self, existing)
        dict.__setitem__(self, str(name), str(value))


def _body_bytes(raw: Any) -> bytes:
    if raw is None:
        return b""
    if isinstance(raw, (bytes, bytearray)):
        return bytes(raw)
    return str(raw).encode("utf-8", "replace")


class _CaptureBase(dict):
    """Dict-backed capture entry with typed attribute access."""

    def __init__(self, raw: Mapping[str, Any] | None = None):
        super().__init__(dict(raw or {}))

    @property
    def raw(self) -> dict[str, Any]:
        """The driver's payload verbatim, as a plain dict."""
        return dict(self)

    def to_dict(self) -> dict[str, Any]:
        return dict(self)

    @property
    def id(self) -> Any:
        return dict.get(self, "id")

    @property
    def method(self) -> str:
        return str(dict.get(self, "method") or "")

    @property
    def url(self) -> str:
        return str(dict.get(self, "url") or "")

    @property
    def headers(self) -> Headers:
        return Headers(dict.get(self, "headers") or {})

    @property
    def body(self) -> bytes:
        """Captured body as bytes (``b""`` when none was captured)."""
        return _body_bytes(dict.get(self, "body"))

    @property
    def content(self) -> bytes:
        return self.body

    @property
    def text(self) -> str:
        raw = dict.get(self, "body")
        if raw is None:
            return ""
        if isinstance(raw, (bytes, bytearray)):
            return bytes(raw).decode("utf-8", "replace")
        return str(raw)

    @property
    def body_size(self) -> int | None:
        value = dict.get(self, "bodySize")
        return int(value) if isinstance(value, (int, float)) else None

    @property
    def body_truncated(self) -> bool:
        return bool(dict.get(self, "bodyTruncated"))

    @property
    def started_at_unix_ms(self) -> int | None:
        value = dict.get(self, "startedAtUnixMs")
        return int(value) if isinstance(value, (int, float)) else None

    @property
    def duration_ms(self) -> float | None:
        value = dict.get(self, "durationMs")
        return float(value) if isinstance(value, (int, float)) else None

    def json(self) -> Any:
        """Parse the captured body as JSON (raises RapidonError)."""
        try:
            return _json.loads(self.text)
        except ValueError as exc:
            raise RapidonError(
                f"captured body from {self.url} is not valid JSON: {exc}"
            ) from exc


class CapturedRequest(_CaptureBase):
    """One captured request (``page.requests[i]``).

    ``.response`` is the paired :class:`CapturedResponse` when the
    driver captured one for the same capture id, else ``None``
    (still pending, blocked, or failed before a response).
    """

    def __init__(self, raw: Mapping[str, Any] | None = None,
                 response: "CapturedResponse | None" = None):
        super().__init__(raw)
        self._response = response

    @property
    def response(self) -> "CapturedResponse | None":
        return self._response

    @property
    def pending(self) -> bool:
        return bool(dict.get(self, "pending"))

    @property
    def resource_type(self) -> str | None:
        value = dict.get(self, "resourceType")
        return str(value) if value else None

    @property
    def status_code(self) -> int | None:
        """Paired response status, or None when no response captured."""
        return self._response.status_code if self._response else None

    def __repr__(self) -> str:
        return f"<CapturedRequest {self.method} {self.url}>"


class CapturedResponse(_CaptureBase):
    """One captured response (``page.responses[i]``).

    ``.request`` is the paired :class:`CapturedRequest` when known.
    """

    def __init__(self, raw: Mapping[str, Any] | None = None,
                 request: CapturedRequest | None = None):
        super().__init__(raw)
        self._request = request

    @property
    def request(self) -> CapturedRequest | None:
        return self._request

    @property
    def request_url(self) -> str:
        return str(dict.get(self, "requestUrl") or self.url)

    @property
    def status_code(self) -> int | None:
        value = dict.get(self, "status")
        return int(value) if isinstance(value, (int, float)) else None

    @property
    def status(self) -> int | None:
        return self.status_code

    @property
    def ok(self) -> bool:
        code = self.status_code
        return code is not None and code < 400

    @property
    def mime_type(self) -> str | None:
        value = dict.get(self, "mimeType")
        if value:
            return str(value)
        ctype = self.headers.get("Content-Type")
        return ctype.split(";", 1)[0].strip() if ctype else None

    @property
    def content_type(self) -> str | None:
        return self.headers.get("Content-Type") or self.mime_type

    @property
    def encoding(self) -> str:
        ctype = self.headers.get("Content-Type", "")
        for part in ctype.split(";"):
            part = part.strip()
            if part.lower().startswith("charset="):
                return part.split("=", 1)[1].strip().strip('"')
        return "utf-8"

    def raise_for_status(self) -> "CapturedResponse":
        code = self.status_code
        if code is not None and code >= 400:
            raise HTTPStatusError(code, self.url)
        return self

    def __repr__(self) -> str:
        return f"<CapturedResponse [{self.status_code}] {self.url}>"


# Shorter aliases (spec wording: request/response objects).
CaptureRequest = CapturedRequest
CaptureResponse = CapturedResponse


class NavigationResult(dict):
    """Real result of ``page.goto(url)`` (spec §4/§10).

    ``url``/``title`` are read back from the driver after navigation;
    ``status_code``/``response``/``request``/``redirect_chain`` come
    from the capture entries recorded *during* this navigation.
    When capture is disabled (or the navigation produced no captured
    response) ``status_code`` and ``response`` are ``None`` — never
    invented. Dict access (``result["url"]`` etc.) mirrors the
    attributes for convenience.
    """

    def __init__(self, *, requested_url: str, url: str,
                 title: str = "",
                 response: CapturedResponse | None = None,
                 request: CapturedRequest | None = None,
                 redirect_chain: Iterable[CapturedResponse] = (),
                 elapsed: float = 0.0):
        self.requested_url = requested_url
        self.url = url
        self.title = title
        self.response = response
        self.request = request
        self.redirect_chain = list(redirect_chain)
        self.elapsed = elapsed
        super().__init__(
            requested_url=requested_url, url=url, title=title,
            status_code=self.status_code, ok=self.ok, elapsed=elapsed,
            redirect_chain=[r.url for r in self.redirect_chain])

    @property
    def status_code(self) -> int | None:
        return self.response.status_code if self.response else None

    @property
    def status(self) -> int | None:
        return self.status_code

    @property
    def ok(self) -> bool:
        code = self.status_code
        return code is not None and code < 400

    @property
    def headers(self) -> Headers:
        return self.response.headers if self.response else Headers()

    @property
    def body(self) -> bytes:
        if self.response is None:
            raise RapidonError(
                "no captured response for this navigation "
                "(capture disabled or nothing recorded); body unavailable")
        return self.response.body

    @property
    def content(self) -> bytes:
        return self.body

    @property
    def text(self) -> str:
        if self.response is None:
            raise RapidonError(
                "no captured response for this navigation "
                "(capture disabled or nothing recorded); text unavailable")
        return self.response.text

    def json(self) -> Any:
        if self.response is None:
            raise RapidonError(
                "no captured response for this navigation; "
                "json() unavailable")
        return self.response.json()

    def raise_for_status(self) -> "NavigationResult":
        code = self.status_code
        if code is not None and code >= 400:
            raise HTTPStatusError(code, self.url)
        return self

    def __repr__(self) -> str:
        return f"<NavigationResult [{self.status_code}] {self.url}>"


class WebSocketEvent(dict):
    """One captured WebSocket event (HAR ``_webSocketMessages`` /
    driver websocket capture), dict-backed like the other objects."""

    @property
    def url(self) -> str:
        return str(dict.get(self, "url") or "")

    @property
    def kind(self) -> str:
        return str(dict.get(self, "kind") or dict.get(self, "type") or "")

    @property
    def data(self) -> Any:
        return dict.get(self, "data")

    def __repr__(self) -> str:
        return f"<WebSocketEvent {self.kind} {self.url}>"


def pair_exchanges(
        request_entries: Iterable[Mapping[str, Any]],
        response_entries: Iterable[Mapping[str, Any]],
) -> tuple[list[CapturedRequest], list[CapturedResponse]]:
    """Build paired request/response objects from raw driver entries.

    Pairing is by capture ``id`` only — entries without an id
    (still-pending requests) stay unpaired rather than guessed.
    """
    requests = [CapturedRequest(e) for e in request_entries]
    responses = [CapturedResponse(e) for e in response_entries]
    by_id = {r.id: r for r in responses if r.id is not None}
    req_by_id = {q.id: q for q in requests if q.id is not None}
    for req in requests:
        if req.id is not None and req.id in by_id:
            req._response = by_id[req.id]
    for resp in responses:
        if resp.id is not None and resp.id in req_by_id:
            resp._request = req_by_id[resp.id]
    return requests, responses
