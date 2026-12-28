"""Shared implementation behind ``rapidon.norender`` / ``rapidon.render``.

The import chooses the driver variant; everything after it is plain
Selenium usage::

    from rapidon.norender import webdriver, By, Keys, Select
    from rapidon.norender import WebDriverWait, expected_conditions as EC

    driver = webdriver.Rapidon()         # spawns rapidon-driver-norender
    driver.get("https://example.com")
    driver.find_element(By.ID, "q").send_keys("rapidon", Keys.ENTER)
    driver.quit()                        # session + driver process end

Swap the first line for ``from rapidon.render import ...`` and the
exact same script runs against the render build (screenshot/print);
no other line changes.

Variant selection is by binary, resolved in this order (first hit
wins, an explicit-but-invalid path is an error, never a fallthrough):

1. ``driver_path=`` argument (or Selenium-style ``service=`` /
   ``executable_path=``),
2. ``$RAPIDON_NORENDER_DRIVER_PATH`` / ``$RAPIDON_RENDER_DRIVER_PATH``,
3. ``$RAPIDON_DRIVER_PATH`` — the user's explicit declaration; refused
   only when its file name clearly names the *other* variant,
4. a legacy bundled binary inside the installed package
   (``rapidon/bin/<platform>/<variant>/rapidon-driver``, ``.exe`` on
   Windows — the PyPI wheels no longer carry binaries, see
   :mod:`rapidon._bootstrap`),
5. a previously downloaded (SHA-256 verified) or self-built binary
   in the user cache (``~/.cache/rapidon/bin/<platform>/<variant>/``),
6. legacy layouts: ``rapidon/bin/rapidon-driver-<variant>`` in the
   package, ``rapidon-driver-<variant>`` on ``PATH``,
   ``./rapidon-driver-<variant>``, a source checkout's
   ``target/.../rapidon-driver-<variant>`` (skipped when a platform
   override/marker pins another platform — those files declare no
   platform),
7. smart download (first run, not ``pip install`` time): fetch
   ``rapidon-<platform>.tar.xz`` for the requested platform — pinned
   by an installed ``rapidon-bin-<platform>`` marker
   (``pip install "rapidon[android]"`` etc.) or auto-detected —
   from GitHub Releases, verify SHA-256 against the embedded
   manifest, cache both variants (``$RAPIDON_NO_DOWNLOAD=1``
   disables this),
8. self-build fallback: if the download fails or no archive exists
   for this platform, print ``جاري التجميع`` and build from the
   embedded ``rapidon/other/source_code`` into the cache
   (``$RAPIDON_NO_SELF_BUILD=1`` disables this). An unverified
   download is never executed.

A generic ``rapidon-driver`` found by searching is never guessed to be
either variant: if no variant binary is found, ``DriverNotFoundError``
lists every location searched. There is no silent fallback from
``render`` to ``norender`` or the reverse.

Selenium stays an optional, lazily imported dependency (it is not in
``pyproject.toml``). When it is installed, ``By``/``Keys``/``Select``/
``WebDriverWait``/``expected_conditions``/``exceptions`` exported by
the variant modules are Selenium's own objects, so ``except
exceptions.NoSuchElementException`` catches exactly what the driver
raises. When it is not installed, the modules still import (RAPIDON's
own Selenium-shaped classes stand in) and only creating a driver
raises ``ImportError`` saying to ``pip install selenium``.
"""
from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

from . import _bootstrap
from .exceptions import DriverNotFoundError
from .selenium_driver import selenium_driver

__all__ = [
    "VARIANTS",
    "find_variant_binary",
    "create_variant_driver",
    "build_variant_namespace",
]

VARIANTS = ("norender", "render")

_OTHER = {"norender": "render", "render": "norender"}


def _binary_names(variant: str) -> list[str]:
    names = [f"rapidon-driver-{variant}"]
    if sys.platform.startswith("win"):
        names.append(f"rapidon-driver-{variant}.exe")
    return names


def _is_executable(path: str) -> bool:
    return Path(path).is_file() and os.access(path, os.X_OK)


def _named_variant(path: str) -> str | None:
    """Variant a file name clearly declares, else ``None``.

    ``norender`` is checked first because it contains ``render``.
    """
    name = Path(path).name.lower()
    if "norender" in name:
        return "norender"
    if "render" in name:
        return "render"
    return None


def _check_explicit(variant: str, path: str, source: str) -> str:
    if not _is_executable(path):
        raise DriverNotFoundError(
            f"{source}={path!r} is not an executable file; point it at "
            f"the {variant} rapidon-driver binary "
            f"(rapidon-driver-{variant}) or unset it")
    named = _named_variant(path)
    if named is not None and named != variant:
        raise DriverNotFoundError(
            f"{source}={path!r} names the {named} build, but "
            f"rapidon.{variant} was imported; refusing to run the "
            f"wrong variant silently — import rapidon.{named} or "
            f"point {source} at rapidon-driver-{variant}")
    return path


def find_variant_binary(variant: str,
                        driver_path: str | os.PathLike | None = None,
                        ) -> str:
    """Resolve the ``variant`` driver binary or raise, listing searches.

    See the module docstring for the resolution order. Raises
    :class:`~rapidon.exceptions.DriverNotFoundError`; never returns
    the other variant's binary.
    """
    if variant not in VARIANTS:
        raise ValueError(f"variant must be one of {VARIANTS}, "
                         f"got {variant!r}")
    if driver_path is not None:
        return _check_explicit(variant, str(driver_path), "driver_path")

    env_name = f"RAPIDON_{variant.upper()}_DRIVER_PATH"
    env_value = os.environ.get(env_name)
    if env_value:
        return _check_explicit(variant, env_value, f"${env_name}")
    generic = os.environ.get("RAPIDON_DRIVER_PATH")
    if generic:
        return _check_explicit(variant, generic, "$RAPIDON_DRIVER_PATH")

    plat = _bootstrap.requested_platform()
    searched: list[str] = []
    # 4-5. Legacy bundled binary, then the download/self-build cache.
    bundled = _bootstrap.bundled_binary(variant, plat)
    searched.append(str(_bootstrap.package_dir() / "bin"
                        / (plat or "<unknown-platform>") / variant
                        / _bootstrap._exe_name(plat)))
    if bundled is not None:
        return str(bundled)
    searched.append(str(_bootstrap.cached_binary(variant, plat)))
    force = os.environ.get("RAPIDON_FORCE_REBUILD", "").lower() in (
        "1", "true", "yes")
    cached = _bootstrap.usable_cached_binary(variant, plat)
    if cached is not None and not force:
        return str(cached)
    # 6. Legacy layouts (host-platform files; skipped when an
    # override/marker pins a platform other than this machine's).
    host_env = {k: v for k, v in os.environ.items()
                if k != "RAPIDON_PLATFORM_OVERRIDE"}
    pinned_elsewhere = plat != _bootstrap.detect_platform(host_env)
    if not pinned_elsewhere and not force:
        package_dir = Path(__file__).resolve().parent
        checkout = package_dir.parents[1]  # repo root in a checkout
        candidates: list[str] = []
        for name in _binary_names(variant):
            candidates += [
                str(package_dir / "bin" / name),
                str(package_dir / name),
                str(Path.cwd() / name),
                str(checkout / "target" / name),
                str(checkout / "target" / "release-dist" / name),
                str(checkout / "dist-variants" / name),
            ]
        for candidate in candidates:
            searched.append(candidate)
            if _is_executable(candidate):
                return candidate
        for name in _binary_names(variant):
            searched.append(f"{name} (on PATH)")
            found = shutil.which(name)
            if found:
                return found
    # 7-8. Smart download (SHA-256 verified), then self-build
    # fallback from the embedded source (prints جاري التجميع).
    try:
        built = _bootstrap.ensure_driver_binary(variant, plat)
    except DriverNotFoundError as exc:
        raise DriverNotFoundError(
            f"{exc} (searched: " + ", ".join(searched) + ")") from exc
    if built is not None:
        return built
    searched.append(
        str(_bootstrap.embedded_source_dir())
        + " (embedded source; self-build "
        + ("disabled by $RAPIDON_NO_SELF_BUILD"
           if not _bootstrap.self_build_enabled()
           else "absent") + ")")

    raise DriverNotFoundError(
        f"no {variant} rapidon-driver binary found for "
        f"rapidon.{variant}; searched: " + ", ".join(searched) +
        f". Fix one of: set ${env_name} (or $RAPIDON_DRIVER_PATH) to "
        f"the rapidon-driver-{variant} binary, pass driver_path=..., "
        f"put rapidon-driver-{variant} on PATH or next to the "
        f"rapidon package, allow the first-run download from GitHub "
        f"Releases (unset $RAPIDON_NO_DOWNLOAD; platform "
        f"{plat!r}), reinstall rapidon (embedded source for "
        f"self-build), or build it "
        f"(norender: cargo build "
        f"--profile release-dist -p rapidon-webdriver "
        f"--no-default-features; render: same without "
        f"--no-default-features) and rename the result to "
        f"rapidon-driver-{variant}. The {_OTHER[variant]} build is "
        f"never substituted silently.")


def create_variant_driver(variant: str, *, options: Any = None,
                          driver_path: str | os.PathLike | None = None,
                          service: Any = None,
                          executable_path: str | None = None,
                          allow_private_network: bool = False,
                          startup_timeout: float = 15.0) -> Any:
    """Spawn the ``variant`` driver and return a Selenium session.

    Reuses :func:`rapidon.selenium_driver`; the returned driver also
    carries ``rapidon_variant`` and ``rapidon_driver_binary``.
    ``service=`` (Selenium ``Service``) and the legacy
    ``executable_path=`` are honoured as explicit binary paths.
    """
    try:
        import selenium  # noqa: F401
    except ImportError as exc:
        raise ImportError(
            f"rapidon.{variant} driver creation needs Selenium, "
            "which is not a RAPIDON dependency: install it with "
            "`pip install selenium` and retry") from exc
    if driver_path is None and executable_path is not None:
        driver_path = executable_path
    if driver_path is None and service is not None:
        service_path = getattr(service, "path", None)
        if service_path:
            driver_path = service_path
    binary = find_variant_binary(variant, driver_path)
    driver = selenium_driver(driver_path=binary, options=options,
                             allow_private_network=allow_private_network,
                             startup_timeout=startup_timeout)
    driver.rapidon_variant = variant
    driver.rapidon_driver_binary = binary
    return driver


def _selenium_surface() -> dict[str, Any]:
    """Selenium's own By/Keys/... when installed, else RAPIDON's."""
    try:
        from selenium.common import exceptions
        from selenium.webdriver.common.action_chains import ActionChains
        from selenium.webdriver.common.by import By
        from selenium.webdriver.common.keys import Keys
        from selenium.webdriver.support import expected_conditions
        from selenium.webdriver.support.select import Select
        from selenium.webdriver.support.ui import WebDriverWait
    except ImportError:
        from . import exceptions as rapidon_exceptions
        from .browser import ActionChains, By, Keys, Select
        from .wait import WebDriverWait, expected_conditions

        return {
            "By": By, "Keys": Keys, "Select": Select,
            "WebDriverWait": WebDriverWait,
            "expected_conditions": expected_conditions,
            "exceptions": rapidon_exceptions,
            "ActionChains": ActionChains,
            "selenium_installed": False,
        }
    return {
        "By": By, "Keys": Keys, "Select": Select,
        "WebDriverWait": WebDriverWait,
        "expected_conditions": expected_conditions,
        "exceptions": exceptions,
        "ActionChains": ActionChains,
        "selenium_installed": True,
    }


def _options_class() -> Any:
    try:
        from selenium.webdriver.chrome.options import Options
    except ImportError as exc:
        raise ImportError(
            "Options needs Selenium, which is not a RAPIDON "
            "dependency: install it with `pip install selenium` "
            "and retry") from exc
    return Options


class _WebDriverNamespace:
    """Selenium's ``webdriver`` shape, bound to one RAPIDON variant.

    ``webdriver.Rapidon()`` spawns this
    variant's driver; ``webdriver.Remote(command_executor=...)``
    connects to an already-running driver exactly like Selenium, and
    ``webdriver.Remote()`` with no executor spawns this variant.
    """

    def __init__(self, variant: str, driver_class: type) -> None:
        self._variant = variant
        self.Rapidon = driver_class

    @property
    def Options(self) -> Any:  # noqa: N802 - Selenium spelling
        return _options_class()

    def Remote(self, command_executor: Any = None, **kwargs: Any) -> Any:  # noqa: N802
        if command_executor is None:
            return create_variant_driver(self._variant, **kwargs)
        try:
            from selenium import webdriver as selenium_webdriver
        except ImportError as exc:
            raise ImportError(
                "webdriver.Remote needs Selenium, which is not a "
                "RAPIDON dependency: install it with "
                "`pip install selenium` and retry") from exc
        return selenium_webdriver.Remote(
            command_executor=command_executor, **kwargs)

    def __repr__(self) -> str:
        return f"<rapidon.{self._variant}.webdriver>"


def build_variant_namespace(variant: str) -> dict[str, Any]:
    """Build the public namespace a variant module exports."""
    if variant not in VARIANTS:
        raise ValueError(f"variant must be one of {VARIANTS}, "
                         f"got {variant!r}")

    class Driver:
        """Selenium-style driver for this variant.

        ``Driver()`` (equivalently ``webdriver.Rapidon()``) spawns the
        variant's ``rapidon-driver`` binary and returns a ready
        Selenium ``webdriver.Remote`` session; ``driver.quit()``
        deletes the session and terminates the driver process.
        Accepts ``options=`` (e.g. ``webdriver.Options()``),
        ``driver_path=``/``service=``/``executable_path=``,
        ``allow_private_network=`` (local testing; SSRF guard off)
        and ``startup_timeout=``.
        """

        def __new__(cls, **kwargs: Any) -> Any:
            return create_variant_driver(variant, **kwargs)

    Driver.__qualname__ = f"rapidon.{variant}.Driver"
    surface = _selenium_surface()
    namespace: dict[str, Any] = {
        "VARIANT": variant,
        "Driver": Driver,
        "webdriver": _WebDriverNamespace(variant, Driver),
        "By": surface["By"],
        "Keys": surface["Keys"],
        "Select": surface["Select"],
        "WebDriverWait": surface["WebDriverWait"],
        "expected_conditions": surface["expected_conditions"],
        "exceptions": surface["exceptions"],
        "ActionChains": surface["ActionChains"],
        "find_binary": lambda driver_path=None: find_variant_binary(
            variant, driver_path),
    }
    return namespace


def _module_exports(variant: str) -> list[str]:
    return ["VARIANT", "Driver", "webdriver", "By", "Keys", "Select",
            "WebDriverWait", "expected_conditions", "exceptions",
            "ActionChains", "Options", "find_binary"]


def populate_module(module: ModuleType, variant: str) -> None:
    """Fill a variant module's namespace (used by norender/render)."""
    namespace = build_variant_namespace(variant)
    module.__dict__.update(namespace)

    def __getattr__(name: str) -> Any:  # PEP 562 lazy Options
        if name == "Options":
            return _options_class()
        raise AttributeError(
            f"module {module.__name__!r} has no attribute {name!r}")

    module.__dict__["__getattr__"] = __getattr__
    module.__dict__["__all__"] = _module_exports(variant)
