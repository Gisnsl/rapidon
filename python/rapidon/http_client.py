"""Direct HTTP client: ``rapidon.get`` / ``rapidon.post`` / ``rapidon.Session``.

Backend, honestly labelled (``session.backend`` / ``response.backend``):

- ``"native"`` — PyO3 extension ``rapidon._native`` shipped inside
  the unified ``rapidon`` wheel (Rust ``rapidon-network``: pooling,
  cookies, gzip/brotli/deflate, HTTP/2, HTTP/HTTPS/SOCKS5 proxies
  with no silent direct fallback, optional capture/HAR). Default
  whenever the extension is importable (always, in the wheel).
- ``"stdlib"`` — pure-Python ``urllib`` fallback, only when the
  extension is absent (unbuilt source checkout), ``verify=False``
  (native always verifies TLS), or ``stream=True`` (native buffers;
  streaming reads chunk-by-chunk over stdlib, labelled
  ``"stdlib-stream"``). SOCKS needs native; on stdlib it raises
  instead of going direct.

``Session(backend="native")`` refuses to fall back;
``backend="stdlib"`` forces the fallback; ``"auto"`` is default.
"""
from __future__ import annotations

import gzip
import json as _json
import mimetypes
import os
import ssl
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import zlib
from http.cookiejar import CookieJar
from pathlib import Path
from typing import Any, Iterator, Mapping

from .capture import CapturedRequest, CapturedResponse, Headers, pair_exchanges
from .exceptions import (HTTPStatusError, RapidonConnectionError,
                         RapidonError, RapidonTimeoutError)

try:  # optional PyO3 extension rapidon/_native.*.so (not in the
    # 2027.1.0.1 universal wheel; stdlib backend serves HTTP there)
    from . import _native as _native_module
except Exception:  # source checkout without a native build
    _native_module = None  # type: ignore[assignment]

__all__ = ["Response", "Session", "request", "get", "post", "put",
           "delete", "head", "patch", "native_available"]

_DEFAULT_HEADERS = {"User-Agent": "rapidon-python/2027.1.0.3",
                    "Accept-Encoding": "gzip, deflate"}


def native_available() -> bool:
    """True when the ``rapidon._native`` PyO3 extension is importable."""
    return _native_module is not None


class Response:
    """HTTP response; ``text``/``content``/``body`` decompressed.
    ``stream=True`` responses read lazily via :meth:`iter_content`."""

    def __init__(self, status_code: int, headers: Mapping[str, str],
                 content: bytes, url: str, elapsed: float = 0.0,
                 cookies: Mapping[str, str] | None = None,
                 backend: str = "stdlib", stream: Any = None):
        self.status_code = status_code
        self.headers = Headers(headers)
        self._content = content
        self.url = url
        self.elapsed = elapsed
        self.cookies: dict[str, str] = dict(cookies or {})
        self.backend = backend
        self._stream = stream

    @property
    def content(self) -> bytes:
        if self._stream is not None:
            self._content = _decompress(
                self._stream.read(), self.headers.get("Content-Encoding"))
            self.close()
        return self._content

    @property
    def body(self) -> bytes:
        return self.content

    @property
    def ok(self) -> bool:
        return self.status_code < 400

    @property
    def encoding(self) -> str:
        ctype = self.headers.get("Content-Type", "")
        for part in ctype.split(";"):
            part = part.strip()
            if part.lower().startswith("charset="):
                return part.split("=", 1)[1].strip().strip('"')
        return "utf-8"

    @property
    def text(self) -> str:
        return self.content.decode(self.encoding, errors="replace")

    def json(self) -> Any:
        try:
            return _json.loads(self.text)
        except ValueError as exc:
            raise RapidonError(
                f"response from {self.url} is not valid JSON: {exc}") from exc

    def iter_content(self, chunk_size: int = 65536) -> Iterator[bytes]:
        """Yield body chunks; socket chunk-by-chunk for stream=True
        (bounded memory), slices of the buffer otherwise."""
        if chunk_size <= 0:
            raise ValueError("chunk_size must be > 0")
        if self._stream is not None:
            encoding = (self.headers.get("Content-Encoding") or "").lower()
            decompressor = None
            if "gzip" in encoding:
                decompressor = zlib.decompressobj(16 + zlib.MAX_WBITS)
            elif "deflate" in encoding:
                decompressor = zlib.decompressobj()
            try:
                while True:
                    chunk = self._stream.read(chunk_size)
                    if not chunk:
                        break
                    if decompressor is not None:
                        chunk = decompressor.decompress(chunk)
                    if chunk:
                        yield chunk
                if decompressor is not None:
                    tail = decompressor.flush()
                    if tail:
                        yield tail
            finally:
                self.close()
        else:
            body = self._content
            for start in range(0, len(body), chunk_size):
                yield body[start:start + chunk_size]

    def iter_lines(self, chunk_size: int = 65536) -> Iterator[str]:
        buffer = b""
        for chunk in self.iter_content(chunk_size):
            buffer += chunk
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                yield line.decode(
                    self.encoding, errors="replace").rstrip("\r")
        if buffer:
            yield buffer.decode(self.encoding, errors="replace")

    def download_to(self, path: str | os.PathLike,
                    chunk_size: int = 262144) -> int:
        """Stream the body to ``path``; returns bytes written."""
        written = 0
        with open(path, "wb") as handle:
            for chunk in self.iter_content(chunk_size):
                handle.write(chunk)
                written += len(chunk)
        return written

    def close(self) -> None:
        if self._stream is not None:
            try:
                self._stream.close()
            finally:
                self._stream = None

    def raise_for_status(self) -> "Response":
        if self.status_code >= 400:
            raise HTTPStatusError(self.status_code, self.url)
        return self

    def __enter__(self) -> "Response":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()

    def __repr__(self) -> str:  # pragma: no cover - cosmetic
        return f"<Response [{self.status_code}] {self.url}>"


def _decompress(body: bytes, encoding: str | None) -> bytes:
    enc = (encoding or "").lower()
    try:
        if "gzip" in enc:
            return gzip.decompress(body)
        if "deflate" in enc:
            return zlib.decompress(body)
    except (OSError, zlib.error):
        return body
    return body


def _parse_set_cookies(headers: Any) -> dict[str, str]:
    cookies: dict[str, str] = {}
    if hasattr(headers, "get_all"):
        raws = headers.get_all("Set-Cookie") or []
    else:
        raw = Headers(headers).get("Set-Cookie")
        raws = [raw] if raw else []
    for raw in raws:
        first = str(raw).split(";", 1)[0]
        if "=" in first:
            name, value = first.split("=", 1)
            cookies[name.strip()] = value.strip()
    return cookies


def _encode_multipart(data: Mapping[str, Any] | None,
                      files: Mapping[str, Any]) -> tuple[bytes, str]:
    """multipart/form-data: text fields + files (bytes/str/path or
    ``(filename, content[, content_type])`` tuples)."""
    boundary = "rapidon-" + uuid.uuid4().hex
    chunks: list[bytes] = []
    for name, value in (data or {}).items():
        chunks.append(
            f"--{boundary}\r\nContent-Disposition: form-data; "
            f'name="{name}"\r\n\r\n{value}\r\n'.encode())
    for name, value in files.items():
        filename, content_type = str(name), "application/octet-stream"
        content: bytes
        if isinstance(value, tuple):
            filename = str(value[0])
            raw = value[1]
            if len(value) > 2:
                content_type = str(value[2])
            content = bytes(raw) if isinstance(raw, (bytes, bytearray)) \
                else str(raw).encode()
        elif isinstance(value, (bytes, bytearray)):
            content = bytes(value)
        elif isinstance(value, (str, os.PathLike)) and Path(value).is_file():
            filename = Path(value).name
            content = Path(value).read_bytes()
            content_type = mimetypes.guess_type(filename)[0] or content_type
        else:
            content = str(value).encode()
        chunks.append(
            f"--{boundary}\r\nContent-Disposition: form-data; "
            f'name="{name}"; filename="{filename}"\r\n'
            f"Content-Type: {content_type}\r\n\r\n".encode()
            + content + b"\r\n")
    chunks.append(f"--{boundary}--\r\n".encode())
    return b"".join(chunks), f"multipart/form-data; boundary={boundary}"


class Session:
    """Stateful HTTP session; cookies persist. ``proxy`` may be
    http/https/socks5 (native); a failing proxy always raises, never
    silently goes direct. ``capture=True`` (native) records
    exchanges for :meth:`captured`/:meth:`export_har`."""

    def __init__(self, proxy: str | None = None, timeout: float = 30.0,
                 verify: bool = True,
                 headers: Mapping[str, str] | None = None,
                 backend: str = "auto", capture: bool = False):
        if backend not in ("auto", "native", "stdlib"):
            raise ValueError("backend must be 'auto', 'native' or 'stdlib'")
        self.timeout = timeout
        self.verify = verify
        self.proxy = proxy
        self.headers: dict[str, str] = dict(_DEFAULT_HEADERS)
        if headers:
            self.headers.update(headers)
        self.cookies = CookieJar()
        self._cookie_dict: dict[str, str] = {}
        self.capture_enabled = capture
        if backend == "native" and not native_available():
            raise RapidonError(
                "backend='native' requested but rapidon._native is not "
                "importable; install the unified rapidon wheel or use "
                "backend='stdlib'")
        if backend == "native" and not verify:
            raise RapidonError(
                "the native client always verifies TLS; use "
                "backend='stdlib' with verify=False if really needed")
        use_native = backend == "native" or (
            backend == "auto" and native_available() and verify)
        if capture and not use_native:
            raise RapidonError(
                "capture=True needs the native backend; stdlib "
                "fallback does not record")
        self.backend = "native" if use_native else "stdlib"
        self._native_client: Any = None
        if use_native:
            assert _native_module is not None
            try:
                self._native_client = _native_module.Client(
                    proxy=proxy, timeout=timeout, capture=capture)
            except Exception as exc:
                raise self._map_native_error(exc) from exc
        self._opener = self._build_opener(proxy, verify)

    def _build_opener(self, proxy: str | None, verify: bool) -> Any:
        handlers: list[Any] = [
            urllib.request.HTTPCookieProcessor(self.cookies)]
        if proxy:
            scheme = urllib.parse.urlparse(proxy).scheme.lower()
            if scheme.startswith("socks"):
                if self.backend != "native":
                    raise RapidonError(
                        "SOCKS proxy for rapidon.get needs the native "
                        "backend (rapidon._native in the unified "
                        "wheel); refusing direct fallback")
                # stdlib path (stream) cannot SOCKS; guarded at use.
                handlers.append(urllib.request.ProxyHandler({}))
            else:
                handlers.append(urllib.request.ProxyHandler(
                    {"http": proxy, "https": proxy}))
        if not verify:
            handlers.append(urllib.request.HTTPSHandler(
                context=ssl._create_unverified_context()))
        return urllib.request.build_opener(*handlers)

    @staticmethod
    def _map_native_error(exc: Exception) -> RapidonError:
        name = type(exc).__name__
        if name == "RequestTimeoutError":
            return RapidonTimeoutError(str(exc))
        if name in ("ConnectError", "InvalidProxyError", "InvalidUrlError",
                    "InvalidHeaderError", "RedirectError",
                    "ResponseBodyError", "JsonError"):
            return RapidonConnectionError(str(exc))
        return RapidonError(str(exc))

    def get_cookies(self) -> dict[str, str]:
        jar: dict[str, str] = {c.name: c.value or ""
                               for c in self.cookies}
        jar.update(self._cookie_dict)
        return jar

    def captured(self) -> tuple[list[CapturedRequest],
                                 list[CapturedResponse]]:
        """Recorded exchanges as capture objects (capture=True)."""
        if self._native_client is None:
            raise RapidonError(
                "captured() needs Session(capture=True) on native")
        entries = self._native_client.captured()
        return pair_exchanges(
            [e["request"] for e in entries],
            [e["response"] for e in entries if e.get("response")])

    def export_har(self) -> str:
        if self._native_client is None:
            raise RapidonError(
                "export_har() needs Session(capture=True) on native")
        return str(self._native_client.export_har())

    def clear_capture(self) -> None:
        if self._native_client is None:
            raise RapidonError(
                "clear_capture() needs Session(capture=True) on native")
        self._native_client.clear_capture()

    def request(self, method: str, url: str, *,
                params: Mapping[str, Any] | None = None,
                data: Mapping[str, Any] | bytes | str | None = None,
                json: Any = None,
                files: Mapping[str, Any] | None = None,
                headers: Mapping[str, str] | None = None,
                timeout: float | None = None,
                proxy: str | None = None,
                stream: bool = False) -> Response:
        req_headers = dict(self.headers)
        if headers:
            req_headers.update(headers)
        body: bytes | None = None
        if files is not None:
            form = data if isinstance(data, Mapping) else None
            body, content_type = _encode_multipart(form, files)
            req_headers.setdefault("Content-Type", content_type)
        elif json is not None:
            body = _json.dumps(json).encode("utf-8")
            req_headers.setdefault("Content-Type", "application/json")
        elif isinstance(data, Mapping):
            body = urllib.parse.urlencode(data).encode("utf-8")
            req_headers.setdefault(
                "Content-Type", "application/x-www-form-urlencoded")
        elif isinstance(data, str):
            body = data.encode("utf-8")
        elif isinstance(data, (bytes, bytearray)):
            body = bytes(data)
        effective_timeout = self.timeout if timeout is None else timeout
        if self.backend == "native" and not stream:
            return self._request_native(
                method, url, params=params, body=body,
                headers=req_headers, timeout=effective_timeout,
                proxy=proxy)
        return self._request_stdlib(
            method, url, params=params, body=body, headers=req_headers,
            timeout=effective_timeout, proxy=proxy, stream=stream)

    def _request_native(self, method: str, url: str, *,
                        params: Mapping[str, Any] | None,
                        body: bytes | None, headers: dict[str, str],
                        timeout: float, proxy: str | None) -> Response:
        started = time.monotonic()
        try:
            raw = self._native_client.request(
                method.upper(), url, headers=headers,
                params={k: str(v) for k, v in params.items()}
                if params else None,
                body=body, timeout=timeout, proxy=proxy)
        except Exception as exc:
            raise self._map_native_error(exc) from exc
        cookies = _parse_set_cookies(raw.headers)
        self._cookie_dict.update(cookies)
        return Response(
            status_code=int(raw.status_code), headers=dict(raw.headers),
            content=bytes(raw.content), url=str(raw.url),
            elapsed=time.monotonic() - started, cookies=cookies,
            backend="native")

    def _request_stdlib(self, method: str, url: str, *,
                        params: Mapping[str, Any] | None,
                        body: bytes | None, headers: dict[str, str],
                        timeout: float, proxy: str | None,
                        stream: bool) -> Response:
        effective_proxy = proxy if proxy is not None else self.proxy
        if effective_proxy and urllib.parse.urlparse(
                effective_proxy).scheme.lower().startswith("socks"):
            raise RapidonError(
                "streaming/stdlib requests cannot use a SOCKS proxy; "
                "refusing to go direct")
        opener = self._build_opener(proxy, self.verify) \
            if proxy is not None and proxy != self.proxy else self._opener
        if params:
            sep = "&" if "?" in url else "?"
            url = url + sep + urllib.parse.urlencode(params)
        req = urllib.request.Request(url, data=body, headers=headers,
                                     method=method.upper())
        started = time.monotonic()
        try:
            raw = opener.open(req, timeout=timeout)
        except urllib.error.HTTPError as exc:
            raw = exc
        except TimeoutError as exc:
            raise RapidonTimeoutError(f"timed out: {method} {url}") from exc
        except urllib.error.URLError as exc:
            if isinstance(exc.reason, TimeoutError):
                raise RapidonTimeoutError(
                    f"timed out: {method} {url}") from exc
            raise RapidonConnectionError(
                f"{method} {url} failed: {exc.reason}") from exc
        cookies = _parse_set_cookies(raw.headers)
        self._cookie_dict.update(cookies)
        if stream:
            return Response(
                status_code=raw.status,
                headers=dict(raw.headers.items()), content=b"",
                url=raw.geturl(), elapsed=time.monotonic() - started,
                cookies=cookies, backend="stdlib-stream", stream=raw)
        with raw:
            content = _decompress(raw.read(),
                                  raw.headers.get("Content-Encoding"))
            return Response(
                status_code=raw.status,
                headers=dict(raw.headers.items()), content=content,
                url=raw.geturl(), elapsed=time.monotonic() - started,
                cookies=cookies, backend="stdlib")

    def get(self, url: str, **kwargs: Any) -> Response:
        return self.request("GET", url, **kwargs)

    def post(self, url: str, **kwargs: Any) -> Response:
        return self.request("POST", url, **kwargs)

    def put(self, url: str, **kwargs: Any) -> Response:
        return self.request("PUT", url, **kwargs)

    def delete(self, url: str, **kwargs: Any) -> Response:
        return self.request("DELETE", url, **kwargs)

    def head(self, url: str, **kwargs: Any) -> Response:
        return self.request("HEAD", url, **kwargs)

    def patch(self, url: str, **kwargs: Any) -> Response:
        return self.request("PATCH", url, **kwargs)

    def close(self) -> None:
        self.cookies.clear()
        self._cookie_dict.clear()
        self._native_client = None

    def __enter__(self) -> "Session":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()


def request(method: str, url: str, *, proxy: str | None = None,
            verify: bool = True, backend: str = "auto",
            **kwargs: Any) -> Response:
    """One-shot request (fresh session; cookies do not persist)."""
    with Session(proxy=proxy, verify=verify, backend=backend) as session:
        return session.request(method, url, **kwargs)


def get(url: str, **kwargs: Any) -> Response:
    return request("GET", url, **kwargs)


def post(url: str, **kwargs: Any) -> Response:
    return request("POST", url, **kwargs)


def put(url: str, **kwargs: Any) -> Response:
    return request("PUT", url, **kwargs)


def delete(url: str, **kwargs: Any) -> Response:
    return request("DELETE", url, **kwargs)


def head(url: str, **kwargs: Any) -> Response:
    return request("HEAD", url, **kwargs)


def patch(url: str, **kwargs: Any) -> Response:
    return request("PATCH", url, **kwargs)
