"""HAR 1.2 import/export helpers for the Python SDK.

Export comes from the real driver capture (``Page.har()`` /
``Page.export_har()``); import is client-side: the driver exposes no
HAR-import endpoint, so :func:`load_har` parses a HAR document (ours,
Chrome's, or another tool's) into a :class:`HarDocument` you can
filter, summarize and re-export — it does not inject entries into a
live session and does not pretend to.

WebSocket entries (``_webSocketMessages`` extension) are exposed
via :meth:`HarDocument.websocket_connections`; the engine feeds
live WebSocket events into capture (round 5), and imported HAR
documents (e.g. from Chrome) work the same way.
"""
from __future__ import annotations

import json as _json
import os
import urllib.parse
from collections import Counter
from pathlib import Path
from typing import Any, Iterable, Mapping, Union

__all__ = ["HarDocument", "load_har", "dump_har"]

HarSource = Union[Mapping[str, Any], str, bytes, os.PathLike]


class HarDocument:
    """A parsed HAR 1.2 document (thin wrapper over the real dict)."""

    def __init__(self, document: Mapping[str, Any]):
        if not isinstance(document, Mapping):
            raise ValueError(
                f"HAR document must be a mapping, got {type(document).__name__}")
        log = document.get("log")
        if not isinstance(log, Mapping) or \
                not isinstance(log.get("entries"), list):
            raise ValueError(
                "not a HAR document: missing log.entries array")
        # Deep-copy through JSON so callers cannot mutate our state
        # (and non-JSON values fail loudly here, not later).
        self._doc: dict[str, Any] = _json.loads(_json.dumps(document))

    # -- access ------------------------------------------------------
    @property
    def document(self) -> dict[str, Any]:
        """The underlying HAR dict (a copy; mutating it is safe)."""
        return _json.loads(_json.dumps(self._doc))

    @property
    def entries(self) -> list[dict[str, Any]]:
        return list(self._doc["log"]["entries"])

    def __len__(self) -> int:
        return len(self._doc["log"]["entries"])

    def __iter__(self):
        return iter(self.entries)

    def __repr__(self) -> str:  # pragma: no cover - cosmetic
        return f"<HarDocument {len(self)} entries>"

    # -- filtering / querying -----------------------------------------
    def filter(self, *, domain: str | None = None,
               method: str | None = None,
               status: int | Iterable[int] | None = None,
               resource_type: str | None = None,
               url_contains: str | None = None,
               only_errors: bool = False) -> "HarDocument":
        """A new HarDocument with matching entries (contents untouched).

        ``domain`` matches the host exactly or as a parent domain.
        ``resource_type`` matches the entry's ``_resourceType``
        extension (absent on entries whose producer did not supply
        one — those never match an include filter). ``only_errors``
        keeps entries with status 0 or >= 400.
        """
        statuses: set[int] | None = None
        if status is not None:
            statuses = {status} if isinstance(status, int) else set(status)
        kept: list[dict[str, Any]] = []
        for entry in self.entries:
            request = entry.get("request") or {}
            response = entry.get("response") or {}
            url = str(request.get("url") or "")
            if domain is not None:
                host = (urllib.parse.urlparse(url).hostname or "").lower()
                wanted = domain.lower().lstrip(".")
                if host != wanted and not host.endswith("." + wanted):
                    continue
            if method is not None and \
                    str(request.get("method") or "").upper() != method.upper():
                continue
            entry_status = response.get("status")
            if statuses is not None and entry_status not in statuses:
                continue
            if only_errors and not (
                    entry_status == 0
                    or (isinstance(entry_status, int) and entry_status >= 400)):
                continue
            if resource_type is not None and \
                    str(entry.get("_resourceType") or "").lower() != \
                    resource_type.lower():
                continue
            if url_contains is not None and url_contains not in url:
                continue
            kept.append(entry)
        doc = self.document
        doc["log"]["entries"] = kept
        return HarDocument(doc)

    def find(self, url_contains: str) -> list[dict[str, Any]]:
        """Entries whose request URL contains ``url_contains``."""
        return self.filter(url_contains=url_contains).entries

    def summary(self) -> dict[str, Any]:
        """Counts by status class, method, domain and resource type,
        plus total recorded time. Computed from the real entries."""
        by_status: Counter[str] = Counter()
        by_method: Counter[str] = Counter()
        by_domain: Counter[str] = Counter()
        by_resource_type: Counter[str] = Counter()
        total_time = 0.0
        for entry in self.entries:
            request = entry.get("request") or {}
            response = entry.get("response") or {}
            status = response.get("status")
            if isinstance(status, int) and status > 0:
                by_status[f"{status // 100}xx"] += 1
            else:
                by_status["error"] += 1
            by_method[str(request.get("method") or "").upper() or "?"] += 1
            host = urllib.parse.urlparse(
                str(request.get("url") or "")).hostname
            by_domain[host or "?"] += 1
            by_resource_type[
                str(entry.get("_resourceType") or "unknown").lower()] += 1
            time_ms = entry.get("time")
            if isinstance(time_ms, (int, float)):
                total_time += float(time_ms)
        return {
            "entries": len(self),
            "by_status_class": dict(by_status),
            "by_method": dict(by_method),
            "by_domain": dict(by_domain),
            "by_resource_type": dict(by_resource_type),
            "total_time_ms": total_time,
            "websocket_connections": len(self.websocket_connections()),
        }

    # -- extensions -----------------------------------------------------
    def websocket_connections(self) -> list[dict[str, Any]]:
        """WebSocket connection entries (``_webSocketMessages``).

        Each item: ``url``, ``messages`` (the raw extension array),
        ``connection`` (the ``_webSocketConnection`` object or None
        for Chrome entries), ``initiator`` (or None).
        """
        out: list[dict[str, Any]] = []
        for entry in self.entries:
            messages = entry.get("_webSocketMessages")
            if messages is None:
                continue
            out.append({
                "url": (entry.get("request") or {}).get("url"),
                "messages": list(messages),
                "connection": entry.get("_webSocketConnection"),
                "initiator": entry.get("_initiator"),
            })
        return out

    def initiators(self) -> list[dict[str, Any]]:
        """``_initiator`` objects present on entries (absent = the
        producer did not know; never inferred here)."""
        return [dict(e["_initiator"]) for e in self.entries
                if isinstance(e.get("_initiator"), Mapping)]

    # -- export ---------------------------------------------------------
    def to_json(self, *, indent: int | None = 2) -> str:
        return _json.dumps(self._doc, indent=indent)

    def save(self, path: str | os.PathLike) -> Path:
        """Write the HAR document to ``path``; returns the Path."""
        target = Path(path)
        target.write_text(self.to_json(), encoding="utf-8")
        return target


def load_har(source: HarSource) -> HarDocument:
    """Import a HAR document from a dict, JSON text/bytes, or a file path.

    Client-side only (the driver has no HAR-import endpoint). Raises
    ``ValueError`` for anything that is not a HAR document with a
    ``log.entries`` array.
    """
    if isinstance(source, Mapping):
        return HarDocument(source)
    if isinstance(source, (bytes, bytearray)):
        return HarDocument(_json.loads(bytes(source).decode("utf-8")))
    if isinstance(source, (str, os.PathLike)):
        text = str(source)
        stripped = text.lstrip()
        if stripped.startswith("{"):
            return HarDocument(_json.loads(text))
        path = Path(source)
        if not path.is_file():
            raise FileNotFoundError(f"HAR file not found: {path}")
        return HarDocument(
            _json.loads(path.read_text(encoding="utf-8")))
    raise ValueError(f"cannot load HAR from {type(source).__name__}")


def dump_har(document: HarDocument | Mapping[str, Any],
             path: str | os.PathLike) -> Path:
    """Write ``document`` (HarDocument or raw HAR dict) to ``path``."""
    doc = document if isinstance(document, HarDocument) \
        else HarDocument(document)
    return doc.save(path)
