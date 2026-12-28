"""RAPIDON render, used exactly like Selenium.

    from rapidon.render import webdriver, By, Keys, Select
    from rapidon.render import WebDriverWait, expected_conditions as EC

    driver = webdriver.Rapidon()   # or Driver()
    driver.get("https://example.com")
    driver.save_screenshot("page.png")     # render build only
    pdf = driver.print_page()              # render build only
    driver.quit()

Importing this module selects the **render** driver binary
(``rapidon-driver-render``) with screenshot/print. The same script
against ``rapidon.norender`` runs the smaller, faster build; only the
import line differs.

Binary resolution (first hit wins, explicit-but-invalid is an error,
never a silent fallthrough to the norender build): ``driver_path=``
argument, ``$RAPIDON_RENDER_DRIVER_PATH``, ``$RAPIDON_DRIVER_PATH``,
cached downloaded/self-built binary, legacy
``rapidon-driver-render`` on ``PATH`` / ``./`` / checkout
``target/...``, then first-run download of the platform archive
from GitHub Releases (SHA-256 verified, cached in
``~/.cache/rapidon``; ``pip install "rapidon[<platform>]"`` pins the
platform), then the embedded-source self-build fallback. See
``rapidon._bootstrap`` / ``USAGE.md``.

Needs ``pip install selenium`` to create a driver (Selenium is not a
RAPIDON dependency); importing this module works without it. For
loopback/private test servers pass
``webdriver.Rapidon(allow_private_network=True)``.
"""
import sys as _sys

from ._variant import populate_module as _populate_module

_populate_module(_sys.modules[__name__], "render")
