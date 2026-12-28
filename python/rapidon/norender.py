"""RAPIDON norender, used exactly like Selenium.

    from rapidon.norender import webdriver, By, Keys, Select
    from rapidon.norender import WebDriverWait, expected_conditions as EC

    driver = webdriver.Rapidon()   # or Driver()
    driver.get("https://example.com")
    box = WebDriverWait(driver, 10).until(
        EC.presence_of_element_located((By.ID, "q")))
    box.send_keys("rapidon", Keys.ENTER)
    driver.quit()

Importing this module selects the small, fast **norender** driver
binary (``rapidon-driver-norender``): everything except
screenshot/print, which the driver refuses honestly with
``unsupported operation``. For screenshots/PDF change only the import
to ``rapidon.render`` — no other line changes.

Binary resolution (first hit wins, explicit-but-invalid is an error,
never a silent fallthrough to the render build): ``driver_path=``
argument, ``$RAPIDON_NORENDER_DRIVER_PATH``, ``$RAPIDON_DRIVER_PATH``,
cached downloaded/self-built binary, legacy
``rapidon-driver-norender`` on ``PATH`` / ``./`` / checkout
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

_populate_module(_sys.modules[__name__], "norender")
