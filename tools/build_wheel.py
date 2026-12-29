#!/usr/bin/env python3
"""Build the RAPIDON wheels (all ``py3-none-any``, same version).

PyPI set (``--mode pypi``, the 2027.1.0.1 smart-download design —
no driver binaries inside any wheel, every file far under PyPI's
100 MB limit):

* ``rapidon`` — light SDK + embedded Rust source (self-build
  fallback ``جاري التجميع``) + the embedded GitHub Release manifest
  (``rapidon/_manifest.py``). First run downloads the platform
  driver archive from GitHub Releases and verifies its SHA-256.
  Extras ``rapidon[android]`` / ``[windows]`` / ``[linux-arm64]`` /
  ``[linux-x86_64]`` / ``[macos]`` each pull one marker package.
* ``rapidon-bin-<platform>`` x5 — tiny marker packages (no binary):
  installing one pins first-run download to that platform. The
  download happens at first run, not during ``pip install`` (pip
  offers no post-install hook for this — a real pip constraint).

Legacy modes (kept for the offline GitHub tarball set, NOT for
PyPI): ``full`` = one universal wheel with every platform's
binaries + source; ``core``/``bin``/``all`` = the earlier
rapidon-core + per-platform binary wheels.

Inputs (defaults relative to the repo root, i.e. this file's parent's
parent):

* SDK: ``python/rapidon/`` (+ ``python/USAGE.md``, ``python/README.md``
  as the long description, version from ``python/pyproject.toml``)
* binaries: ``release-2026-12-28/staging/<platform>/<variant>/``
  (override with ``--staging``)
* source: repo root ``Cargo.toml``/``Cargo.lock``/``crates/``/
  ``vendor/``/``cpp/``/``LICENSES``/``NOTICE``

Stdlib only — no maturin, no setuptools, no network. The wheel is
assembled in a staging tree first (``python/build/wheel-stage`` by
default, ``--keep-stage`` to inspect it) so what is zipped is exactly
what was verified.

Completeness is enforced: ``--mode pypi`` refuses unless
``python/rapidon/_manifest.py`` carries a SHA-256 for every
platform (run ``tools/build_release_assets.py`` first); the legacy
binary modes refuse unless every platform x variant binary exists
in staging. ``--allow-missing`` is for trial builds only; it prints
a loud TRIAL warning and writes to ``dist-trial/`` so a partial
wheel can never be mistaken for the release.

Usage:
    python3 tools/build_wheel.py --mode pypi --out DIR   # PyPI set
    python3 tools/build_wheel.py                 # full, strict
    python3 tools/build_wheel.py --mode all      # full+core+5x bin
    python3 tools/build_wheel.py --mode core
    python3 tools/build_wheel.py --mode bin --platform android
    python3 tools/build_wheel.py --allow-missing # trial
    python3 tools/build_wheel.py --staging DIR --out DIR
"""
from __future__ import annotations

import argparse
import base64
import csv
import hashlib
import io
import re
import shutil
import sys
import zipfile
from pathlib import Path

PLATFORMS = ("android", "linux-arm64", "linux-x86_64", "macos",
             "windows")
VARIANTS = ("render", "norender")

# Directories/files never copied into the embedded source tree.
SOURCE_IGNORE = shutil.ignore_patterns(
    "target", ".git", "__pycache__", "*.pyc", ".DS_Store")
# Top-level repo entries that make up the buildable source. The
# python-native member is dropped from the copied workspace (the
# driver build does not need the PyO3 crate, and its absence keeps
# the embedded source small); build_wheel patches the copied
# Cargo.toml members list accordingly.
SOURCE_ENTRIES = ("Cargo.toml", "Cargo.lock", "crates", "vendor",
                  "cpp", "LICENSES", "NOTICE")


def exe_name(platform: str) -> str:
    return "rapidon-driver.exe" if platform == "windows" \
        else "rapidon-driver"


def read_version(pyproject: Path) -> str:
    match = re.search(r'^version\s*=\s*"([^"]+)"',
                      pyproject.read_text(encoding="utf-8"),
                      re.MULTILINE)
    if not match:
        raise SystemExit(f"no version in {pyproject}")
    return match.group(1)


def tree_size(path: Path) -> int:
    return sum(f.stat().st_size for f in path.rglob("*") if f.is_file())


def stage_sdk(repo: Path, stage_pkg: Path) -> None:
    src = repo / "python" / "rapidon"
    stage_pkg.mkdir(parents=True, exist_ok=True)
    for item in sorted(src.iterdir()):
        if item.is_file() and item.suffix in (".py", ".pyi") or \
                item.name == "py.typed":
            shutil.copy2(item, stage_pkg / item.name)
    usage = repo / "python" / "USAGE.md"
    if usage.is_file():
        shutil.copy2(usage, stage_pkg / "USAGE.md")


def stage_binaries(staging: Path, stage_pkg: Path,
                   allow_missing: bool) -> list[str]:
    missing: list[str] = []
    for platform in PLATFORMS:
        for variant in VARIANTS:
            name = exe_name(platform)
            src = staging / platform / variant / name
            if not src.is_file():
                missing.append(f"{platform}/{variant}/{name}")
                continue
            dest = stage_pkg / "bin" / platform / variant / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dest)
            if platform != "windows":
                dest.chmod(0o755)
    if missing and not allow_missing:
        raise SystemExit(
            "refusing to build an incomplete wheel; missing staged "
            "binaries:\n  " + "\n  ".join(missing)
            + f"\n(expected under {staging}/<platform>/<variant>/; "
              "use --allow-missing for a trial build only)")
    return missing


def stage_source(repo: Path, stage_pkg: Path) -> Path:
    dest_root = stage_pkg / "other" / "source_code"
    dest_root.mkdir(parents=True)
    for entry in SOURCE_ENTRIES:
        src = repo / entry
        if not src.exists():
            print(f"warning: source entry {entry} absent, skipped",
                  file=sys.stderr)
            continue
        if src.is_dir():
            shutil.copytree(src, dest_root / entry,
                            ignore=SOURCE_IGNORE)
        else:
            shutil.copy2(src, dest_root / entry)
    # Prune vendored non-build material (sponsor images, docs,
    # repro fixtures): the embedded source must build the driver,
    # nothing more. Verified by the self-build test in
    # docs/packaging-library.md.
    for rel in ("vendor/obscura/assets", "vendor/obscura/docs",
                "vendor/obscura/skills", "vendor/obscura/scoop",
                "vendor/obscura/render-repros",
                "vendor/obscura/scripts", "vendor/obscura/tools"):
        pruned = dest_root / rel
        if pruned.is_dir():
            shutil.rmtree(pruned)
    # The copied workspace must not reference the python-native
    # member, which is not embedded (driver build does not need it).
    cargo_toml = dest_root / "Cargo.toml"
    text = cargo_toml.read_text(encoding="utf-8")
    patched = re.sub(r'\s*"python-native",', "", text)
    if patched != text:
        cargo_toml.write_text(patched, encoding="utf-8")
    return dest_root


def record_hash(data: bytes) -> str:
    digest = hashlib.sha256(data).digest()
    return "sha256=" + base64.urlsafe_b64encode(digest).rstrip(
        b"=").decode("ascii")


def write_wheel(stage: Path, out: Path, version: str,
                readme: str, dist_name: str = "rapidon",
                summary: str | None = None,
                extra_metadata: str = "",
                top_level: str = "rapidon") -> Path:
    dist_info = f"{dist_name.replace('-', '_')}-{version}.dist-info"
    hashtags = ("\n\n---\n\n#webdriver #headless-browser "
                "#browser-automation #selenium-alternative #cdp "
                "#bidi #rust #python #rapidon\n")
    if "#rapidon" not in readme:
        readme = readme.rstrip("\n") + "\n" + hashtags
    metadata = (
        "Metadata-Version: 2.1\n"
        f"Name: {dist_name}\n"
        f"Version: {version}\n"
        "Summary: " + (summary or
        "RAPIDON: native headless browser + own W3C "
        "WebDriver driver + HTTP automation. Selenium-shaped API "
        "(from rapidon.norender import webdriver, By), no "
        "ChromeDriver, no external Chromium, no Node at runtime.")
        + "\n"
        "Author: AhmedAlhrrani\n"
        "License: Apache-2.0\n"
        "Keywords: webdriver, headless-browser, "
        "browser-automation, selenium-alternative, cdp, bidi, "
        "rust, python, headless, automation\n"
        "Requires-Python: >=3.9\n"
        "Project-URL: Homepage, https://github.com/Gisnsl/rapidon\n"
        "Project-URL: Repository, https://github.com/Gisnsl/rapidon\n"
        "Project-URL: Developer, https://t.me/maho_s9\n"
        + extra_metadata +
        "Description-Content-Type: text/markdown\n"
        "\n" + readme)
    wheel_meta = (
        "Wheel-Version: 1.0\n"
        "Generator: rapidon tools/build_wheel.py\n"
        "Root-Is-Purelib: true\n"
        "Tag: py3-none-any\n")
    files = sorted(p for p in stage.rglob("*") if p.is_file())
    out.mkdir(parents=True, exist_ok=True)
    wheel_path = out / f"{dist_name.replace(chr(45), chr(95))}-{version}-py3-none-any.whl"
    records: list[tuple[str, str, str]] = []
    with zipfile.ZipFile(wheel_path, "w", zipfile.ZIP_DEFLATED,
                         compresslevel=9) as zf:
        for path in files:
            arcname = path.relative_to(stage).as_posix()
            data = path.read_bytes()
            info = zipfile.ZipInfo(arcname)
            info.create_system = 3  # Unix: external_attr mode counts
            info.compress_type = zipfile.ZIP_DEFLATED
            # Preserve the executable bit on driver binaries.
            mode = 0o755 if "/bin/" in f"/{arcname}" else 0o644
            info.external_attr = mode << 16
            zf.writestr(info, data)
            records.append((arcname, record_hash(data),
                            str(len(data))))
        for arcname, text in (
                (f"{dist_info}/METADATA", metadata),
                (f"{dist_info}/WHEEL", wheel_meta),
                (f"{dist_info}/top_level.txt", top_level + "\n")):
            data = text.encode("utf-8")
            zf.writestr(arcname, data)
            records.append((arcname, record_hash(data),
                            str(len(data))))
        buffer = io.StringIO()
        writer = csv.writer(buffer, lineterminator="\n")
        for row in records:
            writer.writerow(row)
        writer.writerow((f"{dist_info}/RECORD", "", ""))
        zf.writestr(f"{dist_info}/RECORD",
                    buffer.getvalue().encode("utf-8"))
    return wheel_path


def _report(stage_pkg: Path, wheel: Path, missing: list[str]) -> None:
    bin_dir = stage_pkg / "bin"
    other_dir = stage_pkg / "other"
    bin_size = tree_size(bin_dir) if bin_dir.exists() else 0
    source_size = tree_size(other_dir) if other_dir.exists() else 0
    sdk_size = tree_size(stage_pkg) - bin_size - source_size
    print(f"wheel: {wheel} ({wheel.stat().st_size} bytes)")
    if sdk_size:
        print(f"  SDK (rapidon/*.py + USAGE.md): {sdk_size} bytes "
              "uncompressed")
    if bin_size:
        print(f"  binaries (rapidon/bin):        {bin_size} bytes "
              "uncompressed")
        for platform in PLATFORMS:
            for variant in VARIANTS:
                binary = bin_dir / platform / variant \
                    / exe_name(platform)
                if binary.is_file():
                    print(f"    {platform}/{variant}: "
                          f"{binary.stat().st_size} bytes")
    if source_size:
        print(f"  embedded source (rapidon/other/source_code): "
              f"{source_size} bytes uncompressed")
    if missing:
        print("TRIAL BUILD \u2014 missing binaries (NOT a release): "
              + ", ".join(missing))


def _fresh_stage(repo: Path, name: str) -> Path:
    stage = repo / "python" / "build" / f"wheel-stage-{name}"
    if stage.exists():
        shutil.rmtree(stage)
    (stage / "rapidon").mkdir(parents=True)
    return stage


def build_full(repo: Path, staging: Path, out: Path, version: str,
               readme: str, allow_missing: bool,
               keep_stage: bool) -> Path:
    """rapidon: SDK + ALL platform binaries + embedded source."""
    stage = _fresh_stage(repo, "full")
    stage_pkg = stage / "rapidon"
    stage_sdk(repo, stage_pkg)
    missing = stage_binaries(staging, stage_pkg, allow_missing)
    stage_source(repo, stage_pkg)
    wheel = write_wheel(stage, out, version, readme)
    _report(stage_pkg, wheel, missing)
    if not keep_stage:
        shutil.rmtree(stage)
    return wheel


def build_core(repo: Path, out: Path, version: str, readme: str,
               keep_stage: bool) -> Path:
    """rapidon-core: SDK + embedded source, NO binaries.

    Extras pull one rapidon-bin-<platform> package each. Provides
    the same ``rapidon`` package as the full wheel \u2014 install one
    of rapidon / rapidon-core, never both.
    """
    stage = _fresh_stage(repo, "core")
    stage_pkg = stage / "rapidon"
    stage_sdk(repo, stage_pkg)
    stage_source(repo, stage_pkg)
    extras = "".join(
        f"Provides-Extra: {platform}\n"
        f"Requires-Dist: rapidon-bin-{platform}=={version}; "
        f'extra == "{platform}"\n'
        for platform in PLATFORMS)
    wheel = write_wheel(
        stage, out, version, readme, dist_name="rapidon-core",
        summary="RAPIDON core (light): SDK + embedded source + "
                "self-build; add one platform extra, e.g. "
                "pip install \"rapidon-core[android]\". For "
                "everything in one wheel: pip install rapidon.",
        extra_metadata=extras)
    _report(stage_pkg, wheel, [])
    if not keep_stage:
        shutil.rmtree(stage)
    return wheel


def build_bin(repo: Path, staging: Path, out: Path, version: str,
              platform: str, allow_missing: bool,
              keep_stage: bool) -> Path:
    """rapidon-bin-<platform>: only that platform's two drivers.

    Files land in ``rapidon/bin/<platform>/...`` inside
    site-packages, merging with rapidon-core's ``rapidon`` package
    (this wheel deliberately ships no ``__init__.py``).
    """
    stage = _fresh_stage(repo, f"bin-{platform}")
    stage_pkg = stage / "rapidon"
    missing: list[str] = []
    for variant in VARIANTS:
        name = exe_name(platform)
        src = staging / platform / variant / name
        if not src.is_file():
            missing.append(f"{platform}/{variant}/{name}")
            continue
        dest = stage_pkg / "bin" / platform / variant / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dest)
        if platform != "windows":
            dest.chmod(0o755)
    if missing and not allow_missing:
        raise SystemExit(
            f"refusing to build rapidon-bin-{platform}; missing: "
            + ", ".join(missing)
            + " (use --allow-missing for a trial build only)")
    readme = (
        f"# rapidon-bin-{platform}\n\nPrebuilt RAPIDON driver "
        f"binaries (render + norender) for {platform}. Install via "
        f"the extra: `pip install \"rapidon-core[{platform}]\"`. "
        "For every platform in one wheel: `pip install rapidon`.\n\n"
        "Developer: AhmedAlhrrani \u2014 https://t.me/maho_s9\n")
    wheel = write_wheel(
        stage, out, version, readme,
        dist_name=f"rapidon-bin-{platform}",
        summary=f"RAPIDON prebuilt driver binaries for {platform} "
                f"(render + norender); use via "
                f'rapidon-core[{platform}].')
    _report(stage_pkg, wheel, missing)
    if not keep_stage:
        shutil.rmtree(stage)
    return wheel


def load_manifest(repo: Path, version: str) -> dict:
    """Embedded release manifest; refuse an incomplete one."""
    path = repo / "python" / "rapidon" / "_manifest.py"
    if not path.is_file():
        raise SystemExit(
            f"missing {path}; run tools/build_release_assets.py "
            "first (it builds the GitHub archives + manifest)")
    namespace: dict = {}
    exec(compile(path.read_text(encoding="utf-8"), str(path), "exec"),
         namespace)
    # Manifest VERSION is the GitHub *asset* release the driver
    # archives come from; a corrective package release (e.g.
    # 2027.1.0.2/.3, SDK-only fixes) legitimately reuses the
    # 2027.1.0.1 assets, so it need not equal the package version.
    if not namespace.get("VERSION"):
        raise SystemExit(
            "manifest has no VERSION; rebuild release assets")
    assets = namespace.get("ASSETS") or {}
    missing = [p for p in PLATFORMS
               if not (assets.get(p) or {}).get("sha256")]
    if missing:
        raise SystemExit(
            "manifest has no SHA-256 for: " + ", ".join(missing)
            + "; run tools/build_release_assets.py")
    return namespace


def build_pypi_rapidon(repo: Path, out: Path, version: str,
                       readme: str, keep_stage: bool) -> Path:
    """rapidon (PyPI): light SDK + embedded source, NO binaries.

    First run downloads the platform driver from GitHub Releases
    (SHA-256 verified against rapidon/_manifest.py). Extras pull
    the rapidon-bin-<platform> marker packages.
    """
    load_manifest(repo, version)
    stage = _fresh_stage(repo, "pypi")
    stage_pkg = stage / "rapidon"
    stage_sdk(repo, stage_pkg)
    if not (stage_pkg / "_manifest.py").is_file():
        raise SystemExit("staged SDK lacks _manifest.py")
    stage_source(repo, stage_pkg)
    extras = "".join(
        f"Provides-Extra: {platform}\n"
        f"Requires-Dist: rapidon-bin-{platform}=={version}; "
        f'extra == "{platform}"\n'
        for platform in PLATFORMS)
    wheel = write_wheel(
        stage, out, version, readme,
        summary="RAPIDON: native headless browser + own W3C "
                "WebDriver driver + HTTP automation. Light wheel: "
                "first run downloads the platform driver from "
                "GitHub Releases (SHA-256 verified). Selenium-shaped "
                "API (from rapidon.norender import webdriver, By).",
        extra_metadata=extras)
    _report(stage_pkg, wheel, [])
    if not keep_stage:
        shutil.rmtree(stage)
    return wheel


def build_marker(repo: Path, out: Path, version: str,
                 platform: str, keep_stage: bool) -> Path:
    """rapidon-bin-<platform>: tiny marker, NO binary inside.

    Installing it (via ``pip install "rapidon[<platform>]"``) pins
    RAPIDON's first-run download to exactly this platform's GitHub
    Release archive, SHA-256 verified. The download happens at
    first run, not during pip install (pip has no post-install
    hook a package may use for this).
    """
    manifest = load_manifest(repo, version)
    entry = manifest["ASSETS"][platform]
    module = "rapidon_bin_" + platform.replace("-", "_")
    stage = repo / "python" / "build" / f"wheel-stage-marker-{platform}"
    if stage.exists():
        shutil.rmtree(stage)
    pkg = stage / module
    pkg.mkdir(parents=True)
    (pkg / "__init__.py").write_text(
        f'"""Marker package pinning RAPIDON to the {platform} driver.\n'
        "\n"
        "Contains NO binary. On first run RAPIDON downloads\n"
        f"{entry['file']} from GitHub Releases, verifies its\n"
        "SHA-256 against the manifest embedded in the rapidon\n"
        "wheel, and caches it under ~/.cache/rapidon. The download\n"
        "happens at first run, not during pip install (pip offers\n"
        "no post-install hook for this).\n"
        '"""\n'
        "\n"
        f'PLATFORM = "{platform}"\n'
        f'VERSION = "{version}"\n'
        f'ASSET_FILE = "{entry["file"]}"\n'
        f'ASSET_URL = "{entry["url"]}"\n'
        f'ASSET_SHA256 = "{entry["sha256"]}"\n'
        f'ASSET_SIZE = {entry["size"]}\n',
        encoding="utf-8")
    (pkg / "py.typed").write_text("", encoding="utf-8")
    readme = (
        f"# rapidon-bin-{platform}\n\n"
        f"Marker package for RAPIDON's **{platform}** driver. "
        "It contains **no binary** — install it through the extra:\n\n"
        f"```bash\npip install \"rapidon[{platform}]\"\n```\n\n"
        "On **first run** (not during `pip install` — pip has no "
        "post-install hook a package may use for this), RAPIDON "
        f"downloads `{entry['file']}` "
        f"({entry['size'] / 1e6:.0f} MB) from "
        f"[GitHub Releases]({entry['url']}), verifies its SHA-256 "
        f"(`{entry['sha256']}`), and caches the render + norender "
        "drivers under `~/.cache/rapidon`. An archive whose hash "
        "does not match is deleted and never executed; RAPIDON "
        "then falls back to building from the source embedded in "
        "the `rapidon` wheel.\n\n"
        "Plain `pip install rapidon` (no extra) auto-detects the "
        "platform instead.\n\n"
        "Developer: AhmedAlhrrani — https://t.me/maho_s9\n")
    wheel = write_wheel(
        stage, out, version, readme,
        dist_name=f"rapidon-bin-{platform}",
        summary=f"RAPIDON {platform} driver marker (no binary): "
                f'pip install "rapidon[{platform}]" pins the '
                "first-run, SHA-256-verified driver download to "
                f"{platform}.",
        top_level=module)
    print(f"wheel: {wheel} ({wheel.stat().st_size} bytes) "
          f"[marker, no binary]")
    if not keep_stage:
        shutil.rmtree(stage)
    return wheel


def main(argv: list[str] | None = None) -> int:
    repo = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode", choices=("pypi", "marker", "full", "core", "bin",
                           "all"),
        default="pypi",
        help="pypi=light rapidon + 5 marker wheels (PyPI set, "
             "default), marker=one rapidon-bin-<platform> marker, "
             "full/core/bin/all=legacy binary wheels (offline set)")
    parser.add_argument("--platform", choices=PLATFORMS,
                        help="platform for --mode bin")
    parser.add_argument(
        "--staging", type=Path,
        default=repo / "release-2026-12-28" / "staging",
        help="staged binaries root (<platform>/<variant>/...)")
    parser.add_argument("--out", type=Path, default=None,
                        help="output dir (default python/dist, or "
                             "python/dist-trial with --allow-missing)")
    parser.add_argument("--allow-missing", action="store_true",
                        help="TRIAL build: tolerate missing platform "
                             "binaries (never for release)")
    parser.add_argument("--keep-stage", action="store_true",
                        help="keep python/build/wheel-stage-* for "
                             "inspection")
    args = parser.parse_args(argv)
    if args.mode in ("bin", "marker") and not args.platform:
        parser.error(f"--mode {args.mode} needs --platform")

    version = read_version(repo / "python" / "pyproject.toml")
    out = args.out or (repo / "python"
                       / ("dist-trial" if args.allow_missing
                          else "dist"))
    readme = (repo / "python" / "README.md").read_text(
        encoding="utf-8")

    # Keep python/assets in sync with the canonical repo assets/.
    assets = repo / "assets"
    if assets.is_dir():
        dest = repo / "python" / "assets"
        dest.mkdir(exist_ok=True)
        for item in assets.iterdir():
            if item.is_file():
                shutil.copy2(item, dest / item.name)

    if args.mode == "pypi":
        build_pypi_rapidon(repo, out, version, readme,
                           args.keep_stage)
        for platform in PLATFORMS:
            build_marker(repo, out, version, platform,
                         args.keep_stage)
    if args.mode == "marker":
        build_marker(repo, out, version, args.platform,
                     args.keep_stage)
    if args.mode in ("full", "all"):
        build_full(repo, args.staging, out, version, readme,
                   args.allow_missing, args.keep_stage)
    if args.mode in ("core", "all"):
        build_core(repo, out, version, readme, args.keep_stage)
    if args.mode == "bin":
        build_bin(repo, args.staging, out, version, args.platform,
                  args.allow_missing, args.keep_stage)
    if args.mode == "all":
        for platform in PLATFORMS:
            build_bin(repo, args.staging, out, version, platform,
                      args.allow_missing, args.keep_stage)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
