"""Async API: ``AsyncBrowser`` / ``AsyncPage`` / ``AsyncElement``.

Real asyncio, no event-loop blocking: every driver command runs the
synchronous SDK call in a worker thread via ``asyncio.to_thread``, so
other tasks keep running while a navigation/script waits on the driver.
This is the same real rapidon-driver session underneath — no separate
fake transport.

    async with await rapidon.launch_async(allow_private_network=True) as browser:
        page = browser.new_page()
        await page.goto("http://127.0.0.1:8931/elements")
        box = await page.find_element(rapidon.By.ID, "text-input")
        await box.send_keys("hello")
        print(await page.title())
"""
from __future__ import annotations

import asyncio
import os
import time
from typing import Any, Callable, Mapping, Optional

from .browser import (ActionChains, Alert, Browser, Element, Page,
                      Profile, Select, ShadowRoot, launch)
from .capture import CapturedRequest, CapturedResponse, NavigationResult
from .exceptions import NoSuchElementException, WaitTimeoutException
from .http_client import Response as HttpResponse
from .http_client import Session as HttpSession

__all__ = ["AsyncBrowser", "AsyncPage", "AsyncElement", "launch_async",
           "AsyncActionChains", "AsyncAlert", "AsyncSelect",
           "AsyncShadowRoot", "AsyncSession", "aget", "apost"]


class AsyncElement:
    """Async wrapper around :class:`~rapidon.browser.Element`."""

    def __init__(self, element: Element):
        self._element = element

    @property
    def id(self) -> str:
        return self._element.id

    @property
    def sync(self) -> Element:
        """The underlying synchronous element (escape hatch)."""
        return self._element

    async def click(self) -> None:
        await asyncio.to_thread(self._element.click)

    async def send_keys(self, text: str) -> None:
        await asyncio.to_thread(self._element.send_keys, text)

    async def clear(self) -> None:
        await asyncio.to_thread(self._element.clear)

    async def upload_file(self, path: str | os.PathLike) -> None:
        await asyncio.to_thread(self._element.upload_file, path)

    async def text(self) -> str:
        return await asyncio.to_thread(lambda: self._element.text)

    async def get_attribute(self, name: str) -> str | None:
        return await asyncio.to_thread(self._element.get_attribute, name)

    async def get_property(self, name: str) -> Any:
        return await asyncio.to_thread(self._element.get_property, name)

    async def tag_name(self) -> str:
        return await asyncio.to_thread(lambda: self._element.tag_name)

    async def is_displayed(self) -> bool:
        return await asyncio.to_thread(self._element.is_displayed)

    async def is_enabled(self) -> bool:
        return await asyncio.to_thread(self._element.is_enabled)

    async def is_selected(self) -> bool:
        return await asyncio.to_thread(self._element.is_selected)

    async def rect(self) -> dict[str, Any]:
        return await asyncio.to_thread(lambda: self._element.rect)

    async def find_element(self, by: str, value: str) -> "AsyncElement":
        element = await asyncio.to_thread(
            self._element.find_element, by, value)
        return AsyncElement(element)

    async def find_elements(self, by: str,
                            value: str) -> list["AsyncElement"]:
        elements = await asyncio.to_thread(
            self._element.find_elements, by, value)
        return [AsyncElement(e) for e in elements]

    async def css_value(self, property_name: str) -> str:
        return await asyncio.to_thread(
            self._element.css_value, property_name)

    async def location(self) -> dict[str, Any]:
        return await asyncio.to_thread(lambda: self._element.location)

    async def size(self) -> dict[str, Any]:
        return await asyncio.to_thread(lambda: self._element.size)

    async def submit(self) -> None:
        await asyncio.to_thread(self._element.submit)

    async def scroll_into_view(self) -> None:
        await asyncio.to_thread(self._element.scroll_into_view)

    async def shadow_root(self) -> "AsyncShadowRoot":
        root = await asyncio.to_thread(lambda: self._element.shadow_root)
        return AsyncShadowRoot(root)

    async def screenshot(self, path=None) -> bytes:
        return await asyncio.to_thread(self._element.screenshot, path)

    async def aria_label(self) -> str | None:
        return await asyncio.to_thread(lambda: self._element.aria_label)

    async def aria_role(self) -> str | None:
        return await asyncio.to_thread(lambda: self._element.aria_role)

    async def value_of_css_property(self, property_name: str) -> str:
        return await self.css_value(property_name)

    async def get_dom_attribute(self, name: str) -> str | None:
        return await self.get_attribute(name)

    def __eq__(self, other: Any) -> bool:
        return isinstance(other, AsyncElement) and other.id == self.id

    def __hash__(self) -> int:
        return hash(self.id)

    def __repr__(self) -> str:  # pragma: no cover - cosmetic
        return f"<AsyncElement {self.id}>"


class AsyncPage:
    """Async wrapper around :class:`~rapidon.browser.Page`."""

    def __init__(self, page: Page):
        self._page = page

    @property
    def sync(self) -> Page:
        """The underlying synchronous page (escape hatch)."""
        return self._page

    async def goto(self, url: str) -> NavigationResult:
        return await asyncio.to_thread(self._page.goto, url)

    get = goto

    async def url(self) -> str:
        return await asyncio.to_thread(lambda: self._page.url)

    async def current_url(self) -> str:
        return await self.url()

    async def page_source(self) -> str:
        return await self.source()

    async def title(self) -> str:
        return await asyncio.to_thread(lambda: self._page.title)

    async def source(self) -> str:
        return await asyncio.to_thread(lambda: self._page.source)

    async def text(self) -> str:
        return await asyncio.to_thread(lambda: self._page.text)

    async def back(self) -> NavigationResult:
        return await asyncio.to_thread(self._page.back)

    async def forward(self) -> NavigationResult:
        return await asyncio.to_thread(self._page.forward)

    async def refresh(self) -> NavigationResult:
        return await asyncio.to_thread(self._page.refresh)

    async def find_element(self, by: str, value: str) -> AsyncElement:
        element = await asyncio.to_thread(
            self._page.find_element, by, value)
        return AsyncElement(element)

    async def find_elements(self, by: str,
                            value: str) -> list[AsyncElement]:
        elements = await asyncio.to_thread(
            self._page.find_elements, by, value)
        return [AsyncElement(e) for e in elements]

    async def execute_script(self, script: str, *args: Any) -> Any:
        # AsyncElement args unwrap to their sync element for conversion.
        unwrapped = [a.sync if isinstance(a, AsyncElement) else a
                     for a in args]
        result = await asyncio.to_thread(
            self._page.execute_script, script, *unwrapped)
        if isinstance(result, Element):
            return AsyncElement(result)
        return result

    async def execute_async_script(self, script: str, *args: Any) -> Any:
        unwrapped = [a.sync if isinstance(a, AsyncElement) else a
                     for a in args]
        result = await asyncio.to_thread(
            self._page.execute_async_script, script, *unwrapped)
        if isinstance(result, Element):
            return AsyncElement(result)
        return result

    async def screenshot(self,
                         path: str | os.PathLike | None = None) -> bytes:
        return await asyncio.to_thread(self._page.screenshot, path)

    async def get_cookies(self) -> list[dict[str, Any]]:
        return await asyncio.to_thread(self._page.get_cookies)

    async def add_cookie(self, cookie: Mapping[str, Any]) -> None:
        await asyncio.to_thread(self._page.add_cookie, cookie)

    async def delete_cookie(self, name: str) -> None:
        await asyncio.to_thread(self._page.delete_cookie, name)

    async def delete_all_cookies(self) -> None:
        await asyncio.to_thread(self._page.delete_all_cookies)

    async def set_timeouts(self, **kwargs: Any) -> None:
        await asyncio.to_thread(
            lambda: self._page.set_timeouts(**kwargs))

    async def requests(self) -> list[CapturedRequest]:
        return await asyncio.to_thread(lambda: self._page.requests)

    async def responses(self) -> list[CapturedResponse]:
        return await asyncio.to_thread(lambda: self._page.responses)

    async def get_requests(self, **filters: Any) -> list[CapturedRequest]:
        return await asyncio.to_thread(
            lambda: self._page.get_requests(**filters))

    async def get_responses(self, **filters: Any) -> list[CapturedResponse]:
        return await asyncio.to_thread(
            lambda: self._page.get_responses(**filters))

    async def har(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.har)

    async def clear_capture(self) -> None:
        await asyncio.to_thread(self._page.clear_capture)

    async def window_handle(self) -> str:
        return await asyncio.to_thread(lambda: self._page.window_handle)

    async def window_handles(self) -> list[str]:
        return await asyncio.to_thread(lambda: self._page.window_handles)

    async def new_window(self, window_type: str = "tab") -> dict[str, Any]:
        return await asyncio.to_thread(self._page.new_window, window_type)

    async def switch_to_window(self, handle: str) -> None:
        await asyncio.to_thread(self._page.switch_to_window, handle)

    async def get_window_rect(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_window_rect)

    async def set_window_rect(self, width: int, height: int,
                              x: int | None = None,
                              y: int | None = None) -> dict[str, Any]:
        return await asyncio.to_thread(
            lambda: self._page.set_window_rect(width, height, x, y))

    async def maximize_window(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.maximize_window)

    async def minimize_window(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.minimize_window)

    async def fullscreen_window(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.fullscreen_window)

    async def switch_to_frame(self, frame: Any) -> None:
        if isinstance(frame, AsyncElement):
            frame = frame.sync
        await asyncio.to_thread(self._page.switch_to_frame, frame)

    async def switch_to_parent_frame(self) -> None:
        await asyncio.to_thread(self._page.switch_to_parent_frame)

    async def switch_to_default_content(self) -> None:
        await asyncio.to_thread(self._page.switch_to_default_content)

    async def alert_text(self) -> str:
        return await asyncio.to_thread(lambda: self._page.alert_text)

    async def accept_alert(self) -> None:
        await asyncio.to_thread(self._page.accept_alert)

    async def dismiss_alert(self) -> None:
        await asyncio.to_thread(self._page.dismiss_alert)

    async def send_alert_text(self, text: str) -> None:
        await asyncio.to_thread(self._page.send_alert_text, text)

    async def active_element(self) -> AsyncElement:
        element = await asyncio.to_thread(lambda: self._page.active_element)
        return AsyncElement(element)

    async def perform_actions(self, actions) -> None:
        await asyncio.to_thread(self._page.perform_actions, actions)

    async def release_actions(self) -> None:
        await asyncio.to_thread(self._page.release_actions)

    async def print_page(self, path=None, **options: Any) -> bytes:
        return await asyncio.to_thread(
            lambda: self._page.print_page(path, **options))

    async def get_cookie(self, name: str) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_cookie, name)

    async def get_timeouts(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_timeouts)

    async def implicitly_wait(self, seconds: float) -> None:
        await asyncio.to_thread(self._page.implicitly_wait, seconds)

    async def har_filtered(self, **filters: Any) -> dict[str, Any]:
        return await asyncio.to_thread(
            lambda: self._page.har_filtered(**filters))

    async def export_har(self, path=None, **filters: Any):
        return await asyncio.to_thread(
            lambda: self._page.export_har(path, **filters))

    async def wait_for_request(self, **kwargs: Any) -> CapturedRequest:
        return await asyncio.to_thread(
            lambda: self._page.wait_for_request(**kwargs))

    async def wait_for_response(self, **kwargs: Any) -> CapturedResponse:
        return await asyncio.to_thread(
            lambda: self._page.wait_for_response(**kwargs))

    # emulation / interception / storage / downloads / logs / webauthn
    async def emulation(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.emulation)

    async def fingerprint(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.fingerprint)

    async def set_locale(self, locale: str | None) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.set_locale, locale)

    async def set_timezone(self, timezone: str | None) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.set_timezone, timezone)

    async def get_geolocation(self) -> dict[str, Any] | None:
        return await asyncio.to_thread(self._page.get_geolocation)

    async def set_geolocation(self, latitude: float, longitude: float,
                              **kwargs: Any) -> dict[str, Any]:
        return await asyncio.to_thread(
            lambda: self._page.set_geolocation(latitude, longitude, **kwargs))

    async def clear_geolocation(self) -> None:
        await asyncio.to_thread(self._page.clear_geolocation)

    async def get_media(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_media)

    async def set_media(self, **kwargs: Any) -> dict[str, Any]:
        return await asyncio.to_thread(lambda: self._page.set_media(**kwargs))

    async def get_network_conditions(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_network_conditions)

    async def set_network_conditions(self, **kwargs: Any) -> dict[str, Any]:
        return await asyncio.to_thread(
            lambda: self._page.set_network_conditions(**kwargs))

    async def set_offline(self, offline: bool = True) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.set_offline, offline)

    async def get_interception(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_interception)

    async def set_interception(self, rules, enabled: bool = True) -> dict[str, Any]:
        return await asyncio.to_thread(
            lambda: self._page.set_interception(rules, enabled))

    async def add_intercept_rule(self, rule) -> str:
        return await asyncio.to_thread(self._page.add_intercept_rule, rule)

    async def block_url(self, url_pattern: str) -> str:
        return await asyncio.to_thread(self._page.block_url, url_pattern)

    async def mock_url(self, url_pattern: str, **kwargs: Any) -> str:
        return await asyncio.to_thread(
            lambda: self._page.mock_url(url_pattern, **kwargs))

    async def delete_intercept_rule(self, rule_id: str) -> None:
        await asyncio.to_thread(self._page.delete_intercept_rule, rule_id)

    async def clear_intercept_rules(self) -> None:
        await asyncio.to_thread(self._page.clear_intercept_rules)

    async def intercept_log(self) -> list[dict[str, Any]]:
        return await asyncio.to_thread(self._page.intercept_log)

    async def clear_intercept_log(self) -> None:
        await asyncio.to_thread(self._page.clear_intercept_log)

    async def get_permissions(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.get_permissions)

    async def set_permission(self, name: str, state: str) -> None:
        await asyncio.to_thread(self._page.set_permission, name, state)

    async def clear_permissions(self) -> None:
        await asyncio.to_thread(self._page.clear_permissions)

    async def get_clipboard(self) -> str:
        return await asyncio.to_thread(self._page.get_clipboard)

    async def set_clipboard(self, text: str) -> None:
        await asyncio.to_thread(self._page.set_clipboard, text)

    async def storage_all(self, kind: str = "local") -> dict[str, Any]:
        return await asyncio.to_thread(self._page.storage_all, kind)

    async def storage_get(self, key: str, kind: str = "local") -> str | None:
        return await asyncio.to_thread(self._page.storage_get, key, kind)

    async def storage_set(self, key: str, value: str,
                          kind: str = "local") -> None:
        await asyncio.to_thread(self._page.storage_set, key, value, kind)

    async def storage_remove(self, key: str, kind: str = "local") -> None:
        await asyncio.to_thread(self._page.storage_remove, key, kind)

    async def storage_clear(self, kind: str = "local") -> None:
        await asyncio.to_thread(self._page.storage_clear, kind)

    async def downloads(self) -> dict[str, Any]:
        return await asyncio.to_thread(self._page.downloads)

    async def clear_downloads(self) -> None:
        await asyncio.to_thread(self._page.clear_downloads)

    async def wait_download(self, filename: str | None = None,
                            timeout_ms: int = 5000) -> dict[str, Any]:
        return await asyncio.to_thread(
            lambda: self._page.wait_download(filename, timeout_ms))

    async def download_content(self, filename: str) -> bytes:
        return await asyncio.to_thread(self._page.download_content, filename)

    async def get_log(self, log_type: str = "browser") -> list[dict[str, Any]]:
        return await asyncio.to_thread(self._page.get_log, log_type)

    async def log_types(self) -> list[str]:
        return await asyncio.to_thread(self._page.log_types)

    async def get_orientation(self) -> str:
        return await asyncio.to_thread(self._page.get_orientation)

    async def set_orientation(self, orientation: str) -> str:
        return await asyncio.to_thread(self._page.set_orientation, orientation)

    async def add_virtual_authenticator(self, **kwargs: Any) -> str:
        return await asyncio.to_thread(
            lambda: self._page.add_virtual_authenticator(**kwargs))

    async def remove_virtual_authenticator(self, authenticator_id: str) -> None:
        await asyncio.to_thread(
            self._page.remove_virtual_authenticator, authenticator_id)

    async def get_credentials(self, authenticator_id: str) -> list[dict[str, Any]]:
        return await asyncio.to_thread(
            self._page.get_credentials, authenticator_id)

    async def set_user_verified(self, authenticator_id: str,
                                verified: bool = True) -> None:
        await asyncio.to_thread(
            self._page.set_user_verified, authenticator_id, verified)


    # parity additions: network connection / contexts / webauthn /
    # websocket capture / switch / actions / select -------------------
    async def websocket_events(self):
        return await asyncio.to_thread(self._page.websocket_events)

    async def get_network_connection(self) -> int:
        return await asyncio.to_thread(self._page.get_network_connection)

    async def set_network_connection(self, connection_type: Any) -> int:
        return await asyncio.to_thread(
            self._page.set_network_connection, connection_type)

    async def contexts(self) -> list[str]:
        return await asyncio.to_thread(self._page.contexts)

    async def current_context(self) -> str:
        return await asyncio.to_thread(self._page.current_context)

    async def switch_to_context(self, name: str) -> None:
        await asyncio.to_thread(self._page.switch_to_context, name)

    async def fire_session_event(self, event_type: str,
                                 payload: Any = None) -> None:
        await asyncio.to_thread(
            self._page.fire_session_event, event_type, payload)

    async def virtual_authenticators(self) -> list[dict[str, Any]]:
        return await asyncio.to_thread(self._page.virtual_authenticators)

    async def add_credential(self, authenticator_id: str,
                             credential: Any) -> None:
        await asyncio.to_thread(
            self._page.add_credential, authenticator_id, credential)

    async def remove_credential(self, authenticator_id: str,
                                credential_id: str) -> None:
        await asyncio.to_thread(
            self._page.remove_credential, authenticator_id, credential_id)

    async def remove_all_credentials(self, authenticator_id: str) -> None:
        await asyncio.to_thread(
            self._page.remove_all_credentials, authenticator_id)

    @property
    def switch_to(self) -> "_AsyncSwitchTo":
        return _AsyncSwitchTo(self)

    def actions(self) -> "AsyncActionChains":
        """W3C Actions builder bound to this page."""
        return AsyncActionChains(self)

    async def select(self, element: AsyncElement) -> "AsyncSelect":
        return await AsyncSelect.create(element)

    async def alert(self) -> "AsyncAlert":
        await self.alert_text()  # raises when no alert is open
        return AsyncAlert(self)

    async def wait_until(self, condition: Callable[[Page], Any],
                         timeout: float = 10.0,
                         poll_frequency: float = 0.5,
                         message: str = "") -> Any:
        """Async explicit wait.

        ``condition`` is a sync expected-condition callable taking the
        underlying ``Page`` (e.g. from ``rapidon.expected_conditions``);
        each poll runs in a worker thread and the sleep between polls is
        ``asyncio.sleep``, so the event loop is never blocked. Returns
        the condition's truthy value (``Element`` results are wrapped
        as ``AsyncElement``); raises :class:`WaitTimeoutException`.
        """
        deadline = time.monotonic() + timeout
        last_error: BaseException | None = None
        while True:
            try:
                value = await asyncio.to_thread(condition, self._page)
                if value:
                    if isinstance(value, Element):
                        return AsyncElement(value)
                    if isinstance(value, list):
                        return [AsyncElement(v) if isinstance(v, Element)
                                else v for v in value]
                    return value
            except NoSuchElementException as exc:
                last_error = exc
            if time.monotonic() >= deadline:
                break
            await asyncio.sleep(min(
                poll_frequency, max(0.0, deadline - time.monotonic())))
        detail = message or getattr(condition, "__name__", repr(condition))
        raise WaitTimeoutException(
            f"timed out after {timeout:g}s waiting for {detail}"
            + (f" (last error: {last_error})" if last_error else ""),
            timeout=timeout, last_error=last_error)

    async def close(self) -> list[str]:
        return await asyncio.to_thread(self._page.close)

    async def __aenter__(self) -> "AsyncPage":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()
        return None


class AsyncBrowser:
    """Async wrapper around :class:`~rapidon.browser.Browser`."""

    def __init__(self, browser: Browser):
        self._browser = browser
        self._page = AsyncPage(browser._page)

    @property
    def sync(self) -> Browser:
        """The underlying synchronous browser (escape hatch)."""
        return self._browser

    @property
    def session_id(self) -> str:
        return self._browser.session_id

    @property
    def capabilities(self) -> dict[str, Any]:
        return self._browser.capabilities

    @property
    def profile(self) -> Profile:
        return self._browser.profile

    def new_page(self) -> AsyncPage:
        return AsyncPage(self._browser.new_page())

    async def goto(self, url: str) -> NavigationResult:
        return await self._page.goto(url)

    get = goto

    async def title(self) -> str:
        return await self._page.title()

    async def current_url(self) -> str:
        return await self._page.url()

    async def find_element(self, by: str, value: str) -> AsyncElement:
        return await self._page.find_element(by, value)

    async def find_elements(self, by: str,
                            value: str) -> list[AsyncElement]:
        return await self._page.find_elements(by, value)

    async def execute_script(self, script: str, *args: Any) -> Any:
        return await self._page.execute_script(script, *args)

    @property
    def bidi_url(self) -> str | None:
        return self._browser.bidi_url

    def bidi(self):
        """Connected BiDiClient (requires launch_async(bidi=True))."""
        return self._browser.bidi()

    @property
    def cdp_url(self) -> str | None:
        return self._browser.cdp_url

    def cdp(self):
        """Connected CDPClient for this session (same page)."""
        return self._browser.cdp()

    async def fingerprint(self) -> dict[str, Any]:
        return await self._page.fingerprint()

    async def execute_async_script(self, script: str, *args: Any) -> Any:
        return await self._page.execute_async_script(script, *args)

    async def get_cookies(self) -> list[dict[str, Any]]:
        return await self._page.get_cookies()

    async def add_cookie(self, cookie) -> None:
        await self._page.add_cookie(cookie)

    async def delete_all_cookies(self) -> None:
        await self._page.delete_all_cookies()

    async def set_timeouts(self, **kwargs: Any) -> None:
        await self._page.set_timeouts(**kwargs)

    async def implicitly_wait(self, seconds: float) -> None:
        await self._page.implicitly_wait(seconds)

    async def window_handles(self) -> list[str]:
        return await self._page.window_handles()

    async def screenshot(self, path=None) -> bytes:
        return await self._page.screenshot(path)

    async def get_screenshot_as_png(self, path=None) -> bytes:
        return await self.screenshot(path)

    async def back(self) -> NavigationResult:
        return await self._page.back()

    async def forward(self) -> NavigationResult:
        return await self._page.forward()

    async def refresh(self) -> NavigationResult:
        return await self._page.refresh()

    async def get_log(self, log_type: str = "browser") -> list[dict[str, Any]]:
        return await self._page.get_log(log_type)

    async def add_virtual_authenticator(self, **kwargs: Any) -> str:
        return await self._page.add_virtual_authenticator(**kwargs)

    async def set_offline(self, offline: bool = True) -> dict[str, Any]:
        return await self._page.set_offline(offline)


    # full parity delegations to the default page ----------------------
    @property
    def page(self) -> AsyncPage:
        return self._page

    @property
    def closed(self) -> bool:
        return self._browser.closed

    @property
    def name(self) -> str:
        return self._browser.name

    async def page_source(self) -> str:
        return await self._page.source()

    async def window_handle(self) -> str:
        return await self._page.window_handle()

    async def current_window_handle(self) -> str:
        return await self._page.window_handle()

    async def new_window(self, window_type: str = "tab") -> dict[str, Any]:
        return await self._page.new_window(window_type)

    async def switch_to_window(self, handle: str) -> None:
        await self._page.switch_to_window(handle)

    async def close_window(self) -> list[str]:
        return await self._page.close()

    async def get_window_rect(self) -> dict[str, Any]:
        return await self._page.get_window_rect()

    async def set_window_rect(self, width: int, height: int,
                              x: int | None = None,
                              y: int | None = None) -> dict[str, Any]:
        return await self._page.set_window_rect(width, height, x, y)

    async def maximize_window(self) -> dict[str, Any]:
        return await self._page.maximize_window()

    async def minimize_window(self) -> dict[str, Any]:
        return await self._page.minimize_window()

    async def fullscreen_window(self) -> dict[str, Any]:
        return await self._page.fullscreen_window()

    async def delete_cookie(self, name: str) -> None:
        await self._page.delete_cookie(name)

    async def get_cookie(self, name: str) -> dict[str, Any]:
        return await self._page.get_cookie(name)

    async def get_timeouts(self) -> dict[str, Any]:
        return await self._page.get_timeouts()

    async def set_page_load_timeout(self, seconds: float) -> None:
        await asyncio.to_thread(
            self._browser.set_page_load_timeout, seconds)

    async def set_script_timeout(self, seconds: float) -> None:
        await asyncio.to_thread(self._browser.set_script_timeout, seconds)

    async def print_page(self, path=None, **options: Any) -> bytes:
        return await self._page.print_page(path, **options)

    async def requests(self) -> list[CapturedRequest]:
        return await self._page.requests()

    async def responses(self) -> list[CapturedResponse]:
        return await self._page.responses()

    async def get_requests(self, **filters: Any) -> list[CapturedRequest]:
        return await self._page.get_requests(**filters)

    async def get_responses(self, **filters: Any) -> list[CapturedResponse]:
        return await self._page.get_responses(**filters)

    async def har(self) -> dict[str, Any]:
        return await self._page.har()

    async def export_har(self, path=None, **filters: Any):
        return await self._page.export_har(path, **filters)

    async def clear_capture(self) -> None:
        await self._page.clear_capture()

    async def websocket_events(self):
        return await self._page.websocket_events()

    async def wait_for_request(self, **kwargs: Any) -> CapturedRequest:
        return await self._page.wait_for_request(**kwargs)

    async def wait_for_response(self, **kwargs: Any) -> CapturedResponse:
        return await self._page.wait_for_response(**kwargs)

    async def perform_actions(self, actions) -> None:
        await self._page.perform_actions(actions)

    async def release_actions(self) -> None:
        await self._page.release_actions()

    def actions(self) -> "AsyncActionChains":
        return self._page.actions()

    @property
    def switch_to(self) -> "_AsyncSwitchTo":
        return self._page.switch_to

    async def switch_to_frame(self, frame: Any) -> None:
        await self._page.switch_to_frame(frame)

    async def switch_to_parent_frame(self) -> None:
        await self._page.switch_to_parent_frame()

    async def switch_to_default_content(self) -> None:
        await self._page.switch_to_default_content()

    async def alert_text(self) -> str:
        return await self._page.alert_text()

    async def accept_alert(self) -> None:
        await self._page.accept_alert()

    async def dismiss_alert(self) -> None:
        await self._page.dismiss_alert()

    async def send_alert_text(self, text: str) -> None:
        await self._page.send_alert_text(text)

    async def active_element(self) -> AsyncElement:
        return await self._page.active_element()

    async def emulation(self) -> dict[str, Any]:
        return await self._page.emulation()

    async def set_locale(self, locale: str | None) -> dict[str, Any]:
        return await self._page.set_locale(locale)

    async def set_timezone(self, timezone: str | None) -> dict[str, Any]:
        return await self._page.set_timezone(timezone)

    async def set_geolocation(self, latitude: float, longitude: float,
                              **kwargs: Any) -> dict[str, Any]:
        return await self._page.set_geolocation(latitude, longitude, **kwargs)

    async def clear_geolocation(self) -> None:
        await self._page.clear_geolocation()

    async def set_media(self, **kwargs: Any) -> dict[str, Any]:
        return await self._page.set_media(**kwargs)

    async def set_network_conditions(self, **kwargs: Any) -> dict[str, Any]:
        return await self._page.set_network_conditions(**kwargs)

    async def add_intercept_rule(self, rule) -> str:
        return await self._page.add_intercept_rule(rule)

    async def block_url(self, url_pattern: str) -> str:
        return await self._page.block_url(url_pattern)

    async def mock_url(self, url_pattern: str, **kwargs: Any) -> str:
        return await self._page.mock_url(url_pattern, **kwargs)

    async def clear_intercept_rules(self) -> None:
        await self._page.clear_intercept_rules()

    async def intercept_log(self) -> list[dict[str, Any]]:
        return await self._page.intercept_log()

    async def set_permission(self, name: str, state: str) -> None:
        await self._page.set_permission(name, state)

    async def get_clipboard(self) -> str:
        return await self._page.get_clipboard()

    async def set_clipboard(self, text: str) -> None:
        await self._page.set_clipboard(text)

    async def storage_all(self, kind: str = "local") -> dict[str, Any]:
        return await self._page.storage_all(kind)

    async def storage_get(self, key: str, kind: str = "local") -> str | None:
        return await self._page.storage_get(key, kind)

    async def storage_set(self, key: str, value: str,
                          kind: str = "local") -> None:
        await self._page.storage_set(key, value, kind)

    async def storage_remove(self, key: str, kind: str = "local") -> None:
        await self._page.storage_remove(key, kind)

    async def storage_clear(self, kind: str = "local") -> None:
        await self._page.storage_clear(kind)

    async def downloads(self) -> dict[str, Any]:
        return await self._page.downloads()

    async def wait_download(self, filename: str | None = None,
                            timeout_ms: int = 5000) -> dict[str, Any]:
        return await self._page.wait_download(filename, timeout_ms)

    async def log_types(self) -> list[str]:
        return await self._page.log_types()

    async def get_orientation(self) -> str:
        return await self._page.get_orientation()

    async def set_orientation(self, orientation: str) -> str:
        return await self._page.set_orientation(orientation)

    async def get_network_connection(self) -> int:
        return await self._page.get_network_connection()

    async def set_network_connection(self, connection_type: Any) -> int:
        return await self._page.set_network_connection(connection_type)

    async def contexts(self) -> list[str]:
        return await self._page.contexts()

    async def current_context(self) -> str:
        return await self._page.current_context()

    async def switch_to_context(self, name: str) -> None:
        await self._page.switch_to_context(name)

    async def remove_virtual_authenticator(self, authenticator_id: str) -> None:
        await self._page.remove_virtual_authenticator(authenticator_id)

    async def virtual_authenticators(self) -> list[dict[str, Any]]:
        return await self._page.virtual_authenticators()

    async def add_credential(self, authenticator_id: str,
                             credential: Any) -> None:
        await self._page.add_credential(authenticator_id, credential)

    async def get_credentials(self, authenticator_id: str) -> list[dict[str, Any]]:
        return await self._page.get_credentials(authenticator_id)

    async def remove_credential(self, authenticator_id: str,
                                credential_id: str) -> None:
        await self._page.remove_credential(authenticator_id, credential_id)

    async def remove_all_credentials(self, authenticator_id: str) -> None:
        await self._page.remove_all_credentials(authenticator_id)

    async def set_user_verified(self, authenticator_id: str,
                                verified: bool = True) -> None:
        await self._page.set_user_verified(authenticator_id, verified)

    async def close(self) -> None:
        """Delete the session (and terminate a spawned driver)."""
        await asyncio.to_thread(self._browser.close)

    quit = close

    async def __aenter__(self) -> "AsyncBrowser":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()
        return None


async def launch_async(driver_url: Optional[str] = None,
                       **kwargs: Any) -> AsyncBrowser:
    """Async :func:`~rapidon.browser.launch` (same arguments).

    Session creation (including spawning a driver binary and polling
    ``GET /status``) runs in a worker thread; the event loop stays free.
    """
    browser = await asyncio.to_thread(
        lambda: launch(driver_url, **kwargs))
    return AsyncBrowser(browser)


# ---------------------------------------------------------------------------
# Full async parity (F5): shadow roots, alerts, select, action chains,
# switch helper, and async HTTP. Every method runs the real sync SDK
# call in a worker thread; nothing is simulated.
# ---------------------------------------------------------------------------

class AsyncShadowRoot:
    """Async wrapper around :class:`~rapidon.browser.ShadowRoot`."""

    def __init__(self, root: ShadowRoot):
        self._root = root

    @property
    def id(self) -> str:
        return self._root.id

    @property
    def sync(self) -> ShadowRoot:
        return self._root

    async def find_element(self, by: str, value: str) -> AsyncElement:
        element = await asyncio.to_thread(self._root.find_element, by, value)
        return AsyncElement(element)

    async def find_elements(self, by: str,
                            value: str) -> list[AsyncElement]:
        elements = await asyncio.to_thread(
            self._root.find_elements, by, value)
        return [AsyncElement(e) for e in elements]


class AsyncAlert:
    """Async wrapper around :class:`~rapidon.browser.Alert`."""

    def __init__(self, page: AsyncPage):
        self._page = page

    async def text(self) -> str:
        return await self._page.alert_text()

    async def accept(self) -> None:
        await self._page.accept_alert()

    async def dismiss(self) -> None:
        await self._page.dismiss_alert()

    async def send_keys(self, text: str) -> None:
        await self._page.send_alert_text(text)


class _AsyncSwitchTo:
    """Async ``page.switch_to`` helper (real endpoints)."""

    def __init__(self, page: AsyncPage):
        self._page = page

    async def frame(self, frame: Any) -> None:
        await self._page.switch_to_frame(frame)

    async def parent_frame(self) -> None:
        await self._page.switch_to_parent_frame()

    async def default_content(self) -> None:
        await self._page.switch_to_default_content()

    async def window(self, handle: str) -> None:
        await self._page.switch_to_window(handle)

    async def new_window(self, window_type: str = "tab") -> dict[str, Any]:
        return await self._page.new_window(window_type)

    async def alert(self) -> AsyncAlert:
        await self._page.alert_text()  # raises when no alert is open
        return AsyncAlert(self._page)

    async def active_element(self) -> AsyncElement:
        return await self._page.active_element()


class AsyncSelect:
    """Async wrapper around :class:`~rapidon.browser.Select`.

    Construction validates the tag name, which needs a driver round
    trip, so use ``await AsyncSelect.create(element)``.
    """

    def __init__(self, select: Select):
        self._select = select

    @classmethod
    async def create(cls, element: AsyncElement) -> "AsyncSelect":
        select = await asyncio.to_thread(Select, element.sync)
        return cls(select)

    @property
    def sync(self) -> Select:
        return self._select

    async def is_multiple(self) -> bool:
        return await asyncio.to_thread(lambda: self._select.is_multiple)

    async def options(self) -> list[AsyncElement]:
        options = await asyncio.to_thread(lambda: self._select.options)
        return [AsyncElement(o) for o in options]

    async def all_selected_options(self) -> list[AsyncElement]:
        options = await asyncio.to_thread(
            lambda: self._select.all_selected_options)
        return [AsyncElement(o) for o in options]

    async def first_selected_option(self) -> AsyncElement:
        option = await asyncio.to_thread(
            lambda: self._select.first_selected_option)
        return AsyncElement(option)

    async def select_by_value(self, value: str) -> None:
        await asyncio.to_thread(self._select.select_by_value, value)

    async def select_by_visible_text(self, text: str) -> None:
        await asyncio.to_thread(self._select.select_by_visible_text, text)

    async def select_by_index(self, index: int) -> None:
        await asyncio.to_thread(self._select.select_by_index, index)

    async def deselect_all(self) -> None:
        await asyncio.to_thread(self._select.deselect_all)

    async def deselect_by_value(self, value: str) -> None:
        await asyncio.to_thread(self._select.deselect_by_value, value)

    async def deselect_by_index(self, index: int) -> None:
        await asyncio.to_thread(self._select.deselect_by_index, index)


class AsyncActionChains:
    """Async builder for W3C Actions (same payload as ActionChains).

    Builder methods are synchronous (they only accumulate the
    payload, exactly like the sync builder); ``perform()`` is async
    and sends the real ``POST /actions``. ``scroll_to_element``
    needs the element rect, so it is async.
    """

    def __init__(self, page: AsyncPage):
        self._page = page
        self._chains = ActionChains(page.sync)

    @property
    def sync(self) -> ActionChains:
        return self._chains

    def _unwrap(self, element: AsyncElement | Element | None) -> Any:
        return element.sync if isinstance(element, AsyncElement) else element

    def move_to_element(self, element: AsyncElement) -> "AsyncActionChains":
        self._chains.move_to_element(self._unwrap(element))
        return self

    def move_by_offset(self, x: int, y: int) -> "AsyncActionChains":
        self._chains.move_by_offset(x, y)
        return self

    def click(self, element: AsyncElement | None = None) -> "AsyncActionChains":
        self._chains.click(self._unwrap(element))
        return self

    def click_and_hold(self, element: AsyncElement | None = None) -> "AsyncActionChains":
        self._chains.click_and_hold(self._unwrap(element))
        return self

    def release(self) -> "AsyncActionChains":
        self._chains.release()
        return self

    def double_click(self, element: AsyncElement | None = None) -> "AsyncActionChains":
        self._chains.double_click(self._unwrap(element))
        return self

    def context_click(self, element: AsyncElement | None = None) -> "AsyncActionChains":
        self._chains.context_click(self._unwrap(element))
        return self

    def drag_and_drop(self, source: AsyncElement,
                      target: AsyncElement) -> "AsyncActionChains":
        self._chains.drag_and_drop(self._unwrap(source),
                                   self._unwrap(target))
        return self

    def key_down(self, key: str) -> "AsyncActionChains":
        self._chains.key_down(key)
        return self

    def key_up(self, key: str) -> "AsyncActionChains":
        self._chains.key_up(key)
        return self

    def send_keys(self, text: str) -> "AsyncActionChains":
        self._chains.send_keys(text)
        return self

    def move_to_element_with_offset(
            self, element: AsyncElement, x: int,
            y: int) -> "AsyncActionChains":
        self._chains.move_to_element_with_offset(
            self._unwrap(element), x, y)
        return self

    def drag_and_drop_by_offset(self, source: AsyncElement, x: int,
                                y: int) -> "AsyncActionChains":
        self._chains.drag_and_drop_by_offset(self._unwrap(source), x, y)
        return self

    def send_keys_to_element(self, element: AsyncElement,
                             text: str) -> "AsyncActionChains":
        self._chains.send_keys_to_element(self._unwrap(element), text)
        return self

    def scroll_by_amount(self, delta_x: int,
                         delta_y: int) -> "AsyncActionChains":
        self._chains.scroll_by_amount(delta_x, delta_y)
        return self

    async def scroll_to_element(
            self, element: AsyncElement) -> "AsyncActionChains":
        await asyncio.to_thread(
            self._chains.scroll_to_element, self._unwrap(element))
        return self

    def pause(self, seconds: float) -> "AsyncActionChains":
        self._chains.pause(seconds)
        return self

    def build(self) -> list[dict[str, Any]]:
        return self._chains.build()

    async def perform(self) -> None:
        await asyncio.to_thread(self._chains.perform)


class AsyncSession:
    """Async HTTP session (native/stdlib backend, worker thread)."""

    def __init__(self, **kwargs: Any):
        self._session = HttpSession(**kwargs)

    @property
    def sync(self) -> HttpSession:
        return self._session

    @property
    def backend(self) -> str:
        return self._session.backend

    async def request(self, method: str, url: str,
                      **kwargs: Any) -> HttpResponse:
        return await asyncio.to_thread(
            lambda: self._session.request(method, url, **kwargs))

    async def get(self, url: str, **kwargs: Any) -> HttpResponse:
        return await self.request("GET", url, **kwargs)

    async def post(self, url: str, **kwargs: Any) -> HttpResponse:
        return await self.request("POST", url, **kwargs)

    async def put(self, url: str, **kwargs: Any) -> HttpResponse:
        return await self.request("PUT", url, **kwargs)

    async def delete(self, url: str, **kwargs: Any) -> HttpResponse:
        return await self.request("DELETE", url, **kwargs)

    async def head(self, url: str, **kwargs: Any) -> HttpResponse:
        return await self.request("HEAD", url, **kwargs)

    async def patch(self, url: str, **kwargs: Any) -> HttpResponse:
        return await self.request("PATCH", url, **kwargs)

    async def get_cookies(self) -> dict[str, str]:
        return await asyncio.to_thread(self._session.get_cookies)

    async def captured(self):
        return await asyncio.to_thread(self._session.captured)

    async def export_har(self) -> str:
        return await asyncio.to_thread(self._session.export_har)

    async def clear_capture(self) -> None:
        await asyncio.to_thread(self._session.clear_capture)

    async def close(self) -> None:
        await asyncio.to_thread(self._session.close)

    async def __aenter__(self) -> "AsyncSession":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()


async def aget(url: str, **kwargs: Any) -> HttpResponse:
    """Async one-shot GET (``rapidon.aget``)."""
    async with AsyncSession(
            proxy=kwargs.pop("proxy", None),
            verify=kwargs.pop("verify", True),
            backend=kwargs.pop("backend", "auto")) as session:
        return await session.get(url, **kwargs)


async def apost(url: str, **kwargs: Any) -> HttpResponse:
    """Async one-shot POST (``rapidon.apost``)."""
    async with AsyncSession(
            proxy=kwargs.pop("proxy", None),
            verify=kwargs.pop("verify", True),
            backend=kwargs.pop("backend", "auto")) as session:
        return await session.post(url, **kwargs)
