"""RAPIDON Python SDK exceptions.

Every W3C WebDriver ``error`` string the driver can return maps to a
specific subclass of :class:`WebDriverException` (see ``_ERROR_MAP``).
Unknown error strings still surface as plain ``WebDriverException`` with
the original ``error``/``message``/HTTP ``status`` preserved — never
swallowed, never replaced by a fabricated result.
"""
from __future__ import annotations


class RapidonError(Exception):
    """Base class for every error raised by this SDK."""


class RapidonConnectionError(RapidonError):
    """Network-level failure (DNS, refused connection, TLS, ...)."""


class RapidonTimeoutError(RapidonConnectionError):
    """A request or driver command exceeded its transport timeout."""


class HTTPStatusError(RapidonError):
    """Raised by ``Response.raise_for_status()`` for 4xx/5xx responses."""

    def __init__(self, status_code: int, url: str):
        self.status_code = status_code
        self.url = url
        super().__init__(f"HTTP {status_code} for {url}")


class DriverProcessExitedError(RapidonConnectionError):
    """The spawned rapidon-driver process died (crash/killed/OOM).

    The Python process is unaffected — the engine runs in the driver
    subprocess — but the session is gone and cannot be resumed.
    Launch a new browser/driver; element references from the dead
    session are invalid. ``returncode`` is the driver's exit status
    (negative = killed by that signal on POSIX), when known.
    """

    def __init__(self, message: str, returncode: int | None = None):
        self.returncode = returncode
        super().__init__(message)


class DriverNotFoundError(RapidonError):
    """No reachable rapidon-driver and no driver binary could be launched."""


class CaptureNotAvailableError(RapidonError):
    """Network capture was requested but the driver exposes no capture endpoint.

    Raised instead of returning a fabricated empty list: an empty list would
    be indistinguishable from "capture ran and saw nothing".
    """


class WaitTimeoutException(RapidonError):
    """A :class:`~rapidon.wait.WebDriverWait` condition never became true.

    Carries the wait ``timeout`` (seconds) and the ``last_error`` seen
    while polling (e.g. the final ``NoSuchElementException``), if any.
    """

    def __init__(self, message: str, timeout: float | None = None,
                 last_error: BaseException | None = None):
        self.timeout = timeout
        self.last_error = last_error
        super().__init__(message)


# Selenium-shaped alias: ``except rapidon.TimeoutException`` catches wait timeouts.
TimeoutException = WaitTimeoutException


class WebDriverException(RapidonError):
    """A W3C WebDriver error returned by rapidon-driver."""

    def __init__(self, error: str, message: str, status: int | None = None):
        self.error = error
        self.message = message
        self.status = status
        super().__init__(f"{error}: {message}" if message else error)


class NoSuchElementException(WebDriverException):
    """W3C ``no such element``."""


class StaleElementReferenceException(WebDriverException):
    """W3C ``stale element reference``."""


class InvalidSessionIdException(WebDriverException):
    """W3C ``invalid session id`` — session ended or never existed."""


class InvalidArgumentException(WebDriverException):
    """W3C ``invalid argument``."""


class InvalidSelectorException(WebDriverException):
    """W3C ``invalid selector``."""


class JavaScriptException(WebDriverException):
    """W3C ``javascript error``."""


class WebDriverTimeoutException(WebDriverException):
    """W3C ``timeout`` / ``script timeout`` from the driver itself."""


class SessionNotCreatedException(WebDriverException):
    """W3C ``session not created``."""


class UnsupportedOperationException(WebDriverException):
    """W3C ``unsupported operation`` — the driver/engine cannot do this.

    Also raised client-side (with ``error="unsupported operation"``) for
    profile options the driver does not apply (e.g. locale/timezone when
    the driver does not echo them back in session capabilities), so an
    unapplied option is never silently claimed as applied.
    """


class UnknownCommandException(WebDriverException):
    """W3C ``unknown command`` — endpoint not implemented by this driver."""


class NoSuchWindowException(WebDriverException):
    """W3C ``no such window``."""


class NoSuchFrameException(WebDriverException):
    """W3C ``no such frame``."""


class NoSuchAlertException(WebDriverException):
    """W3C ``no such alert``."""


class NoSuchCookieException(WebDriverException):
    """W3C ``no such cookie``."""


class NoSuchShadowRootException(WebDriverException):
    """W3C ``no such shadow root`` (closed or absent shadow root)."""


class ElementNotInteractableException(WebDriverException):
    """W3C ``element not interactable``."""


class InvalidElementStateException(WebDriverException):
    """W3C ``invalid element state``."""


class ElementClickInterceptedException(WebDriverException):
    """W3C ``element click intercepted``."""


class MoveTargetOutOfBoundsException(WebDriverException):
    """W3C ``move target out of bounds``."""


class UnexpectedAlertOpenException(WebDriverException):
    """W3C ``unexpected alert open``."""


class InvalidCookieDomainException(WebDriverException):
    """W3C ``invalid cookie domain``."""


class UnableToSetCookieException(WebDriverException):
    """W3C ``unable to set cookie``."""


class InsecureCertificateException(WebDriverException):
    """W3C ``insecure certificate``."""


class BiDiException(WebDriverException):
    """A WebDriver BiDi error response (spec ``error`` string kept).

    Raised by :class:`~rapidon.bidi.BiDiClient` for BiDi command
    errors and script evaluation exceptions; ``error`` carries the
    BiDi error code (``invalid argument``, ``unsupported operation``,
    ``no such frame``, ``javascript error``, ...).
    """


class CDPException(WebDriverException):
    """A Chrome DevTools Protocol error response.

    Raised by :class:`~rapidon.cdp.CDPClient`; ``error`` carries the
    numeric CDP error code as a string (``-32601`` method not found,
    ``-32000`` server error, ...) and the message is the driver's.
    """


class NoSuchAuthenticatorException(WebDriverException):
    """Virtual-authenticator id unknown to the driver session."""


_ERROR_MAP: dict[str, type[WebDriverException]] = {
    "no such element": NoSuchElementException,
    "stale element reference": StaleElementReferenceException,
    "invalid session id": InvalidSessionIdException,
    "invalid argument": InvalidArgumentException,
    "invalid selector": InvalidSelectorException,
    "javascript error": JavaScriptException,
    "timeout": WebDriverTimeoutException,
    "script timeout": WebDriverTimeoutException,
    "session not created": SessionNotCreatedException,
    "unsupported operation": UnsupportedOperationException,
    "unknown command": UnknownCommandException,
    "no such window": NoSuchWindowException,
    "no such frame": NoSuchFrameException,
    "no such alert": NoSuchAlertException,
    "no such cookie": NoSuchCookieException,
    "no such shadow root": NoSuchShadowRootException,
    "element not interactable": ElementNotInteractableException,
    "invalid element state": InvalidElementStateException,
    "element click intercepted": ElementClickInterceptedException,
    "move target out of bounds": MoveTargetOutOfBoundsException,
    "unexpected alert open": UnexpectedAlertOpenException,
    "invalid cookie domain": InvalidCookieDomainException,
    "unable to set cookie": UnableToSetCookieException,
    "insecure certificate": InsecureCertificateException,
}


def webdriver_error(error: str, message: str,
                    status: int | None = None) -> WebDriverException:
    """Build the specific exception class for a W3C ``error`` string."""
    cls = _ERROR_MAP.get(error, WebDriverException)
    return cls(error, message, status)
