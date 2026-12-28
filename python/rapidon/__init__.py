"""RAPIDON Python SDK.

    import rapidon

    r = rapidon.get("https://example.com")       # direct HTTP (native)
    browser = rapidon.launch()                    # rapidon-driver session
    page = browser.new_page()
    result = page.goto("https://example.com")  # NavigationResult
    print(page.title)

    # Explicit waits, async API, profiles, capture filters:
    from rapidon import expected_conditions as EC
    el = rapidon.WebDriverWait(page, 10).until(
        EC.element_to_be_clickable((rapidon.By.ID, "login-btn")))
    browser = await rapidon.launch_async(profile=rapidon.Profile(
        user_agent="MyAgent/1.0", viewport=(800, 600)))

    # Round 5f identity / persistence / CDP / auth:
    browser = rapidon.launch(platform="windows", browser_version="145",
                         screen=(1600, 900), user_data_dir="./profile",
                         page_load_strategy="none",
                         accept_insecure_certs=False,
                        auth_token="...")  # or $RAPIDON_DRIVER_TOKEN
    print(browser.fingerprint()["consistent"], browser.cdp_url)

Honest scope: since 2027.1.0.1 this package is one light
``py3-none-any`` wheel — pure-Python SDK + the embedded Rust source
under ``rapidon/other/source_code/`` (self-build fallback), with NO
driver binaries inside. First run downloads the platform archive
(android/linux-arm64/linux-x86_64/macos/windows, render + norender)
from GitHub Releases, verifies its SHA-256 against the embedded
manifest, and caches it in ``~/.cache/rapidon``; a
``rapidon[<platform>]`` extra's marker package pins that platform
(see ``rapidon._bootstrap`` and ``USAGE.md``). ``rapidon.get``/
``rapidon.post`` use the PyO3 native extension ``rapidon._native``
when it is importable (separately built); in the universal wheel the
labelled stdlib backend serves HTTP (``response.backend`` says which;
see ``rapidon.http_client``). ``rapidon.launch`` talks real W3C WebDriver HTTP to a real
rapidon-driver process (no Selenium, no ChromeDriver, no Chromium).
Commands the driver cannot honour raise typed exceptions
(``UnsupportedOperationException`` etc.) — never fabricated results.
"""
from .async_api import (AsyncActionChains, AsyncAlert, AsyncBrowser,
                        AsyncElement, AsyncPage, AsyncSelect,
                        AsyncSession, AsyncShadowRoot, aget, apost,
                        launch_async)
from .capture import (CaptureRequest, CaptureResponse, CapturedRequest,
                      CapturedResponse, Headers, NavigationResult,
                      WebSocketEvent)
from .bidi import BiDiClient
from .cdp import CDPClient
from .browser import (ActionChains, Alert, Browser, By, Element, Keys,
                      Page, Profile, Select, ShadowRoot, launch)
from .har import HarDocument, dump_har, load_har
from .page_object import BasePage, Locator
from .retry import retry_on_stale, wait_for_request, wait_for_response
from .exceptions import (BiDiException, CDPException,
                         CaptureNotAvailableError,
                         DriverNotFoundError, DriverProcessExitedError,
                         ElementClickInterceptedException,
                         ElementNotInteractableException, HTTPStatusError,
                         InsecureCertificateException,
                         InvalidArgumentException,
                         InvalidCookieDomainException,
                         InvalidElementStateException,
                         InvalidSelectorException,
                         InvalidSessionIdException, JavaScriptException,
                         MoveTargetOutOfBoundsException,
                         NoSuchAlertException, NoSuchCookieException,
                         NoSuchElementException, NoSuchFrameException,
                         NoSuchShadowRootException,
                         NoSuchWindowException, RapidonConnectionError,
                         RapidonError, RapidonTimeoutError,
                         SessionNotCreatedException,
                         StaleElementReferenceException, TimeoutException,
                         UnableToSetCookieException,
                         UnexpectedAlertOpenException,
                         UnknownCommandException,
                         UnsupportedOperationException, WaitTimeoutException,
                         WebDriverException, WebDriverTimeoutException)
from .http_client import (Response, Session, delete, get, head,
                          native_available, patch, post, put, request)
from .selenium_driver import selenium_driver
from .wait import WebDriverWait, expected_conditions


def __getattr__(name: str):  # PEP 562: lazy variant submodules
    # `rapidon.norender` / `rapidon.render` (Selenium-style usage,
    # variant chosen by import) load on first access so importing
    # rapidon itself stays light and Selenium-free.
    if name in ("norender", "render"):
        import importlib

        return importlib.import_module(f".{name}", __name__)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")

__version__ = "2027.1.0.1"

__all__ = [
    "__version__",
    # HTTP
    "get", "post", "put", "delete", "head", "patch", "request",
    "Session", "Response", "native_available",
    "aget", "apost", "AsyncSession",
    # Capture objects (spec section 6)
    "CapturedRequest", "CapturedResponse", "CaptureRequest",
    "CaptureResponse", "NavigationResult", "Headers", "WebSocketEvent",
    # Browser (sync)
    "launch", "selenium_driver", "Browser", "Page", "Element", "By",
    "Keys", "Profile",
    "ActionChains", "Alert", "Select", "ShadowRoot",
    # Page objects, retry/capture waits, HAR
    "BasePage", "Locator", "retry_on_stale",
    "wait_for_request", "wait_for_response",
    "HarDocument", "load_har", "dump_har",
    # Browser (async)
    "launch_async", "AsyncBrowser", "AsyncPage", "AsyncElement",
    "AsyncActionChains", "AsyncAlert", "AsyncSelect", "AsyncShadowRoot",
    # WebDriver BiDi + CDP
    "BiDiClient", "BiDiException", "CDPClient", "CDPException",
    # Waits
    "WebDriverWait", "expected_conditions",
    # Exceptions
    "RapidonError", "RapidonConnectionError", "RapidonTimeoutError",
    "HTTPStatusError", "DriverNotFoundError", "DriverProcessExitedError",
    "CaptureNotAvailableError",
    "WaitTimeoutException", "TimeoutException",
    "WebDriverException", "NoSuchElementException",
    "StaleElementReferenceException", "InvalidSessionIdException",
    "InvalidArgumentException", "InvalidSelectorException",
    "JavaScriptException", "WebDriverTimeoutException",
    "SessionNotCreatedException", "UnsupportedOperationException",
    "UnknownCommandException", "NoSuchWindowException",
    "NoSuchFrameException", "NoSuchAlertException",
    "NoSuchCookieException", "NoSuchShadowRootException",
    "ElementNotInteractableException",
    "InvalidElementStateException", "ElementClickInterceptedException",
    "MoveTargetOutOfBoundsException", "UnexpectedAlertOpenException",
    "InvalidCookieDomainException", "UnableToSetCookieException",
    "InsecureCertificateException",
]
