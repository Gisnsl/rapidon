"""Page-object helpers: a clean ``BasePage`` for the Page Object pattern.

Subclass it, declare locators as ``(By, value)`` tuples, and write
intent-level methods::

    class LoginPage(BasePage):
        USERNAME = (By.ID, "username")
        PASSWORD = (By.ID, "password")
        SUBMIT = (By.ID, "login-btn")

        def login(self, user, password):
            self.type_text(self.USERNAME, user)
            self.type_text(self.PASSWORD, password)
            self.click(self.SUBMIT)

Every helper waits for real (explicit-wait polling against the live
driver) and re-finds elements per attempt, so a stale reference
mid-action is retried instead of surfacing as flakiness. Nothing is
cached and nothing is simulated.
"""
from __future__ import annotations

from typing import Any, Tuple

from .browser import Element, Page
from .exceptions import NoSuchElementException
from .retry import retry_on_stale
from .wait import WebDriverWait, expected_conditions as EC

__all__ = ["BasePage", "Locator"]

Locator = Tuple[str, str]


class BasePage:
    """Base class wrapping a :class:`~rapidon.browser.Page`.

    ``timeout``/``poll_frequency`` are the defaults for every wait;
    individual calls can override ``timeout``.
    """

    def __init__(self, page: Page, *, timeout: float = 10.0,
                 poll_frequency: float = 0.2):
        self.page = page
        self.timeout = timeout
        self.poll_frequency = poll_frequency

    # -- navigation / state -------------------------------------------
    def open(self, url: str) -> "BasePage":
        self.page.goto(url)
        return self

    @property
    def url(self) -> str:
        return self.page.url

    @property
    def title(self) -> str:
        return self.page.title

    def wait_url_contains(self, text: str,
                          timeout: float | None = None) -> "BasePage":
        self._wait(timeout).until(EC.url_contains(text),
                                  f"url to contain {text!r}")
        return self

    def wait_title_contains(self, text: str,
                            timeout: float | None = None) -> "BasePage":
        self._wait(timeout).until(EC.title_contains(text),
                                  f"title to contain {text!r}")
        return self

    # -- finding ---------------------------------------------------------
    def _wait(self, timeout: float | None) -> WebDriverWait:
        return WebDriverWait(
            self.page,
            self.timeout if timeout is None else timeout,
            poll_frequency=self.poll_frequency)

    def wait_for(self, locator: Locator,
                 timeout: float | None = None) -> Element:
        """Wait until the element is present; return it."""
        return self._wait(timeout).until(
            EC.presence_of_element_located(locator),
            f"element {locator!r} to be present")

    def wait_visible(self, locator: Locator,
                     timeout: float | None = None) -> Element:
        return self._wait(timeout).until(
            EC.visibility_of_element_located(locator),
            f"element {locator!r} to be visible")

    def wait_clickable(self, locator: Locator,
                       timeout: float | None = None) -> Element:
        return self._wait(timeout).until(
            EC.element_to_be_clickable(locator),
            f"element {locator!r} to be clickable")

    def find(self, locator: Locator) -> Element:
        """Find immediately (no wait); raises NoSuchElementException."""
        return self.page.find_element(*locator)

    def find_all(self, locator: Locator) -> list[Element]:
        return self.page.find_elements(*locator)

    def is_present(self, locator: Locator) -> bool:
        try:
            self.page.find_element(*locator)
            return True
        except NoSuchElementException:
            return False

    def is_visible(self, locator: Locator) -> bool:
        try:
            return self.page.find_element(*locator).is_displayed()
        except NoSuchElementException:
            return False

    # -- actions (wait + stale-retry, re-finding each attempt) ----------
    def click(self, locator: Locator,
              timeout: float | None = None) -> "BasePage":
        retry_on_stale(
            lambda: self.wait_clickable(locator, timeout).click())
        return self

    def type_text(self, locator: Locator, text: str, *,
                  clear: bool = True,
                  timeout: float | None = None) -> "BasePage":
        """Wait for the field, optionally clear it, then type."""
        def _type() -> None:
            element = self.wait_visible(locator, timeout)
            if clear:
                element.clear()
            element.send_keys(text)
        retry_on_stale(_type)
        return self

    def text_of(self, locator: Locator,
                timeout: float | None = None) -> str:
        return retry_on_stale(
            lambda: self.wait_for(locator, timeout).text)

    def wait_text(self, locator: Locator, text: str,
                  timeout: float | None = None) -> "BasePage":
        self._wait(timeout).until(
            EC.text_to_be_present_in_element(locator, text),
            f"text {text!r} in element {locator!r}")
        return self

    def attribute_of(self, locator: Locator, name: str,
                     timeout: float | None = None) -> str | None:
        return retry_on_stale(
            lambda: self.wait_for(locator, timeout).get_attribute(name))

    def value_of(self, locator: Locator,
                 timeout: float | None = None) -> str | None:
        return self.attribute_of(locator, "value", timeout)

    # -- capture convenience ---------------------------------------------
    def wait_for_response(self, **kwargs: Any) -> Any:
        """``retry.wait_for_response`` bound to this page."""
        from .retry import wait_for_response
        kwargs.setdefault("timeout", self.timeout)
        return wait_for_response(self.page, **kwargs)

    def wait_for_request(self, **kwargs: Any) -> Any:
        from .retry import wait_for_request
        kwargs.setdefault("timeout", self.timeout)
        return wait_for_request(self.page, **kwargs)
