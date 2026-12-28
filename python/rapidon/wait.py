"""Explicit waits: ``WebDriverWait`` + expected conditions.

Real polling against the live driver: each poll re-runs the condition,
which issues real WebDriver commands (find element, title, url, ...).
Nothing is cached and no result is fabricated — if the condition never
becomes true within ``timeout`` seconds, :class:`WaitTimeoutException`
is raised with the last polling error attached.

    from rapidon import By, WebDriverWait
    from rapidon import expected_conditions as EC

    el = WebDriverWait(page, 10).until(
        EC.element_to_be_clickable((By.ID, "login-btn")))

Conditions accept a ``Page`` or a ``Browser`` (both expose
``find_element``/``title``; url is read from ``page.url`` or
``browser.current_url``).
"""
from __future__ import annotations

import re
import time
from typing import Any, Callable, Pattern, Tuple, Type, Union

from .exceptions import (NoSuchElementException,
                         StaleElementReferenceException,
                         WaitTimeoutException)

__all__ = ["WebDriverWait", "expected_conditions"]

Locator = Tuple[str, str]
Condition = Callable[[Any], Any]


class WebDriverWait:
    """Poll ``condition(driver)`` until it returns a truthy value.

    ``ignored_exceptions`` are swallowed while polling (default:
    ``NoSuchElementException``); any other exception propagates
    immediately. ``poll_frequency`` is the sleep between polls.
    """

    def __init__(self, driver: Any, timeout: float,
                 poll_frequency: float = 0.5,
                 ignored_exceptions: Union[
                     Type[BaseException],
                     Tuple[Type[BaseException], ...], None] = None):
        if timeout < 0:
            raise ValueError("timeout must be >= 0")
        if poll_frequency <= 0:
            raise ValueError("poll_frequency must be > 0")
        self._driver = driver
        self._timeout = float(timeout)
        self._poll = float(poll_frequency)
        if ignored_exceptions is None:
            ignored_exceptions = (NoSuchElementException,)
        elif isinstance(ignored_exceptions, type):
            ignored_exceptions = (ignored_exceptions,)
        self._ignored = ignored_exceptions

    def until(self, condition: Condition,
              message: str = "") -> Any:
        """Return the condition's first truthy value, or time out."""
        deadline = time.monotonic() + self._timeout
        last_error: BaseException | None = None
        while True:
            try:
                value = condition(self._driver)
                if value:
                    return value
            except self._ignored as exc:
                last_error = exc
            if time.monotonic() >= deadline:
                break
            time.sleep(min(self._poll,
                           max(0.0, deadline - time.monotonic())))
        detail = message or getattr(condition, "__name__", repr(condition))
        raise WaitTimeoutException(
            f"timed out after {self._timeout:g}s waiting for {detail}"
            + (f" (last error: {last_error})" if last_error else ""),
            timeout=self._timeout, last_error=last_error)

    def until_not(self, condition: Condition,
                  message: str = "") -> Any:
        """Return once the condition is falsy or raises an ignored error."""
        deadline = time.monotonic() + self._timeout
        while True:
            try:
                value = condition(self._driver)
                if not value:
                    return value
            except self._ignored:
                return True
            if time.monotonic() >= deadline:
                break
            time.sleep(min(self._poll,
                           max(0.0, deadline - time.monotonic())))
        detail = message or getattr(condition, "__name__", repr(condition))
        raise WaitTimeoutException(
            f"timed out after {self._timeout:g}s waiting for NOT {detail}",
            timeout=self._timeout)


def _url_of(driver: Any) -> str:
    url = getattr(driver, "url", None)
    if isinstance(url, str):
        return url
    return str(getattr(driver, "current_url", "") or "")


class expected_conditions:
    """Factory functions returning wait conditions (Selenium-shaped names)."""

    @staticmethod
    def presence_of_element_located(locator: Locator) -> Condition:
        def _check(driver: Any) -> Any:
            return driver.find_element(*locator)
        return _check

    @staticmethod
    def presence_of_all_elements_located(locator: Locator) -> Condition:
        def _check(driver: Any) -> Any:
            elements = driver.find_elements(*locator)
            return elements if elements else False
        return _check

    @staticmethod
    def visibility_of_element_located(locator: Locator) -> Condition:
        def _check(driver: Any) -> Any:
            element = driver.find_element(*locator)
            return element if element.is_displayed() else False
        return _check

    @staticmethod
    def visibility_of(element: Any) -> Condition:
        def _check(_driver: Any) -> Any:
            return element if element.is_displayed() else False
        return _check

    @staticmethod
    def invisibility_of_element_located(locator: Locator) -> Condition:
        def _check(driver: Any) -> Any:
            try:
                element = driver.find_element(*locator)
            except NoSuchElementException:
                return True
            return not element.is_displayed()
        return _check

    @staticmethod
    def element_to_be_clickable(
            locator_or_element: Union[Locator, Any]) -> Condition:
        def _check(driver: Any) -> Any:
            if isinstance(locator_or_element, tuple):
                element = driver.find_element(*locator_or_element)
            else:
                element = locator_or_element
            if element.is_displayed() and element.is_enabled():
                return element
            return False
        return _check

    @staticmethod
    def text_to_be_present_in_element(locator: Locator,
                                      text: str) -> Condition:
        def _check(driver: Any) -> bool:
            try:
                return text in driver.find_element(*locator).text
            except StaleElementReferenceException:
                return False
        return _check

    @staticmethod
    def text_to_be_present_in_element_value(locator: Locator,
                                            text: str) -> Condition:
        def _check(driver: Any) -> bool:
            try:
                value = driver.find_element(*locator).get_attribute("value")
            except StaleElementReferenceException:
                return False
            return value is not None and text in value
        return _check

    @staticmethod
    def title_is(title: str) -> Condition:
        return lambda driver: driver.title == title

    @staticmethod
    def title_contains(text: str) -> Condition:
        return lambda driver: text in driver.title

    @staticmethod
    def url_to_be(url: str) -> Condition:
        return lambda driver: _url_of(driver) == url

    @staticmethod
    def url_contains(text: str) -> Condition:
        return lambda driver: text in _url_of(driver)

    @staticmethod
    def url_matches(pattern: Union[str, Pattern[str]]) -> Condition:
        compiled = re.compile(pattern)
        return lambda driver: bool(compiled.search(_url_of(driver)))

    @staticmethod
    def staleness_of(element: Any) -> Condition:
        def _check(_driver: Any) -> bool:
            try:
                _ = element.is_enabled()
                return False
            except StaleElementReferenceException:
                return True
        return _check

    @staticmethod
    def element_to_be_selected(element: Any) -> Condition:
        return lambda _driver: element.is_selected()

    @staticmethod
    def element_located_to_be_selected(locator: Locator) -> Condition:
        return lambda driver: driver.find_element(*locator).is_selected()

    @staticmethod
    def number_of_windows_to_be(count: int) -> Condition:
        return lambda driver: len(driver.window_handles) == count

    @staticmethod
    def alert_is_present() -> Condition:
        """True (the alert text) when an alert is open, else False.

        Uses the standard ``GET /alert/text`` endpoint; drivers that do
        not surface alerts answer ``no such alert`` and this stays False
        until the wait times out — it never invents an alert.
        """
        from .exceptions import NoSuchAlertException

        def _check(driver: Any) -> Any:
            page = getattr(driver, "_page", driver)
            try:
                return page.alert_text or True
            except NoSuchAlertException:
                return False
        return _check
