"""Browser automation over rapidon-driver's W3C WebDriver subset.

This talks real HTTP to a real rapidon-driver process. There is no bundled
browser, no Selenium, no ChromeDriver and no Chromium anywhere in this
path: if no driver is reachable and no driver binary can be launched,
:func:`launch` raises :class:`DriverNotFoundError` saying exactly that.

Commands the driver/engine cannot honour are still sent to the
standard W3C endpoints; the driver's ``unsupported operation`` /
``unknown command`` error surfaces as
:class:`UnsupportedOperationException` /
:class:`UnknownCommandException`. The SDK never fakes a result.
Round 5f session surface exposed here: persistent ``user_data_dir``,
identity ``platform``/``browser_version``/``screen``, real
``page_load_strategy`` (``none`` = commit point), honoured
``accept_insecure_certs``, driver ``auth_token``, the fingerprint
self-check (``browser.fingerprint()``) and the same-session CDP
endpoint (``browser.cdp_url`` / ``browser.cdp()``).

Driver contract: see ``docs/WEBDRIVER.md`` in the repository root and
``python/README.md`` for the endpoint table this client uses.
"""
from __future__ import annotations

import atexit
import base64
import http.client
import json as _json
import os
import shutil
import socket
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable, Mapping, Optional, Sequence, Tuple, Union

from .capture import (CapturedRequest, CapturedResponse, Headers,
                      NavigationResult, WebSocketEvent, pair_exchanges)
from .exceptions import (CaptureNotAvailableError, DriverNotFoundError,
                         DriverProcessExitedError,
                         InvalidSessionIdException, NoSuchFrameException,
                         RapidonConnectionError, RapidonTimeoutError,
                         UnsupportedOperationException, webdriver_error)

__all__ = ["By", "Keys", "Element", "ShadowRoot", "Alert", "Select",
           "Page", "Browser", "Profile", "ActionChains", "launch",
           "CapturedRequest", "CapturedResponse", "NavigationResult",
           "Headers", "WebSocketEvent"]

SHADOW_KEY = "shadow-6066-11e4-a52e-4f735466cecf"

ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
# Legacy JSONWP element key some drivers still emit.
_LEGACY_ELEMENT_KEY = "ELEMENT"


class By:
    """Locator strategies, sent verbatim as the W3C ``using`` value.

    All eight are implemented by rapidon-driver (``id``/``name``/
    ``class name`` are Selenium-style conveniences alongside the strict
    W3C strategies). If a driver rejects one it returns a W3C error,
    which surfaces here as a typed exception, unchanged.
    """

    ID = "id"
    NAME = "name"
    CLASS_NAME = "class name"
    TAG_NAME = "tag name"
    LINK_TEXT = "link text"
    PARTIAL_LINK_TEXT = "partial link text"
    CSS_SELECTOR = "css selector"
    XPATH = "xpath"


class Keys:
    """Special keys (W3C WebDriver key values, Selenium-compatible).

    Send them through ``element.send_keys(Keys.ENTER)`` or
    ``ActionChains.key_down(Keys.CONTROL)``; the driver turns them
    into real key events.
    """

    NULL = "\ue000"
    CANCEL = "\ue001"
    HELP = "\ue002"
    BACKSPACE = "\ue003"
    BACK_SPACE = BACKSPACE
    TAB = "\ue004"
    CLEAR = "\ue005"
    RETURN = "\ue006"
    ENTER = "\ue007"
    SHIFT = "\ue008"
    CONTROL = "\ue009"
    ALT = "\ue00a"
    PAUSE = "\ue00b"
    ESCAPE = "\ue00c"
    SPACE = "\ue00d"
    PAGE_UP = "\ue00e"
    PAGE_DOWN = "\ue00f"
    END = "\ue010"
    HOME = "\ue011"
    ARROW_LEFT = "\ue012"
    LEFT = ARROW_LEFT
    ARROW_UP = "\ue013"
    UP = ARROW_UP
    ARROW_RIGHT = "\ue014"
    RIGHT = ARROW_RIGHT
    ARROW_DOWN = "\ue015"
    DOWN = ARROW_DOWN
    INSERT = "\ue016"
    DELETE = "\ue017"
    SEMICOLON = "\ue018"
    EQUALS = "\ue019"
    F1 = "\ue031"
    F2 = "\ue032"
    F3 = "\ue033"
    F4 = "\ue034"
    F5 = "\ue035"
    F6 = "\ue036"
    F7 = "\ue037"
    F8 = "\ue038"
    F9 = "\ue039"
    F10 = "\ue03a"
    F11 = "\ue03b"
    F12 = "\ue03c"
    META = "\ue03d"
    COMMAND = META


PLATFORMS = ("windows", "macos", "linux", "android")
PAGE_LOAD_STRATEGIES = ("normal", "eager", "none")


@dataclass(frozen=True)
class Profile:
    """Per-session browser profile.

    Applied by the current driver (verified against session creation):
    ``user_agent`` (``rapidon:options.userAgent``), ``viewport``
    (``rapidon:options.viewport``) and ``proxy`` (W3C proxy capability
    + ``rapidon:options.proxy``; a dead/invalid proxy fails loudly, no
    silent direct fallback).

    Round 5f identity/persistence fields: ``user_data_dir``
    (``rapidon:options.userDataDir`` — cookies + localStorage survive
    session delete and driver restart; created owner-only),
    ``platform`` (``windows``/``macos``/``linux``/``android``),
    ``browser_version`` (Chrome major, e.g. ``"145"`` or ``145``;
    sent as ``rapidon:options.browserVersion`` and the W3C
    ``browserVersion`` capability) and ``screen`` ``(width, height)``
    — UA, ``navigator.platform``, ``userAgentData``, ``screen.*`` and
    wire ``sec-ch-ua*`` headers agree. ``page_load_strategy`` is the
    W3C capability (``none`` returns at the commit point, ``eager``
    at DOMContentLoaded, ``normal`` at load) and
    ``accept_insecure_certs`` the W3C capability (default: TLS
    verification on; ``True`` accepts self-signed certificates for
    this session only).

    ``locale`` / ``timezone`` and the round-5f fields above are
    *verified*: unless the driver echoes them back in the returned
    session capabilities, ``launch`` deletes the session and raises
    :class:`UnsupportedOperationException` rather than pretending
    they were applied.
    """

    user_agent: Optional[str] = None
    viewport: Optional[Tuple[int, int]] = None  # (width, height)
    proxy: Optional[str] = None
    locale: Optional[str] = None
    timezone: Optional[str] = None
    user_data_dir: Optional[Union[str, os.PathLike]] = None
    platform: Optional[str] = None
    browser_version: Optional[Union[str, int]] = None
    screen: Optional[Tuple[int, int]] = None  # (width, height)
    page_load_strategy: Optional[str] = None
    accept_insecure_certs: Optional[bool] = None


class _DriverClient:
    """Minimal JSON-over-HTTP client for the driver endpoints."""

    def __init__(self, base_url: str, timeout: float = 60.0,
                 auth_token: str | None = None):
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self.auth_token = auth_token

    def command(self, method: str, path: str,
                payload: Mapping[str, Any] | None = None) -> Any:
        url = self.base_url + path
        data = None
        headers = {"Accept": "application/json"}
        if self.auth_token:
            # Round 5f I2: everything except GET /status requires it.
            headers["Authorization"] = f"Bearer {self.auth_token}"
            headers["X-Rapidon-Token"] = self.auth_token
        if payload is not None:
            data = _json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(url, data=data, headers=headers,
                                     method=method)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                body = resp.read()
                status = resp.status
        except urllib.error.HTTPError as exc:
            try:
                body = exc.read()
            except (OSError, http.client.HTTPException):
                body = b""
            status = exc.code
        except TimeoutError as exc:
            raise RapidonTimeoutError(
                f"driver command timed out: {method} {path}") from exc
        except urllib.error.URLError as exc:
            if isinstance(exc.reason, TimeoutError):
                raise RapidonTimeoutError(
                    f"driver command timed out: {method} {path}") from exc
            raise RapidonConnectionError(
                f"cannot reach rapidon-driver at {self.base_url} "
                f"({method} {path}): {exc.reason}") from exc
        except (OSError, http.client.HTTPException) as exc:
            # Connection reset / incomplete read while the driver was
            # answering (e.g. it died mid-command): a typed SDK error,
            # never a raw socket exception leaking to the caller.
            raise RapidonConnectionError(
                f"connection to rapidon-driver at {self.base_url} "
                f"broke during {method} {path}: {exc}") from exc
        try:
            parsed = _json.loads(body) if body else {}
        except ValueError:
            raise RapidonConnectionError(
                f"rapidon-driver returned non-JSON for {method} {path} "
                f"(HTTP {status}): {body[:200]!r}") from None
        value = parsed.get("value", parsed) if isinstance(parsed, dict) else parsed
        if status >= 400 or (isinstance(value, dict) and "error" in value):
            if isinstance(value, dict):
                raise webdriver_error(str(value.get("error", "unknown error")),
                                      str(value.get("message", "")), status)
            raise webdriver_error("unknown error", str(value), status)
        return value


def _element_id_of(item: Any) -> str:
    if isinstance(item, dict):
        for key in (ELEMENT_KEY, _LEGACY_ELEMENT_KEY):
            if key in item:
                return str(item[key])
    raise RapidonConnectionError(
        f"driver returned a malformed element reference: {item!r}")


class Element:
    """A reference to a DOM element in the driver's session."""

    def __init__(self, page: "Page", element_id: str):
        self._page = page
        self.id = element_id

    def _cmd(self, method: str, suffix: str,
              payload: Mapping[str, Any] | None = None) -> Any:
        browser = self._page._browser
        browser._check_usable()
        return browser._client.command(
            method,
            f"/session/{browser.session_id}/element/{self.id}{suffix}",
            payload)

    # interaction ---------------------------------------------------------
    def click(self) -> None:
        self._cmd("POST", "/click", {})

    def send_keys(self, *values: Any) -> None:
        self._cmd("POST", "/value",
                  {"text": "".join(str(v) for v in values)})

    def clear(self) -> None:
        self._cmd("POST", "/clear", {})

    def upload_file(self, path: str | os.PathLike) -> None:
        """Upload a local file through a file input (W3C send-keys path).

        The path must exist locally; it is sent absolute via the
        standard ``POST element/{id}/value`` endpoint. Drivers/engines
        without upload support answer ``unsupported operation``, which
        surfaces as :class:`UnsupportedOperationException`.
        """
        resolved = Path(path).expanduser().resolve()
        if not resolved.is_file():
            raise FileNotFoundError(f"upload file not found: {resolved}")
        self.send_keys(str(resolved))

    # state ---------------------------------------------------------------
    @property
    def text(self) -> str:
        return str(self._cmd("GET", "/text") or "")

    def get_attribute(self, name: str) -> str | None:
        value = self._cmd("GET", f"/attribute/{urllib.parse.quote(name)}")
        return None if value is None else str(value)

    def get_property(self, name: str) -> Any:
        return self._cmd("GET", f"/property/{urllib.parse.quote(name)}")

    @property
    def tag_name(self) -> str:
        # Standard endpoint first; fall back to the tagName property on
        # drivers that only implement the property route.
        try:
            return str(self._cmd("GET", "/name") or "").lower()
        except Exception:
            return str(self.get_property("tagName") or "").lower()

    def is_displayed(self) -> bool:
        return bool(self._cmd("GET", "/displayed"))

    def is_enabled(self) -> bool:
        return bool(self._cmd("GET", "/enabled"))

    def is_selected(self) -> bool:
        return bool(self._cmd("GET", "/selected"))

    @property
    def rect(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/rect") or {})

    @property
    def location(self) -> dict[str, Any]:
        rect = self.rect
        return {"x": rect.get("x"), "y": rect.get("y")}

    @property
    def size(self) -> dict[str, Any]:
        rect = self.rect
        return {"width": rect.get("width"), "height": rect.get("height")}

    def css_value(self, property_name: str) -> str:
        return str(self._cmd(
            "GET", f"/css/{urllib.parse.quote(property_name)}") or "")

    # Selenium-shaped aliases / helpers (same real endpoints)
    def value_of_css_property(self, property_name: str) -> str:
        return self.css_value(property_name)

    def get_dom_attribute(self, name: str) -> str | None:
        return self.get_attribute(name)

    def submit(self) -> None:
        """Submit the form this element belongs to (real JS submit).

        There is no W3C submit endpoint; Selenium implements this by
        submitting the enclosing form, which is what the script does.
        Raises JavaScriptException when the element is in no form.
        """
        self._page.execute_script(
            "var f = arguments[0].form || arguments[0].closest('form');"
            "if (!f) { throw new Error('element is not in a form'); }"
            "if (f.requestSubmit) { f.requestSubmit(); } else { f.submit(); }",
            self)

    def scroll_into_view(self) -> None:
        self._page.execute_script(
            "arguments[0].scrollIntoView({block: 'center'});", self)

    @property
    def shadow_root(self) -> "ShadowRoot":
        """The element's open shadow root (``GET element/{id}/shadow``).

        Closed or absent roots raise ``NoSuchShadowRootException``
        (a WebDriverException with error ``no such shadow root``),
        exactly as a real browser behaves.
        """
        result = self._cmd("GET", "/shadow")
        if isinstance(result, dict) and SHADOW_KEY in result:
            return ShadowRoot(self._page, str(result[SHADOW_KEY]))
        raise RapidonConnectionError(
            f"driver returned a malformed shadow-root reference: {result!r}")

    def screenshot(self, path: str | os.PathLike | None = None) -> bytes:
        """Element screenshot PNG bytes (standard W3C endpoint).

        Raises :class:`UnsupportedOperationException` on drivers that
        do not implement element screenshots.
        """
        encoded = self._cmd("GET", "/screenshot")
        png = base64.b64decode(str(encoded))
        if path is not None:
            Path(path).write_bytes(png)
        return png

    @property
    def aria_label(self) -> str | None:
        """Computed accessible name (GET element/{id}/computedlabel)."""
        result = self._cmd("GET", "/computedlabel")
        return None if result is None else str(result)

    @property
    def aria_role(self) -> str | None:
        """Computed ARIA role (GET element/{id}/computedrole)."""
        result = self._cmd("GET", "/computedrole")
        return None if result is None else str(result)

    # scoped search ---------------------------------------------------------
    def find_element(self, by: str, value: str) -> "Element":
        """Find a descendant of this element (scoped W3C search)."""
        result = self._cmd("POST", "/element",
                           {"using": by, "value": value})
        return Element(self._page, _element_id_of(result))

    def find_elements(self, by: str, value: str) -> list["Element"]:
        result = self._cmd("POST", "/elements",
                           {"using": by, "value": value})
        return [Element(self._page, _element_id_of(item))
                for item in result or []]

    def __eq__(self, other: Any) -> bool:
        return isinstance(other, Element) and other.id == self.id

    def __hash__(self) -> int:
        return hash(self.id)

    def __repr__(self) -> str:  # pragma: no cover - cosmetic
        return f"<Element {self.id}>"


def _filter_capture(entries: list[Any], *,
                    domain: str | None = None,
                    method: str | None = None,
                    status: int | Iterable[int] | None = None,
                    resource_type: str | None = None,
                    url_contains: str | None = None,
                    status_by_id: Mapping[Any, Any] | None = None,
                    ) -> list[Any]:
    """Filter captured request/response dicts client-side.

    ``domain`` matches the host exactly or as a parent domain
    (``example.com`` matches ``api.example.com``). ``status`` uses the
    entry's own ``status`` when present, else ``status_by_id`` (the
    request/response join by capture id). ``resource_type`` matches the
    entry's ``resourceType`` field; note the current engine only exposes
    it on still-pending requests, so completed entries do not match a
    resource-type filter — that is the real contract, not a guess.
    """
    statuses: set[int] | None = None
    if status is not None:
        statuses = {status} if isinstance(status, int) else set(status)
    out: list[Any] = []
    for entry in entries:
        url = str(entry.get("url") or entry.get("requestUrl") or "")
        if domain is not None:
            host = (urllib.parse.urlparse(url).hostname or "").lower()
            wanted = domain.lower().lstrip(".")
            if host != wanted and not host.endswith("." + wanted):
                continue
        if method is not None and \
                str(entry.get("method") or "").upper() != method.upper():
            continue
        if statuses is not None:
            entry_status = entry.get("status")
            if entry_status is None and status_by_id is not None:
                entry_status = status_by_id.get(entry.get("id"))
            if entry_status not in statuses:
                continue
        if resource_type is not None and \
                str(entry.get("resourceType") or "").lower() != \
                resource_type.lower():
            continue
        if url_contains is not None and url_contains not in url:
            continue
        out.append(entry)
    return out


class ShadowRoot:
    """An open shadow root; search inside it via the shadow endpoints."""

    def __init__(self, page: "Page", shadow_id: str):
        self._page = page
        self.id = shadow_id

    def find_element(self, by: str, value: str) -> Element:
        result = self._page._cmd(
            "POST", f"/shadow/{self.id}/element",
            {"using": by, "value": value})
        return Element(self._page, _element_id_of(result))

    def find_elements(self, by: str, value: str) -> list[Element]:
        result = self._page._cmd(
            "POST", f"/shadow/{self.id}/elements",
            {"using": by, "value": value})
        return [Element(self._page, _element_id_of(item))
                for item in result or []]

    def __repr__(self) -> str:  # pragma: no cover - cosmetic
        return f"<ShadowRoot {self.id}>"


class Alert:
    """The currently open dialog (Selenium-shaped).

    Backed by the standard alert endpoints. Honest limit (driver):
    dialogs do not freeze page JS; confirm/prompt return immediately
    per ``unhandledPromptBehavior``.
    """

    def __init__(self, page: "Page"):
        self._page = page

    @property
    def text(self) -> str:
        return self._page.alert_text

    def accept(self) -> None:
        self._page.accept_alert()

    def dismiss(self) -> None:
        self._page.dismiss_alert()

    def send_keys(self, text: str) -> None:
        self._page.send_alert_text(text)


class _SwitchTo:
    """Selenium-shaped ``driver.switch_to`` helper (real endpoints)."""

    def __init__(self, page: "Page"):
        self._page = page

    def frame(self, frame: Any) -> None:
        self._page.switch_to_frame(frame)

    def parent_frame(self) -> None:
        self._page.switch_to_parent_frame()

    def default_content(self) -> None:
        self._page.switch_to_default_content()

    def window(self, handle: str) -> None:
        self._page.switch_to_window(handle)

    def new_window(self, window_type: str = "tab") -> dict[str, Any]:
        return self._page.new_window(window_type)

    @property
    def alert(self) -> Alert:
        # Accessing .alert in Selenium waits/validates presence via
        # the text endpoint; do the same so absence raises
        # NoSuchAlertException here, not later.
        _ = self._page.alert_text
        return Alert(self._page)

    @property
    def active_element(self) -> Element:
        return self._page.active_element


class Select:
    """Selenium-shaped ``<select>`` helper over real element commands.

    Options are found with scoped search; selection sets the real
    DOM selectedness and fires input/change on the <select>
    (<option> is not displayed, so click rightly refuses it). Deselect methods
    raise ``UnsupportedOperationException``-style errors via the
    driver only for multi-selects; on a single-select they raise
    ``ValueError`` client-side, as Selenium does.
    """

    def __init__(self, element: Element):
        tag = element.tag_name
        if tag != "select":
            raise ValueError(
                f"Select only works on <select> elements, got <{tag}>")
        self._element = element

    @property
    def is_multiple(self) -> bool:
        return self._element.get_attribute("multiple") is not None

    @property
    def options(self) -> list[Element]:
        return self._element.find_elements(By.TAG_NAME, "option")

    @property
    def all_selected_options(self) -> list[Element]:
        return [o for o in self.options if o.is_selected()]

    @property
    def first_selected_option(self) -> Element:
        selected = self.all_selected_options
        if not selected:
            from .exceptions import NoSuchElementException
            raise NoSuchElementException(
                "no such element", "no option is selected")
        return selected[0]

    def _set_selected(self, option: Element, select: bool) -> None:
        if select and option.is_selected() and self.is_multiple:
            return
        if not select and not option.is_selected():
            return
        # <option> elements are not displayed, so the driver's click
        # rightly refuses them (element not interactable). Set the
        # real DOM selectedness and fire the same input/change events
        # a user selection fires on the <select>.
        # Single-select goes through select.value: measured on this
        # engine, option.selected = true does not clear the sibling
        # option's selectedness, while select.value does.
        self._element._page.execute_script(
            "var opt = arguments[0]; var sel = opt.closest('select');"
            "if (arguments[1] && !sel.multiple) { sel.value = opt.value; }"
            "else { opt.selected = arguments[1]; }"
            "sel.dispatchEvent(new Event('input', {bubbles: true}));"
            "sel.dispatchEvent(new Event('change', {bubbles: true}));",
            option, select)

    def select_by_value(self, value: str) -> None:
        matched = False
        for option in self.options:
            if option.get_attribute("value") == value:
                self._set_selected(option, True)
                matched = True
                if not self.is_multiple:
                    return
        if not matched:
            from .exceptions import NoSuchElementException
            raise NoSuchElementException(
                "no such element", f"no option with value {value!r}")

    def select_by_visible_text(self, text: str) -> None:
        matched = False
        for option in self.options:
            if option.text.strip() == text.strip():
                self._set_selected(option, True)
                matched = True
                if not self.is_multiple:
                    return
        if not matched:
            from .exceptions import NoSuchElementException
            raise NoSuchElementException(
                "no such element", f"no option with text {text!r}")

    def select_by_index(self, index: int) -> None:
        options = self.options
        if not 0 <= index < len(options):
            from .exceptions import NoSuchElementException
            raise NoSuchElementException(
                "no such element",
                f"option index {index} out of range ({len(options)} options)")
        self._set_selected(options[index], True)

    def _require_multiple(self) -> None:
        if not self.is_multiple:
            raise ValueError(
                "deselect is only valid on a multi-select element")

    def deselect_all(self) -> None:
        self._require_multiple()
        for option in self.all_selected_options:
            self._set_selected(option, False)

    def deselect_by_value(self, value: str) -> None:
        self._require_multiple()
        for option in self.options:
            if option.get_attribute("value") == value:
                self._set_selected(option, False)

    def deselect_by_index(self, index: int) -> None:
        self._require_multiple()
        self._set_selected(self.options[index], False)


class Page:
    """One browsing context.

    Until rapidon-driver grows multi-window support, pages from the same
    :class:`Browser` share the driver's single session (documented, not
    hidden): ``new_page()`` gives a fresh handle, not an isolated tab.
    Consequently :meth:`close` (``DELETE /window``) ends the session on
    a single-window driver; the owning ``Browser`` is then marked
    closed. On a multi-window driver it closes only the current window.
    """

    def __init__(self, browser: "Browser"):
        self._browser = browser
        self._closed = False

    def _cmd(self, method: str, suffix: str,
              payload: Mapping[str, Any] | None = None) -> Any:
        self._browser._check_usable()
        return self._browser._client.command(
            method, f"/session/{self._browser.session_id}{suffix}", payload)

    # navigation / state --------------------------------------------------
    def _capture_snapshot(self) -> tuple[set[Any], set[Any]] | None:
        """Capture ids present now, or None when capture is unavailable."""
        try:
            requests, responses = self._exchanges()
            return ({r.id for r in requests if r.id is not None},
                    {r.id for r in responses if r.id is not None})
        except Exception:
            return None

    def _navigation_result(
            self, requested_url: str,
            before: tuple[set[Any], set[Any]] | None,
            started: float) -> NavigationResult:
        """Build the real navigation result from post-navigation state.

        Final URL/title are read back from the driver; status/response/
        redirect chain come from capture entries recorded during this
        navigation (ids not present in the pre-navigation snapshot).
        The main response is the newest captured response whose URL
        matches the final URL (fragment-insensitive); redirect hops
        are the other new responses, in capture order. When capture
        is unavailable the status stays None — never invented.
        """
        final_url = self.url
        try:
            title = self.title
        except Exception:
            title = ""
        response: CapturedResponse | None = None
        chain: list[CapturedResponse] = []
        if before is not None:
            try:
                new_responses = [r for r in self.responses
                                 if r.id not in before[1]]
            except Exception:
                new_responses = []
            def _bare(u: str) -> str:
                return u.split("#", 1)[0]
            main = [r for r in new_responses
                    if _bare(r.url) == _bare(final_url)]
            if main:
                response = main[-1]
            elif new_responses:
                response = new_responses[-1]
            chain = [r for r in new_responses if r is not response]
        return NavigationResult(
            requested_url=requested_url, url=final_url, title=title,
            response=response,
            request=response.request if response else None,
            redirect_chain=chain,
            elapsed=time.monotonic() - started)

    def goto(self, url: str) -> NavigationResult:
        """Navigate and return the real :class:`NavigationResult`.

        ``result.status_code`` / ``result.response`` / ``result.text``
        come from capture recorded during this navigation;
        ``result.url``/``result.title`` are read back from the driver.
        """
        before = self._capture_snapshot()
        started = time.monotonic()
        self._cmd("POST", "/url", {"url": url})
        return self._navigation_result(url, before, started)

    get = goto  # Selenium-shaped alias

    @property
    def url(self) -> str:
        return str(self._cmd("GET", "/url") or "")

    current_url = url

    @property
    def title(self) -> str:
        return str(self._cmd("GET", "/title") or "")

    @property
    def source(self) -> str:
        return str(self._cmd("GET", "/source") or "")

    page_source = source

    @property
    def text(self) -> str:
        """Visible body text (``document.body.innerText`` via the driver)."""
        result = self.execute_script(
            "return document.body ? document.body.innerText : '';")
        return str(result or "")

    def back(self) -> NavigationResult:
        before = self._capture_snapshot()
        started = time.monotonic()
        current = self.url
        self._cmd("POST", "/back", {})
        return self._navigation_result(current, before, started)

    def forward(self) -> NavigationResult:
        before = self._capture_snapshot()
        started = time.monotonic()
        current = self.url
        self._cmd("POST", "/forward", {})
        return self._navigation_result(current, before, started)

    def refresh(self) -> NavigationResult:
        before = self._capture_snapshot()
        started = time.monotonic()
        current = self.url
        self._cmd("POST", "/refresh", {})
        return self._navigation_result(current, before, started)

    # windows ---------------------------------------------------------------
    @property
    def window_handle(self) -> str:
        return str(self._cmd("GET", "/window") or "")

    @property
    def window_handles(self) -> list[str]:
        return [str(h) for h in self._cmd("GET", "/window/handles") or []]

    def new_window(self, window_type: str = "tab") -> dict[str, Any]:
        """Open a new tab/window (``POST /window/new``).

        Single-window drivers answer ``unsupported operation``; that
        surfaces as :class:`UnsupportedOperationException`.
        """
        if window_type not in ("tab", "window"):
            raise ValueError("window_type must be 'tab' or 'window'")
        return dict(self._cmd("POST", "/window/new",
                              {"type": window_type}) or {})

    def switch_to_window(self, handle: str) -> None:
        self._cmd("POST", "/window", {"handle": handle})

    def close(self) -> list[str]:
        """Close the current window (``DELETE /window``), real cleanup.

        Returns the remaining window handles when the driver reports
        them. On a single-window driver this ends the session: the
        owning browser is marked closed and ``[]`` is returned.
        """
        if self._closed:
            return []
        self._closed = True
        try:
            remaining = self._cmd("DELETE", "/window")
        except (InvalidSessionIdException, DriverProcessExitedError,
                RapidonConnectionError):
            self._browser._closed = True
            self._browser._terminate_process()
            return []
        handles = [str(h) for h in remaining or []]
        if not handles:
            # Session ended with its last window.
            self._browser._closed = True
            if self._browser._process is not None:
                self._browser._terminate_process()
        return handles

    def get_window_rect(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/window/rect") or {})

    def set_window_rect(self, width: int, height: int,
                        x: int | None = None,
                        y: int | None = None) -> dict[str, Any]:
        payload: dict[str, Any] = {"width": width, "height": height}
        if x is not None:
            payload["x"] = x
        if y is not None:
            payload["y"] = y
        return dict(self._cmd("POST", "/window/rect", payload) or {})

    def maximize_window(self) -> dict[str, Any]:
        return dict(self._cmd("POST", "/window/maximize", {}) or {})

    def minimize_window(self) -> dict[str, Any]:
        return dict(self._cmd("POST", "/window/minimize", {}) or {})

    def fullscreen_window(self) -> dict[str, Any]:
        return dict(self._cmd("POST", "/window/fullscreen", {}) or {})

    # frames ----------------------------------------------------------------
    def switch_to_frame(self, frame: Union[None, int, str, Element]) -> None:
        """Switch to a frame: ``None`` = top level, int = index,
        str = name/id, ``Element`` = frame element reference.

        W3C WebDriver's Switch to Frame accepts only null, a
        number, or an element reference — a string id is invalid
        argument at the protocol layer. The name/id convenience
        is therefore resolved here, in the current browsing
        context (name match first, then id, like Selenium), and
        the element reference is sent. No match raises
        :class:`NoSuchFrameException`.
        """
        if isinstance(frame, str):
            element = self.execute_script(
                "var frames = document.querySelectorAll('iframe, frame');"
                "for (var i = 0; i < frames.length; i++)"
                "  if (frames[i].getAttribute('name') === arguments[0])"
                "    return frames[i];"
                "for (var j = 0; j < frames.length; j++)"
                "  if (frames[j].getAttribute('id') === arguments[0])"
                "    return frames[j];"
                "return null;",
                frame)
            if not isinstance(element, Element):
                raise NoSuchFrameException(
                    f"no frame with name or id {frame!r}")
            frame = element
        if isinstance(frame, Element):
            frame_id: Any = {ELEMENT_KEY: frame.id}
        else:
            frame_id = frame
        self._cmd("POST", "/frame", {"id": frame_id})

    def switch_to_parent_frame(self) -> None:
        self._cmd("POST", "/frame/parent", {})

    def switch_to_default_content(self) -> None:
        self.switch_to_frame(None)

    # alerts ------------------------------------------------------------------
    @property
    def alert_text(self) -> str:
        """Text of the open alert; ``NoSuchAlertException`` when none."""
        return str(self._cmd("GET", "/alert/text") or "")

    def accept_alert(self) -> None:
        self._cmd("POST", "/alert/accept", {})

    def dismiss_alert(self) -> None:
        self._cmd("POST", "/alert/dismiss", {})

    def send_alert_text(self, text: str) -> None:
        self._cmd("POST", "/alert/text", {"text": str(text)})

    # elements ------------------------------------------------------------
    def find_element(self, by: str, value: str) -> Element:
        result = self._cmd("POST", "/element", {"using": by, "value": value})
        return Element(self, _element_id_of(result))

    def find_elements(self, by: str, value: str) -> list[Element]:
        result = self._cmd("POST", "/elements", {"using": by, "value": value})
        return [Element(self, _element_id_of(item)) for item in result or []]

    @property
    def active_element(self) -> Element:
        result = self._cmd("GET", "/element/active")
        return Element(self, _element_id_of(result))

    # scripting -----------------------------------------------------------
    def _encode_arg(self, arg: Any) -> Any:
        if isinstance(arg, Element):
            return {ELEMENT_KEY: arg.id}
        if isinstance(arg, (list, tuple)):
            return [self._encode_arg(item) for item in arg]
        if isinstance(arg, dict):
            return {k: self._encode_arg(v) for k, v in arg.items()}
        return arg

    def _decode_result(self, value: Any) -> Any:
        if isinstance(value, dict):
            if ELEMENT_KEY in value or _LEGACY_ELEMENT_KEY in value:
                return Element(self, _element_id_of(value))
            return {k: self._decode_result(v) for k, v in value.items()}
        if isinstance(value, list):
            return [self._decode_result(item) for item in value]
        return value

    def execute_script(self, script: str, *args: Any) -> Any:
        """Run JS; ``Element`` args/results convert to/from references."""
        result = self._cmd("POST", "/execute/sync",
                           {"script": script,
                            "args": [self._encode_arg(a) for a in args]})
        return self._decode_result(result)

    def execute_async_script(self, script: str, *args: Any) -> Any:
        result = self._cmd("POST", "/execute/async",
                           {"script": script,
                            "args": [self._encode_arg(a) for a in args]})
        return self._decode_result(result)

    # actions ---------------------------------------------------------------
    def perform_actions(self, actions: Sequence[Mapping[str, Any]]) -> None:
        """Send a raw W3C Actions payload (``POST /actions``)."""
        self._cmd("POST", "/actions", {"actions": list(actions)})

    def release_actions(self) -> None:
        self._cmd("DELETE", "/actions")

    # screenshot / print / cookies / timeouts -------------------------------
    def screenshot(self, path: str | os.PathLike | None = None) -> bytes:
        """Return PNG bytes; also write them to ``path`` when given."""
        encoded = self._cmd("GET", "/screenshot")
        png = base64.b64decode(str(encoded))
        if path is not None:
            Path(path).write_bytes(png)
        return png

    def print_page(self, path: str | os.PathLike | None = None,
                   **options: Any) -> bytes:
        """Print to PDF (``POST /print``); returns PDF bytes.

        Unsupported drivers raise :class:`UnsupportedOperationException`.
        """
        encoded = self._cmd("POST", "/print", dict(options))
        pdf = base64.b64decode(str(encoded))
        if path is not None:
            Path(path).write_bytes(pdf)
        return pdf

    def get_cookies(self) -> list[dict[str, Any]]:
        return list(self._cmd("GET", "/cookie") or [])

    def get_cookie(self, name: str) -> dict[str, Any]:
        return dict(self._cmd(
            "GET", f"/cookie/{urllib.parse.quote(name)}") or {})

    def add_cookie(self, cookie: Mapping[str, Any]) -> None:
        self._cmd("POST", "/cookie", {"cookie": dict(cookie)})

    def delete_cookie(self, name: str) -> None:
        self._cmd("DELETE", f"/cookie/{urllib.parse.quote(name)}")

    def delete_all_cookies(self) -> None:
        self._cmd("DELETE", "/cookie")

    def set_timeouts(self, *, implicit: int | None = None,
                     page_load: int | None = None,
                     script: int | None = None) -> None:
        payload = {k: v for k, v in (("implicit", implicit),
                                     ("pageLoad", page_load),
                                     ("script", script)) if v is not None}
        self._cmd("POST", "/timeouts", payload)

    def get_timeouts(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/timeouts") or {})

    def implicitly_wait(self, seconds: float) -> None:
        """Set the driver's implicit wait (element search polling)."""
        self.set_timeouts(implicit=int(seconds * 1000))

    # network capture -----------------------------------------------------
    def _capture(self, kind: str) -> list[dict[str, Any]]:
        """Captured traffic from the driver, or a loud error.

        Driver endpoint (RAPIDON extension, not base W3C):
        ``GET /session/{id}/rapidon/network/{requests|responses}`` ->
        ``{"value": [ {...}, ... ]}``, fed by in-engine request/response
        callbacks. If capture was disabled for the session this raises
        CaptureNotAvailableError; it never returns a fake list.
        """
        try:
            result = self._cmd("GET", f"/rapidon/network/{kind}")
        except Exception as exc:
            raise CaptureNotAvailableError(
                f"network capture unavailable: rapidon-driver did not "
                f"serve GET /session/<id>/rapidon/network/{kind} ({exc}). "
                f"Launch with capture_network=True and a driver build "
                f"that implements the capture endpoint.") from exc
        return list(result or [])

    def _exchanges(self) -> tuple[list[CapturedRequest],
                                   list[CapturedResponse]]:
        """Paired capture objects from both driver endpoints."""
        return pair_exchanges(self._capture("requests"),
                              self._capture("responses"))

    @property
    def requests(self) -> list[CapturedRequest]:
        """Captured requests as objects (dict-compatible, see
        :class:`~rapidon.capture.CapturedRequest`): ``.url``,
        ``.method``, ``.headers``, ``.body``, ``.response``."""
        return self._exchanges()[0]

    @property
    def responses(self) -> list[CapturedResponse]:
        """Captured responses as objects (dict-compatible):
        ``.status_code``, ``.headers``, ``.text``, ``.json()``,
        ``.body``, ``.request``."""
        return self._exchanges()[1]

    def get_requests(self, *, domain: str | None = None,
                     method: str | None = None,
                     status: int | Iterable[int] | None = None,
                     resource_type: str | None = None,
                     url_contains: str | None = None,
                     ) -> list[CapturedRequest]:
        """Captured requests, filtered client-side from the real capture.

        ``status`` joins requests to responses by capture ``id`` (the
        requests endpoint itself carries no status). ``resource_type``
        only matches entries exposing ``resourceType`` — currently
        still-pending requests; completed entries do not carry it.
        """
        entries, responses = self._exchanges()
        status_by_id = None
        if status is not None:
            status_by_id = {r.id: r.status_code for r in responses}
        return _filter_capture(
            entries, domain=domain, method=method, status=status,
            resource_type=resource_type, url_contains=url_contains,
            status_by_id=status_by_id)

    def get_responses(self, *, domain: str | None = None,
                      method: str | None = None,
                      status: int | Iterable[int] | None = None,
                      resource_type: str | None = None,
                      url_contains: str | None = None,
                      ) -> list[CapturedResponse]:
        """Captured responses, filtered client-side from the real capture."""
        return _filter_capture(
            self.responses, domain=domain, method=method, status=status,
            resource_type=resource_type, url_contains=url_contains)

    def websocket_events(self) -> list[WebSocketEvent]:
        """Captured WebSocket events from the session HAR.

        The driver exposes WebSocket capture through the HAR
        ``_webSocketMessages`` extension (engine-fed); each message
        becomes a :class:`~rapidon.capture.WebSocketEvent` carrying
        its connection ``url``. An empty list means the engine
        captured no WebSocket traffic in this session.
        """
        events: list[WebSocketEvent] = []
        for entry in (self.har().get("log") or {}).get("entries") or []:
            messages = entry.get("_webSocketMessages") or []
            url = (entry.get("request") or {}).get("url") or ""
            for message in messages:
                event = WebSocketEvent(message)
                if not event.url and url:
                    event["url"] = url
                events.append(event)
        return events

    def har(self) -> dict[str, Any]:
        """Captured traffic as a HAR 1.2 document (dict)."""
        try:
            result = self._cmd("GET", "/rapidon/network/har")
        except Exception as exc:
            raise CaptureNotAvailableError(
                f"network capture unavailable: rapidon-driver did not "
                f"serve GET /session/<id>/rapidon/network/har ({exc}). "
                f"Launch with capture_network=True.") from exc
        return dict(result or {})

    def har_filtered(self, *, domain: str | None = None,
                     method: str | None = None,
                     status: int | Iterable[int] | None = None,
                     url_contains: str | None = None,
                     ) -> dict[str, Any]:
        """HAR 1.2 document with ``log.entries`` filtered client-side.

        Filtering happens on the real HAR the driver produced; entry
        contents are untouched. (No resource-type filter: HAR entries
        from this driver do not carry one.)
        """
        document = self.har()
        log = dict(document.get("log") or {})
        entries = list(log.get("entries") or [])
        flat = [{"url": (e.get("request") or {}).get("url"),
                 "method": (e.get("request") or {}).get("method"),
                 "status": (e.get("response") or {}).get("status"),
                 "_entry": e} for e in entries]
        kept = _filter_capture(flat, domain=domain, method=method,
                               status=status, url_contains=url_contains)
        log["entries"] = [item["_entry"] for item in kept]
        document["log"] = log
        return document

    def clear_capture(self) -> None:
        self._cmd("DELETE", "/rapidon/network")

    @property
    def switch_to(self) -> _SwitchTo:
        """Selenium-shaped switch helper (frame/window/alert/...)."""
        return _SwitchTo(self)

    def export_har(self, path: str | os.PathLike | None = None, *,
                   domain: str | None = None,
                   method: str | None = None,
                   status: int | Iterable[int] | None = None,
                   resource_type: str | None = None,
                   url_contains: str | None = None,
                   only_errors: bool = False):
        """Captured traffic as a :class:`~rapidon.har.HarDocument`.

        Optionally filtered client-side (see ``HarDocument.filter``)
        and/or written to ``path``. The document comes from the real
        driver capture endpoint; nothing is synthesized.
        """
        from .har import HarDocument
        document = HarDocument(self.har())
        if any(v is not None for v in
               (domain, method, status, resource_type, url_contains)) \
                or only_errors:
            document = document.filter(
                domain=domain, method=method, status=status,
                resource_type=resource_type,
                url_contains=url_contains, only_errors=only_errors)
        if path is not None:
            document.save(path)
        return document

    def wait_for_request(self, **kwargs: Any) -> CapturedRequest:
        """Poll capture until a matching request appears (see retry)."""
        from .retry import wait_for_request
        return wait_for_request(self, **kwargs)

    def wait_for_response(self, **kwargs: Any) -> CapturedResponse:
        """Poll capture until a matching response appears (see retry)."""
        from .retry import wait_for_response
        return wait_for_response(self, **kwargs)

    # emulation / interception / storage / downloads (driver
    # extensions + W3C permissions; round 4/5 endpoints) -------------
    def emulation(self) -> dict[str, Any]:
        """Current emulation state (locale/timezone/geo/media/...)."""
        return dict(self._cmd("GET", "/rapidon/emulation") or {})

    def fingerprint(self) -> dict[str, Any]:
        """Fingerprint self-check (round 5f E10, local only).

        ``GET /session/{id}/rapidon/fingerprint``: JS identity
        (UA/platform/userAgentData/screen/timezone/...), the last
        captured request's wire headers, ``chromeMajor``,
        ``consistent`` and named ``mismatches``. No external service
        is contacted.
        """
        return dict(self._cmd("GET", "/rapidon/fingerprint") or {})

    def set_locale(self, locale: str | None) -> dict[str, Any]:
        return dict(self._cmd("POST", "/rapidon/locale",
                              {"locale": locale}) or {})

    def set_timezone(self, timezone: str | None) -> dict[str, Any]:
        return dict(self._cmd("POST", "/rapidon/timezone",
                              {"timezone": timezone}) or {})

    def get_geolocation(self) -> dict[str, Any] | None:
        result = self._cmd("GET", "/rapidon/geolocation")
        return dict(result) if isinstance(result, dict) else None

    def set_geolocation(self, latitude: float, longitude: float,
                        accuracy: float = 10.0,
                        altitude: float | None = None) -> dict[str, Any]:
        payload: dict[str, Any] = {"latitude": latitude,
                                   "longitude": longitude,
                                   "accuracy": accuracy}
        if altitude is not None:
            payload["altitude"] = altitude
        return dict(self._cmd("POST", "/rapidon/geolocation", payload) or {})

    def clear_geolocation(self) -> None:
        self._cmd("DELETE", "/rapidon/geolocation")

    def get_media(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/rapidon/media") or {})

    def set_media(self, *, color_scheme: str | None = None,
                  reduced_motion: str | None = None) -> dict[str, Any]:
        payload: dict[str, Any] = {}
        if color_scheme is not None:
            payload["colorScheme"] = color_scheme
        if reduced_motion is not None:
            payload["reducedMotion"] = reduced_motion
        return dict(self._cmd("POST", "/rapidon/media", payload) or {})

    def get_network_conditions(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/rapidon/network/conditions") or {})

    def set_network_conditions(self, *, offline: bool = False,
                               latency_ms: int = 0) -> dict[str, Any]:
        """Offline/latency emulation. Bandwidth throttling is not
        available in the engine and raises UnsupportedOperation."""
        return dict(self._cmd(
            "POST", "/rapidon/network/conditions",
            {"offline": offline, "latencyMs": latency_ms}) or {})

    def set_offline(self, offline: bool = True) -> dict[str, Any]:
        return self.set_network_conditions(offline=offline)

    def get_interception(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/rapidon/interception") or {})

    def set_interception(self, rules: Sequence[Mapping[str, Any]],
                         enabled: bool = True) -> dict[str, Any]:
        """Replace interception rules (block/mock/modifyHeaders/
        redirect/delay). Request bodies are not exposed by the
        engine (``requestBodyKnown: false`` in the result)."""
        return dict(self._cmd("POST", "/rapidon/interception", {
            "enabled": enabled,
            "rules": [dict(rule) for rule in rules]}) or {})

    def add_intercept_rule(self, rule: Mapping[str, Any]) -> str:
        result = self._cmd("POST", "/rapidon/interception/rules",
                           dict(rule))
        return str((result or {}).get("id") or "")

    def block_url(self, url_pattern: str) -> str:
        return self.add_intercept_rule(
            {"urlPattern": url_pattern, "action": "block"})

    def mock_url(self, url_pattern: str, *, status: int = 200,
                 body: str = "",
                 headers: Mapping[str, str] | None = None) -> str:
        return self.add_intercept_rule({
            "urlPattern": url_pattern, "action": "mock",
            "status": status, "body": body,
            "headers": dict(headers or {})})

    def delete_intercept_rule(self, rule_id: str) -> None:
        self._cmd("DELETE",
                  f"/rapidon/interception/rules/{urllib.parse.quote(rule_id)}")

    def clear_intercept_rules(self) -> None:
        self._cmd("DELETE", "/rapidon/interception/rules")

    def intercept_log(self) -> list[dict[str, Any]]:
        return list(self._cmd("GET", "/rapidon/interception/log") or [])

    def clear_intercept_log(self) -> None:
        self._cmd("DELETE", "/rapidon/interception/log")

    def get_permissions(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/rapidon/permissions") or {})

    def set_permission(self, name: str, state: str) -> None:
        """W3C Permissions endpoint (state: granted/denied/prompt)."""
        self._cmd("POST", "/permissions",
                  {"descriptor": {"name": name}, "state": state})

    def clear_permissions(self) -> None:
        self._cmd("DELETE", "/rapidon/permissions")

    def get_clipboard(self) -> str:
        result = self._cmd("GET", "/rapidon/clipboard") or {}
        return str(result.get("text") or "")

    def set_clipboard(self, text: str) -> None:
        self._cmd("POST", "/rapidon/clipboard", {"text": str(text)})

    def storage_all(self, kind: str = "local") -> dict[str, Any]:
        """All local/session storage entries for the current origin."""
        if kind not in ("local", "session"):
            raise ValueError("kind must be 'local' or 'session'")
        return dict(self._cmd("GET", f"/rapidon/storage/{kind}") or {})

    def storage_get(self, key: str, kind: str = "local") -> str | None:
        result = self._cmd(
            "GET", f"/rapidon/storage/{kind}/{urllib.parse.quote(key)}")
        return None if result is None else str(result)

    def storage_set(self, key: str, value: str,
                    kind: str = "local") -> None:
        self._cmd("POST", f"/rapidon/storage/{kind}",
                  {"key": key, "value": str(value)})

    def storage_remove(self, key: str, kind: str = "local") -> None:
        self._cmd(
            "DELETE", f"/rapidon/storage/{kind}/{urllib.parse.quote(key)}")

    def storage_clear(self, kind: str = "local") -> None:
        self._cmd("DELETE", f"/rapidon/storage/{kind}")

    def downloads(self) -> dict[str, Any]:
        return dict(self._cmd("GET", "/rapidon/downloads") or {})

    def clear_downloads(self) -> None:
        self._cmd("DELETE", "/rapidon/downloads")

    def wait_download(self, filename: str | None = None,
                      timeout_ms: int = 5000) -> dict[str, Any]:
        """Wait for a download to complete; returns its record.

        A download that already completed before the wait starts is
        returned from the real downloads list (the driver wait
        endpoint only observes new completions).
        """
        def _done() -> dict[str, Any] | None:
            for entry in self.downloads().get("downloads") or []:
                if entry.get("state") == "complete" and (
                        filename is None
                        or entry.get("filename") == filename):
                    return dict(entry)
            return None
        existing = _done()
        if existing is not None:
            return existing
        payload: dict[str, Any] = {"timeoutMs": timeout_ms}
        if filename is not None:
            payload["filename"] = filename
        try:
            result = dict(self._cmd("POST", "/rapidon/downloads/wait",
                                    payload) or {})
        except Exception:
            existing = _done()
            if existing is not None:
                return existing
            raise
        return result or (_done() or {})

    def download_content(self, filename: str) -> bytes:
        result = self._cmd("POST", "/rapidon/downloads/file",
                           {"name": filename}) or {}
        return base64.b64decode(str(result.get("contents") or ""))

    # logs / orientation / network connection / contexts -------------
    def get_log(self, log_type: str = "browser") -> list[dict[str, Any]]:
        """Browser console/error log entries (Selenium get_log).

        Capture starts when first requested (or on BiDi log
        subscription) and is reinstalled after later navigations;
        entries from before capture started are not available.
        """
        return list(self._cmd("POST", "/se/log",
                              {"type": log_type}) or [])

    def log_types(self) -> list[str]:
        return [str(t) for t in self._cmd("GET", "/se/log/types") or []]

    def get_orientation(self) -> str:
        return str(self._cmd("GET", "/orientation") or "")

    def set_orientation(self, orientation: str) -> str:
        return str(self._cmd("POST", "/orientation",
                             {"orientation": orientation}) or "")

    def get_network_connection(self) -> int:
        return int(self._cmd("GET", "/network_connection") or 0)

    def set_network_connection(self, connection_type: Any) -> int:
        return int(self._cmd(
            "POST", "/network_connection",
            {"parameters": {"type": connection_type}}) or 0)

    def contexts(self) -> list[str]:
        return [str(c) for c in self._cmd("GET", "/contexts") or []]

    def current_context(self) -> str:
        return str(self._cmd("GET", "/context") or "")

    def switch_to_context(self, name: str) -> None:
        self._cmd("POST", "/context", {"name": name})

    def fire_session_event(self, event_type: str,
                           payload: Mapping[str, Any] | None = None) -> None:
        self._cmd("POST", "/se/event", {
            "eventType": event_type, "payload": dict(payload or {})})

    # virtual authenticator (WebAuthn) --------------------------------
    def add_virtual_authenticator(
            self, *, protocol: str = "ctap2", transport: str = "internal",
            has_resident_key: bool = False,
            has_user_verification: bool = False,
            is_user_consenting: bool = True,
            is_user_verified: bool = False) -> str:
        """Register a virtual authenticator; returns its id.

        The driver injects a real WebAuthn polyfill (ES256,
        attestation "none") into navigated documents; see
        docs/round5-b.md for the declared limits.
        """
        result = self._cmd("POST", "/webauthn/authenticator", {
            "protocol": protocol,
            "transport": transport,
            "hasResidentKey": has_resident_key,
            "hasUserVerification": has_user_verification,
            "isUserConsenting": is_user_consenting,
            "isUserVerified": is_user_verified,
        })
        return str(result or "")

    def remove_virtual_authenticator(self, authenticator_id: str) -> None:
        self._cmd("DELETE",
                  f"/webauthn/authenticator/{urllib.parse.quote(authenticator_id)}")

    def virtual_authenticators(self) -> list[dict[str, Any]]:
        return list(self._cmd("GET", "/webauthn/authenticators") or [])

    def add_credential(self, authenticator_id: str,
                       credential: Mapping[str, Any]) -> None:
        self._cmd(
            "POST",
            f"/webauthn/authenticator/{urllib.parse.quote(authenticator_id)}"
            "/credential",
            dict(credential))

    def get_credentials(self, authenticator_id: str) -> list[dict[str, Any]]:
        return list(self._cmd(
            "GET",
            f"/webauthn/authenticator/{urllib.parse.quote(authenticator_id)}"
            "/credentials") or [])

    def remove_credential(self, authenticator_id: str,
                          credential_id: str) -> None:
        self._cmd(
            "DELETE",
            f"/webauthn/authenticator/{urllib.parse.quote(authenticator_id)}"
            f"/credentials/{urllib.parse.quote(credential_id, safe='')}")

    def remove_all_credentials(self, authenticator_id: str) -> None:
        self._cmd(
            "DELETE",
            f"/webauthn/authenticator/{urllib.parse.quote(authenticator_id)}"
            "/credentials")

    def set_user_verified(self, authenticator_id: str,
                          verified: bool = True) -> None:
        self._cmd(
            "POST",
            f"/webauthn/authenticator/{urllib.parse.quote(authenticator_id)}"
            "/uv",
            {"isUserVerified": verified})

    def __enter__(self) -> "Page":
        return self

    def __exit__(self, *exc: Any) -> None:
        # Real cleanup: DELETE /window. On a single-window driver this
        # ends the session (and marks the Browser closed) — documented
        # on the class; use Browser as the context manager when the
        # session must outlive the page block.
        self.close()
        return None


class ActionChains:
    """Builder for W3C Actions (pointer + key input sources).

    ``perform()`` sends the standard ``POST /actions`` payload. On a
    driver without Actions support this raises
    :class:`UnsupportedOperationException` — the sequence is never
    silently dropped or simulated.
    """

    def __init__(self, page: Any):
        # Accept a Page, a Browser, or a RapidonDriver (all expose
        # the session page); Selenium-shaped usage passes the driver.
        self._page = getattr(page, "page", page)
        self._pointer: list[dict[str, Any]] = []
        self._keys: list[dict[str, Any]] = []
        self._wheel: list[dict[str, Any]] = []
        # Insertion order across sources, so build() can align the
        # parallel W3C ticks with the order actions were chained in.
        self._order: list[tuple[str, bool]] = []

    def _add(self, source: str, action: dict[str, Any],
             pause: bool = False) -> None:
        {"pointer": self._pointer, "key": self._keys,
         "wheel": self._wheel}[source].append(action)
        self._order.append((source, pause))

    def move_to_element(self, element: Element) -> "ActionChains":
        self._add("pointer", {
            "type": "pointerMove", "duration": 0,
            "origin": {ELEMENT_KEY: element.id}, "x": 0, "y": 0})
        return self

    def move_by_offset(self, x: int, y: int) -> "ActionChains":
        self._add("pointer", {
            "type": "pointerMove", "duration": 0,
            "origin": "pointer", "x": x, "y": y})
        return self

    def click(self, element: Element | None = None) -> "ActionChains":
        if element is not None:
            self.move_to_element(element)
        self._add("pointer", {"type": "pointerDown", "button": 0})
        self._add("pointer", {"type": "pointerUp", "button": 0})
        return self

    def click_and_hold(self, element: Element | None = None) -> "ActionChains":
        if element is not None:
            self.move_to_element(element)
        self._add("pointer", {"type": "pointerDown", "button": 0})
        return self

    def release(self) -> "ActionChains":
        self._add("pointer", {"type": "pointerUp", "button": 0})
        return self

    def double_click(self, element: Element | None = None) -> "ActionChains":
        return self.click(element).click(element)

    def context_click(self, element: Element | None = None) -> "ActionChains":
        if element is not None:
            self.move_to_element(element)
        self._add("pointer", {"type": "pointerDown", "button": 2})
        self._add("pointer", {"type": "pointerUp", "button": 2})
        return self

    def drag_and_drop(self, source: Element,
                      target: Element) -> "ActionChains":
        return (self.move_to_element(source).click_and_hold()
                .move_to_element(target).release())

    def key_down(self, key: str) -> "ActionChains":
        self._add("key", {"type": "keyDown", "value": key})
        return self

    def key_up(self, key: str) -> "ActionChains":
        self._add("key", {"type": "keyUp", "value": key})
        return self

    def send_keys(self, text: str) -> "ActionChains":
        for char in str(text):
            self._add("key", {"type": "keyDown", "value": char})
            self._add("key", {"type": "keyUp", "value": char})
        return self

    def move_to_element_with_offset(self, element: Element,
                                    x: int, y: int) -> "ActionChains":
        self._add("pointer", {
            "type": "pointerMove", "duration": 0,
            "origin": {ELEMENT_KEY: element.id}, "x": x, "y": y})
        return self

    def drag_and_drop_by_offset(self, source: Element,
                                x: int, y: int) -> "ActionChains":
        return (self.move_to_element(source).click_and_hold()
                .move_by_offset(x, y).release())

    def send_keys_to_element(self, element: Element,
                             text: str) -> "ActionChains":
        self.click(element)
        return self.send_keys(text)

    def scroll_by_amount(self, delta_x: int,
                         delta_y: int) -> "ActionChains":
        """Wheel scroll by (delta_x, delta_y) at the viewport origin."""
        self._add("wheel", {
            "type": "scroll", "x": 0, "y": 0,
            "deltaX": int(delta_x), "deltaY": int(delta_y)})
        return self

    def scroll_to_element(self, element: Element) -> "ActionChains":
        rect = element.rect
        self._add("wheel", {
            "type": "scroll",
            "x": int(rect.get("x") or 0), "y": int(rect.get("y") or 0),
            "deltaX": 0, "deltaY": int(rect.get("height") or 0)})
        return self

    def pause(self, seconds: float) -> "ActionChains":
        duration = int(seconds * 1000)
        self._add("pointer", {"type": "pause", "duration": duration}, True)
        self._add("key", {"type": "pause", "duration": duration}, True)
        if self._wheel:
            self._add("wheel", {"type": "pause", "duration": duration}, True)
        return self

    def _aligned(self) -> dict[str, list[dict[str, Any]]]:
        """Per-source actions padded so parallel W3C ticks follow the
        order actions were chained in.

        Without padding every source starts at tick 0, so in
        ``click(el).send_keys("abc")`` the first keyDown lands before
        the click's pointerDown focuses the field and is lost. A
        single-source chain needs no padding and stays byte-identical.
        """
        lists = {"pointer": self._pointer, "key": self._keys,
                  "wheel": self._wheel}
        if sum(bool(actions) for actions in lists.values()) <= 1:
            return {name: list(actions) for name, actions in lists.items()}
        aligned: dict[str, list[dict[str, Any]]] = {
            name: [] for name in lists}
        index = {name: 0 for name in lists}
        last_tick = 0
        for name, is_pause in self._order:
            actions = aligned[name]
            if is_pause:
                # pause() already lands in every source; aligning it
                # would only pad the others with zero pauses.
                actions.append(lists[name][index[name]])
                index[name] += 1
                continue
            tick = max(len(actions), last_tick)
            while len(actions) < tick:
                actions.append({"type": "pause", "duration": 0})
            actions.append(lists[name][index[name]])
            index[name] += 1
            last_tick = tick
        return aligned

    def build(self) -> list[dict[str, Any]]:
        """The W3C actions payload (for inspection/testing)."""
        aligned = self._aligned()
        sources: list[dict[str, Any]] = []
        if aligned["pointer"]:
            sources.append({
                "type": "pointer", "id": "rapidon-pointer",
                "parameters": {"pointerType": "mouse"},
                "actions": aligned["pointer"]})
        if aligned["key"]:
            sources.append({
                "type": "key", "id": "rapidon-keys",
                "actions": aligned["key"]})
        if aligned["wheel"]:
            sources.append({
                "type": "wheel", "id": "rapidon-wheel",
                "actions": aligned["wheel"]})
        return sources

    def perform(self) -> None:
        self._page.perform_actions(self.build())
        self._pointer.clear()
        self._keys.clear()
        self._wheel.clear()
        self._order.clear()


class Browser:
    """A rapidon-driver session. Use as a context manager or call quit()."""

    def __init__(self, client: _DriverClient, session_id: str,
                 capabilities: Mapping[str, Any],
                 process: subprocess.Popen | None = None,
                 profile: Profile | None = None):
        self._client = client
        self.session_id = session_id
        self.capabilities = dict(capabilities)
        self.profile = profile or Profile()
        self._process = process
        self._page = Page(self)
        self._closed = False
        self._bidi_client = None
        self._cdp_client = None
        self._close_lock = threading.Lock()
        self._atexit_hook = None
        if process is not None:
            # No orphan driver if the interpreter exits without quit().
            self._atexit_hook = self._terminate_process
            atexit.register(self._atexit_hook)

    def new_page(self) -> Page:
        return Page(self)

    @property
    def closed(self) -> bool:
        return self._closed

    # Selenium-shaped surface on the default page -------------------------
    def get(self, url: str) -> NavigationResult:
        return self._page.goto(url)

    goto = get

    @property
    def title(self) -> str:
        return self._page.title

    @property
    def current_url(self) -> str:
        return self._page.url

    @property
    def page_source(self) -> str:
        return self._page.source

    def find_element(self, by: str, value: str) -> Element:
        return self._page.find_element(by, value)

    def find_elements(self, by: str, value: str) -> list[Element]:
        return self._page.find_elements(by, value)

    @property
    def requests(self) -> list[CapturedRequest]:
        """In-engine captured requests (same as ``page.requests``)."""
        return self._page.requests

    @property
    def responses(self) -> list[CapturedResponse]:
        """In-engine captured responses (same as ``page.responses``)."""
        return self._page.responses

    def execute_script(self, script: str, *args: Any) -> Any:
        return self._page.execute_script(script, *args)

    def execute_async_script(self, script: str, *args: Any) -> Any:
        return self._page.execute_async_script(script, *args)

    def get_cookies(self) -> list[dict[str, Any]]:
        return self._page.get_cookies()

    def add_cookie(self, cookie: Mapping[str, Any]) -> None:
        self._page.add_cookie(cookie)

    def delete_cookie(self, name: str) -> None:
        self._page.delete_cookie(name)

    def delete_all_cookies(self) -> None:
        self._page.delete_all_cookies()

    def set_timeouts(self, **kwargs: Any) -> None:
        self._page.set_timeouts(**kwargs)

    def implicitly_wait(self, seconds: float) -> None:
        self._page.implicitly_wait(seconds)

    @property
    def window_handle(self) -> str:
        return self._page.window_handle

    @property
    def window_handles(self) -> list[str]:
        return self._page.window_handles

    @property
    def page(self) -> Page:
        """The default page (same session)."""
        return self._page

    @property
    def name(self) -> str:
        return str(self.capabilities.get("browserName") or "rapidon")

    @property
    def current_window_handle(self) -> str:
        return self._page.window_handle

    @property
    def switch_to(self) -> _SwitchTo:
        return self._page.switch_to

    def get_cookie(self, name: str) -> dict[str, Any]:
        return self._page.get_cookie(name)

    def get_timeouts(self) -> dict[str, Any]:
        return self._page.get_timeouts()

    def set_page_load_timeout(self, seconds: float) -> None:
        self._page.set_timeouts(page_load=int(seconds * 1000))

    def set_script_timeout(self, seconds: float) -> None:
        self._page.set_timeouts(script=int(seconds * 1000))

    def screenshot(self, path: str | os.PathLike | None = None) -> bytes:
        return self._page.screenshot(path)

    get_screenshot_as_png = screenshot

    def print_page(self, path: str | os.PathLike | None = None,
                   **options: Any) -> bytes:
        return self._page.print_page(path, **options)

    def new_window(self, window_type: str = "tab") -> dict[str, Any]:
        return self._page.new_window(window_type)

    def switch_to_window(self, handle: str) -> None:
        self._page.switch_to_window(handle)

    def close_window(self) -> list[str]:
        return self._page.close()

    def get_window_rect(self) -> dict[str, Any]:
        return self._page.get_window_rect()

    def set_window_rect(self, width: int, height: int,
                        x: int | None = None,
                        y: int | None = None) -> dict[str, Any]:
        return self._page.set_window_rect(width, height, x, y)

    def maximize_window(self) -> dict[str, Any]:
        return self._page.maximize_window()

    def minimize_window(self) -> dict[str, Any]:
        return self._page.minimize_window()

    def fullscreen_window(self) -> dict[str, Any]:
        return self._page.fullscreen_window()

    def back(self) -> NavigationResult:
        return self._page.back()

    def forward(self) -> NavigationResult:
        return self._page.forward()

    def refresh(self) -> NavigationResult:
        return self._page.refresh()

    # round 4/5 surface on the default page -------------------------
    def emulation(self) -> dict[str, Any]:
        return self._page.emulation()

    def set_locale(self, locale: str | None) -> dict[str, Any]:
        return self._page.set_locale(locale)

    def set_timezone(self, timezone: str | None) -> dict[str, Any]:
        return self._page.set_timezone(timezone)

    def set_geolocation(self, latitude: float, longitude: float,
                        **kwargs: Any) -> dict[str, Any]:
        return self._page.set_geolocation(latitude, longitude, **kwargs)

    def clear_geolocation(self) -> None:
        self._page.clear_geolocation()

    def set_media(self, **kwargs: Any) -> dict[str, Any]:
        return self._page.set_media(**kwargs)

    def set_network_conditions(self, **kwargs: Any) -> dict[str, Any]:
        return self._page.set_network_conditions(**kwargs)

    def set_offline(self, offline: bool = True) -> dict[str, Any]:
        return self._page.set_offline(offline)

    def add_intercept_rule(self, rule: Mapping[str, Any]) -> str:
        return self._page.add_intercept_rule(rule)

    def block_url(self, url_pattern: str) -> str:
        return self._page.block_url(url_pattern)

    def mock_url(self, url_pattern: str, **kwargs: Any) -> str:
        return self._page.mock_url(url_pattern, **kwargs)

    def clear_intercept_rules(self) -> None:
        self._page.clear_intercept_rules()

    def intercept_log(self) -> list[dict[str, Any]]:
        return self._page.intercept_log()

    def set_permission(self, name: str, state: str) -> None:
        self._page.set_permission(name, state)

    def get_clipboard(self) -> str:
        return self._page.get_clipboard()

    def set_clipboard(self, text: str) -> None:
        self._page.set_clipboard(text)

    def downloads(self) -> dict[str, Any]:
        return self._page.downloads()

    def wait_download(self, filename: str | None = None,
                      timeout_ms: int = 5000) -> dict[str, Any]:
        return self._page.wait_download(filename, timeout_ms)

    def get_log(self, log_type: str = "browser") -> list[dict[str, Any]]:
        return self._page.get_log(log_type)

    @property
    def log_types(self) -> list[str]:
        return self._page.log_types()

    def add_virtual_authenticator(self, **kwargs: Any) -> str:
        return self._page.add_virtual_authenticator(**kwargs)

    def remove_virtual_authenticator(self, authenticator_id: str) -> None:
        self._page.remove_virtual_authenticator(authenticator_id)

    def get_credentials(self, authenticator_id: str) -> list[dict[str, Any]]:
        return self._page.get_credentials(authenticator_id)

    def fingerprint(self) -> dict[str, Any]:
        """Fingerprint self-check for this session (see Page)."""
        return self._page.fingerprint()

    # CDP (round 5f H1: same core/session as WebDriver) --------------
    @property
    def cdp_url(self) -> str | None:
        """The session's CDP WebSocket URL (``rapidon:cdpUrl`` cap).

        ``ws://host/session/{id}/cdp`` on current drivers; ``None``
        when the driver did not echo one (older build) — never
        guessed.
        """
        url = self.capabilities.get("rapidon:cdpUrl")
        return str(url) if url else None

    def cdp(self):
        """Connected :class:`~rapidon.cdp.CDPClient` for this session.

        CDP navigation/cookies are visible to WebDriver and vice
        versa (same page). Raises
        :class:`UnsupportedOperationException` when the driver
        returned no ``rapidon:cdpUrl`` capability.
        """
        if self._cdp_client is None:
            if not self.cdp_url:
                raise UnsupportedOperationException(
                    "unsupported operation",
                    "no rapidon:cdpUrl capability for this session; "
                    "this driver build has no CDP endpoint")
            from .cdp import CDPClient
            self._cdp_client = CDPClient.connect(
                self.cdp_url, auth_token=self._client.auth_token)
        return self._cdp_client

    # WebDriver BiDi ---------------------------------------------------
    @property
    def bidi_url(self) -> str | None:
        """The session's BiDi WebSocket URL, when requested at launch."""
        url = self.capabilities.get("webSocketUrl")
        return str(url) if url else None

    def bidi(self):
        """Connected :class:`~rapidon.bidi.BiDiClient` for this session.

        Requires ``launch(..., bidi=True)`` so the driver returns a
        ``webSocketUrl`` capability; raises
        :class:`UnsupportedOperationException` otherwise instead of
        guessing an endpoint.
        """
        if self._bidi_client is None:
            if not self.bidi_url:
                raise UnsupportedOperationException(
                    "unsupported operation",
                    "no webSocketUrl capability for this session; "
                    "launch with bidi=True to enable WebDriver BiDi")
            from .bidi import BiDiClient
            self._bidi_client = BiDiClient.connect(
                self.bidi_url, auth_token=self._client.auth_token)
        return self._bidi_client

    # lifecycle -----------------------------------------------------------
    def _check_usable(self) -> None:
        """Fail fast and clearly after quit() or driver-process death.

        Without this, API-after-quit surfaced as a raw connection
        error against a dead port, and a crashed driver looked like a
        network problem. The session cannot be resumed either way.
        """
        if self._closed:
            raise InvalidSessionIdException(
                "invalid session id",
                "this browser was already closed with quit()/close(); "
                "launch a new one")
        process = self._process
        if process is not None and process.poll() is not None:
            self._closed = True
            raise DriverProcessExitedError(
                f"rapidon-driver process exited (returncode "
                f"{process.returncode}); the session is gone and "
                f"cannot be resumed — launch a new browser. The "
                f"Python process itself is unaffected.",
                returncode=process.returncode)

    def _terminate_process(self) -> None:
        process, self._process = self._process, None
        if process is None:
            return
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                try:
                    process.wait(timeout=5)  # reap: no zombie
                except subprocess.TimeoutExpired:
                    pass

    def close(self) -> None:
        """Delete the session and terminate a driver we spawned.

        Idempotent and thread-safe: concurrent/repeated quit() calls
        clean up exactly once and never raise, even if the driver
        already died.
        """
        with self._close_lock:
            if self._atexit_hook is not None:
                atexit.unregister(self._atexit_hook)
                self._atexit_hook = None
            if self._closed:
                self._terminate_process()
                return
            self._closed = True
            for client in (self._bidi_client, self._cdp_client):
                if client is not None:
                    try:
                        client.close()
                    except Exception:
                        pass  # cleanup must not stop process cleanup
            self._bidi_client = None
            self._cdp_client = None
            try:
                self._client.command(
                    "DELETE", f"/session/{self.session_id}")
            except Exception:
                pass  # session may already be gone; cleanup still runs
            self._terminate_process()

    quit = close

    def __enter__(self) -> "Browser":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()


def _reap_process(process: subprocess.Popen | None) -> None:
    """Terminate a spawned driver and reap it (no zombie/orphan)."""
    if process is None or process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass


def _free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _find_driver_binary(driver_path: str | None) -> str | None:
    # Smart download: a legacy bundled render binary or a cached
    # downloaded/self-built one is the default driver for launch().
    # Explicit driver_path / $RAPIDON_DRIVER_PATH still win; legacy
    # PATH/checkout locations are tried before any download/build.
    if driver_path is None and not os.environ.get(
            "RAPIDON_DRIVER_PATH"):
        from . import _bootstrap

        plat = _bootstrap.requested_platform()
        bundled = _bootstrap.bundled_binary("render", plat)
        if bundled is not None:
            return str(bundled)
        cached = _bootstrap.usable_cached_binary("render", plat)
        if cached is not None:
            return str(cached)
    candidates: list[str | None] = [
        driver_path,
        os.environ.get("RAPIDON_DRIVER_PATH"),
        shutil.which("rapidon-driver"),
        "./rapidon-driver",
        "target/release-dist/rapidon-driver",
        "target/release/rapidon-driver",
        str(Path(__file__).resolve().parents[2]
            / "target" / "release-dist" / "rapidon-driver"),
        str(Path(__file__).resolve().parents[2]
            / "target" / "release" / "rapidon-driver"),
    ]
    for candidate in candidates:
        if candidate and Path(candidate).is_file() and \
                os.access(candidate, os.X_OK):
            return candidate
    if driver_path is None and not os.environ.get(
            "RAPIDON_DRIVER_PATH"):
        from . import _bootstrap

        # Nothing prebuilt anywhere: smart-download the render
        # driver from GitHub Releases (SHA-256 verified), falling
        # back to the embedded-source self-build (جاري التجميع).
        return _bootstrap.ensure_driver_binary("render")
    return None


def _wait_ready(base_url: str, process: subprocess.Popen,
                timeout: float = 15.0) -> None:
    """Poll the W3C ``GET /status`` endpoint until the driver answers."""
    deadline = time.monotonic() + timeout
    client = _DriverClient(base_url, timeout=2.0)
    last_error: Exception | None = None
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise DriverNotFoundError(
                f"rapidon-driver exited early with code "
                f"{process.returncode} before serving {base_url}")
        try:
            client.command("GET", "/status")
            return
        except Exception as exc:  # not up yet, or no /status: keep polling
            last_error = exc
            time.sleep(0.1)
    raise DriverNotFoundError(
        f"rapidon-driver did not answer GET /status at {base_url} within "
        f"{timeout}s (last error: {last_error})")


def _w3c_proxy(proxy: str) -> dict[str, Any]:
    parsed = urllib.parse.urlparse(proxy)
    scheme = parsed.scheme.lower()
    if scheme not in ("http", "https", "socks5", "socks5h",
                      "socks4", "socks4a"):
        raise DriverNotFoundError(
            f"unsupported proxy scheme in {proxy!r}; expected "
            f"http://, https://, socks5:// or socks5h://")
    host_port = parsed.netloc.rsplit("@", 1)[-1]
    w3c_proxy: dict[str, Any] = {"proxyType": "manual"}
    if scheme.startswith("socks"):
        w3c_proxy["socksProxy"] = host_port
        # W3C has no remote-DNS flag: socks5h/socks4a keep their
        # meaning in rapidon:options.proxy, which the driver
        # applies after this standard capability.
        w3c_proxy["socksVersion"] = 5 if scheme.startswith("socks5") else 4
    else:
        w3c_proxy["httpProxy"] = host_port
        w3c_proxy["sslProxy"] = host_port
    return w3c_proxy



def _validate_profile(merged: Profile) -> None:
    if merged.platform is not None and merged.platform not in PLATFORMS:
        raise ValueError(
            f"platform must be one of {PLATFORMS}, "
            f"got {merged.platform!r}")
    if merged.page_load_strategy is not None and \
            merged.page_load_strategy not in PAGE_LOAD_STRATEGIES:
        raise ValueError(
            f"page_load_strategy must be one of "
            f"{PAGE_LOAD_STRATEGIES}, got {merged.page_load_strategy!r}")
    for name, size in (("viewport", merged.viewport),
                       ("screen", merged.screen)):
        if size is not None and (len(size) != 2 or int(size[0]) <= 0
                                 or int(size[1]) <= 0):
            raise ValueError(
                f"{name} must be a (width, height) pair of positive "
                f"ints, got {size!r}")


def launch(driver_url: str | None = None, *, headless: bool = True,
           proxy: str | None = None, capture_network: bool = True,
           allow_private_network: bool = False,
           driver_path: str | None = None,
           timeout: float = 60.0,
           profile: Profile | None = None,
           user_agent: str | None = None,
           viewport: Tuple[int, int] | None = None,
           locale: str | None = None,
           timezone: str | None = None,
           user_data_dir: Union[str, os.PathLike, None] = None,
           platform: str | None = None,
           browser_version: Union[str, int, None] = None,
           screen: Tuple[int, int] | None = None,
           page_load_strategy: str | None = None,
           accept_insecure_certs: bool | None = None,
           auth_token: str | None = None,
           bidi: bool = False,
           extra_capabilities: Mapping[str, Any] | None = None,
           ) -> Browser:
    """Connect to (or launch) rapidon-driver and open a session.

    Resolution order: ``driver_url`` argument, ``$RAPIDON_DRIVER_URL``, then
    a local ``rapidon-driver`` binary (``driver_path``,
    ``$RAPIDON_DRIVER_PATH``, ``PATH``, ``./rapidon-driver``,
    ``target/release-dist/rapidon-driver``,
    ``target/release/rapidon-driver``) spawned as
    ``rapidon-driver --port <free-port>`` and polled on ``GET /status``.
    If none of that works, DriverNotFoundError explains what was tried.

    Per-session profile: pass a :class:`Profile` and/or the individual
    arguments (individual arguments win): ``proxy``, ``user_agent``,
    ``viewport``, ``locale``, ``timezone``, plus round 5f
    ``user_data_dir`` (persistent cookies/localStorage),
    ``platform``/``browser_version``/``screen`` (identity),
    ``page_load_strategy`` (``normal``/``eager``/``none`` — ``none``
    returns at the commit point) and ``accept_insecure_certs``.
    Verified fields raise :class:`UnsupportedOperationException` when
    the driver does not echo them in the returned capabilities.

    ``auth_token`` (or ``$RAPIDON_DRIVER_TOKEN``) is sent as
    ``Authorization: Bearer ...`` on every driver command and on the
    BiDi/CDP WebSocket handshakes; when this call spawns the driver
    it is also passed as ``--auth-token`` so the spawned driver
    actually requires it. ``extra_capabilities`` are merged into
    ``alwaysMatch`` verbatim (escape hatch).
    """
    def pick(value: Any, field: str) -> Any:
        if value is not None:
            return value
        return getattr(profile, field) if profile else None

    merged = Profile(
        user_agent=pick(user_agent, "user_agent"),
        viewport=pick(viewport, "viewport"),
        proxy=pick(proxy, "proxy"),
        locale=pick(locale, "locale"),
        timezone=pick(timezone, "timezone"),
        user_data_dir=pick(user_data_dir, "user_data_dir"),
        platform=pick(platform, "platform"),
        browser_version=pick(browser_version, "browser_version"),
        screen=pick(screen, "screen"),
        page_load_strategy=pick(page_load_strategy,
                                "page_load_strategy"),
        accept_insecure_certs=pick(accept_insecure_certs,
                                   "accept_insecure_certs"),
    )
    _validate_profile(merged)
    token = auth_token if auth_token is not None else \
        os.environ.get("RAPIDON_DRIVER_TOKEN") or None

    process: subprocess.Popen | None = None
    base_url = driver_url or os.environ.get("RAPIDON_DRIVER_URL")
    if not base_url:
        binary = _find_driver_binary(driver_path)
        if binary is None:
            raise DriverNotFoundError(
                "no rapidon-driver available: pass driver_url=..., set "
                "RAPIDON_DRIVER_URL, or build the driver so a "
                "rapidon-driver binary exists on PATH / "
                "target/release/rapidon-driver (or set RAPIDON_DRIVER_PATH).")
        port = _free_port()
        command = [binary, "--port", str(port)]
        if allow_private_network:
            command.append("--allow-private-network")
        if token:
            command += ["--auth-token", token]
        # NOTE: the proxy is per-session (capabilities), not a driver
        # flag, so concurrent sessions can use different proxies.
        process = subprocess.Popen(
            command,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        base_url = f"http://127.0.0.1:{port}"
        try:
            _wait_ready(base_url, process)
        except Exception:
            _reap_process(process)
            raise
    client = _DriverClient(base_url, timeout=timeout, auth_token=token)
    options: dict[str, Any] = {"headless": headless,
                               "captureNetwork": capture_network,
                               "allowPrivateNetwork": allow_private_network}
    if merged.proxy:
        options["proxy"] = merged.proxy
    if merged.user_agent:
        options["userAgent"] = merged.user_agent
    if merged.viewport:
        options["viewport"] = {"width": int(merged.viewport[0]),
                               "height": int(merged.viewport[1])}
    if merged.locale:
        options["locale"] = merged.locale
    if merged.timezone:
        options["timezone"] = merged.timezone
    if merged.user_data_dir is not None:
        options["userDataDir"] = str(merged.user_data_dir)
    if merged.platform:
        options["platform"] = merged.platform
    if merged.browser_version is not None:
        options["browserVersion"] = str(merged.browser_version)
    if merged.screen:
        options["screen"] = {"width": int(merged.screen[0]),
                             "height": int(merged.screen[1])}
    if merged.accept_insecure_certs is not None:
        options["acceptInsecureCerts"] = bool(
            merged.accept_insecure_certs)
    capabilities: dict[str, Any] = {
        "browserName": "rapidon",
        "rapidon:options": options,
    }
    if merged.browser_version is not None:
        # W3C capability form too (driver accepts both; the echoed
        # rapidon:options.browserVersion is the Chrome major, while
        # top-level caps browserVersion stays the driver version).
        capabilities["browserVersion"] = str(merged.browser_version)
    if merged.page_load_strategy:
        capabilities["pageLoadStrategy"] = merged.page_load_strategy
    if merged.accept_insecure_certs is not None:
        capabilities["acceptInsecureCerts"] = bool(
            merged.accept_insecure_certs)
    if bidi:
        capabilities["webSocketUrl"] = True
    if merged.proxy:
        # Standard W3C proxy capability as well as the vendor option, so a
        # driver honouring either one behaves the same. No silent direct
        # fallback: if the driver cannot use the proxy it must fail session
        # creation, not browse unproxied.
        try:
            capabilities["proxy"] = _w3c_proxy(merged.proxy)
        except Exception:
            if process is not None:
                _reap_process(process)
            raise
    if extra_capabilities:
        capabilities.update(dict(extra_capabilities))
    try:
        value = client.command(
            "POST", "/session",
            {"capabilities": {"alwaysMatch": capabilities}})
    except Exception:
        if process is not None:
            _reap_process(process)
        raise
    if not isinstance(value, dict) or "sessionId" not in value:
        if process is not None:
            _reap_process(process)
        raise DriverNotFoundError(
            f"rapidon-driver at {base_url} returned no sessionId: {value!r}")

    returned_caps = value.get("capabilities") or {}
    if bidi and not returned_caps.get("webSocketUrl"):
        try:
            client.command("DELETE", f"/session/{value['sessionId']}")
        except Exception:
            pass
        if process is not None:
            _reap_process(process)
        raise UnsupportedOperationException(
            "unsupported operation",
            "rapidon-driver did not return a webSocketUrl capability; "
            "this driver build has no WebDriver BiDi endpoint")
    # Honesty check: profile fields count as applied only if the
    # driver echoes them in the returned capabilities. Otherwise
    # delete the session and say so, instead of browsing with a
    # silently ignored profile.
    echoed = returned_caps.get("rapidon:options") or {}
    unapplied: list[str] = []
    for name, wanted in (("locale", merged.locale),
                         ("timezone", merged.timezone),
                         ("platform", merged.platform)):
        if wanted and echoed.get(name) != wanted:
            unapplied.append(name)
    if merged.browser_version is not None and \
            str(echoed.get("browserVersion")) != \
            str(merged.browser_version):
        unapplied.append("browser_version")
    if merged.user_data_dir is not None and \
            echoed.get("userDataDir") != str(merged.user_data_dir):
        unapplied.append("user_data_dir")
    if merged.screen:
        echoed_screen = echoed.get("screen") or {}
        if int(echoed_screen.get("width") or 0) != int(merged.screen[0]) \
                or int(echoed_screen.get("height") or 0) != \
                int(merged.screen[1]):
            unapplied.append("screen")
    if merged.page_load_strategy and \
            returned_caps.get("pageLoadStrategy") != \
            merged.page_load_strategy:
        unapplied.append("page_load_strategy")
    if merged.accept_insecure_certs is not None and \
            bool(returned_caps.get("acceptInsecureCerts")) != \
            bool(merged.accept_insecure_certs):
        unapplied.append("accept_insecure_certs")
    if unapplied:
        try:
            client.command("DELETE", f"/session/{value['sessionId']}")
        except Exception:
            pass
        if process is not None:
            _reap_process(process)
        raise UnsupportedOperationException(
            "unsupported operation",
            f"rapidon-driver does not apply profile "
            f"{' and '.join(unapplied)} (not echoed in session "
            f"capabilities); refusing to pretend it was applied")

    return Browser(client, str(value["sessionId"]), returned_caps,
                   process, profile=merged)
