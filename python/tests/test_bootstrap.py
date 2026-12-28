"""rapidon._bootstrap: platform detection, bundled lookup, self-build.

Self-build is tested with a fake cargo script (real subprocess, real
files) so the logic — copy source to cache, invoke cargo with the
right arguments, cache the result, reuse it — is proven without a
multi-minute Rust build. The real end-to-end self-build from the
embedded source is measured in docs/packaging-library.md.
"""
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import rapidon  # noqa: E402
from rapidon import _bootstrap, _variant  # noqa: E402


class DetectPlatformTest(unittest.TestCase):
    def test_matrix(self):
        cases = [
            (({}, "win32", "AMD64"), "windows"),
            (({}, "win32", "ARM64"), "windows"),
            (({}, "darwin", "arm64"), "macos"),
            (({}, "darwin", "x86_64"), "macos"),
            (({}, "android", "aarch64"), "android"),
            (({"ANDROID_ROOT": "/system"}, "linux", "aarch64"),
             "android"),
            (({"PREFIX": "/data/data/com.termux/files/usr"},
              "linux", "aarch64"), "android"),
            (({}, "linux", "aarch64"), "linux-arm64"),
            (({}, "linux", "arm64"), "linux-arm64"),
            (({}, "linux", "x86_64"), "linux-x86_64"),
            (({}, "linux", "riscv64"), None),
            (({}, "freebsd14", "x86_64"), None),
            (({"RAPIDON_PLATFORM_OVERRIDE": "test-unknown"},
              "linux", "x86_64"), "test-unknown"),
        ]
        for args, expected in cases:
            with self.subTest(args=args):
                self.assertEqual(
                    _bootstrap.detect_platform(*args), expected)

    def test_cache_dir_env(self):
        self.assertEqual(
            _bootstrap.cache_dir({"RAPIDON_CACHE_DIR": "/tmp/rc"}),
            Path("/tmp/rc"))
        self.assertTrue(str(_bootstrap.cache_dir({}))
                        .endswith(".cache/rapidon")
                        or "rapidon" in str(_bootstrap.cache_dir({})))


class BundledLookupTest(unittest.TestCase):
    def test_bundled_path_shape(self):
        with tempfile.TemporaryDirectory() as tmp:
            pkg = Path(tmp)
            binary = (pkg / "bin" / "linux-arm64" / "norender"
                      / "rapidon-driver")
            binary.parent.mkdir(parents=True)
            binary.write_text("#!/bin/sh\n")
            binary.chmod(0o755)
            with mock.patch.object(_bootstrap, "package_dir",
                                   return_value=pkg):
                self.assertEqual(
                    _bootstrap.bundled_binary("norender",
                                              "linux-arm64"),
                    binary)
                # The other variant is never substituted.
                self.assertIsNone(
                    _bootstrap.bundled_binary("render",
                                              "linux-arm64"))
                self.assertIsNone(
                    _bootstrap.bundled_binary("norender", "macos"))
                self.assertIsNone(
                    _bootstrap.bundled_binary("norender", None))


class EnsureExecutableTest(unittest.TestCase):
    def test_chmod_restores_pip_stripped_bit(self):
        # pip installs package data mode 0644; the bundled driver
        # must become executable again on first lookup.
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "rapidon-driver"
            binary.write_text("#!/bin/sh\n")
            binary.chmod(0o644)
            self.assertFalse(os.access(binary, os.X_OK))
            self.assertTrue(_bootstrap.ensure_executable(binary))
            self.assertTrue(os.access(binary, os.X_OK))
            self.assertFalse(
                _bootstrap.ensure_executable(Path(tmp) / "nope"))


class SelfBuildLogicTest(unittest.TestCase):
    def _fake_tree(self, tmp: str):
        """Embedded source + fake cargo that emits a driver."""
        root = Path(tmp)
        source = root / "pkg" / "other" / "source_code"
        source.mkdir(parents=True)
        (source / "Cargo.toml").write_text("[workspace]\n")
        fake_bin = root / "fakebin"
        fake_bin.mkdir()
        cargo = fake_bin / "cargo"
        cargo.write_text(
            "#!/bin/sh\n"
            'echo "fake cargo: $@" >> "$FAKE_CARGO_LOG"\n'
            'mkdir -p "$CARGO_TARGET_DIR/release-dist"\n'
            'printf "#!/bin/sh\\necho built-driver\\n" '
            '> "$CARGO_TARGET_DIR/release-dist/rapidon-driver"\n'
            'chmod +x "$CARGO_TARGET_DIR/release-dist/rapidon-driver"\n')
        cargo.chmod(0o755)
        env = {
            "PATH": f"{fake_bin}:{os.environ['PATH']}",
            "RAPIDON_CACHE_DIR": str(root / "cache"),
            "RAPIDON_PLATFORM_OVERRIDE": "test-unknown",
            "FAKE_CARGO_LOG": str(root / "cargo.log"),
            "HOME": str(root),
        }
        return root, source, env

    def test_build_caches_and_reuses(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, source, env = self._fake_tree(tmp)
            with mock.patch.object(
                    _bootstrap, "embedded_source_dir",
                    return_value=source):
                built = _bootstrap.build_driver_from_source(
                    "norender", env=env)
                self.assertTrue(Path(built).is_file())
                self.assertTrue(os.access(built, os.X_OK))
                self.assertIn("test-unknown", built)
                log = (root / "cargo.log").read_text()
                self.assertIn(
                    "build --profile release-dist "
                    "-p rapidon-webdriver --no-default-features", log)
                # Source was copied into the cache.
                self.assertTrue(
                    (root / "cache" / "source_code"
                     / "Cargo.toml").is_file())
                # Second call reuses the cache: no new cargo run.
                again = _bootstrap.build_driver_from_source(
                    "norender", env=env)
                self.assertEqual(again, built)
                self.assertEqual(
                    (root / "cargo.log").read_text(), log)
                # Render build omits --no-default-features.
                _bootstrap.build_driver_from_source("render",
                                                    env=env)
                render_log = (root / "cargo.log").read_text()
                self.assertIn("-p rapidon-webdriver\n",
                              render_log + "\n")

    def test_no_self_build_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            _root, source, env = self._fake_tree(tmp)
            env["RAPIDON_NO_SELF_BUILD"] = "1"
            with mock.patch.object(
                    _bootstrap, "embedded_source_dir",
                    return_value=source), \
                    mock.patch.object(
                        _bootstrap, "package_dir",
                        return_value=Path(tmp) / "pkg"):
                self.assertIsNone(
                    _bootstrap.ensure_driver_binary("norender",
                                                    env=env))

    def test_variant_resolution_uses_self_build(self):
        # Override platform with no bundled binary -> self-build,
        # never the other variant, never a legacy host binary.
        with tempfile.TemporaryDirectory() as tmp:
            _root, source, env = self._fake_tree(tmp)
            clean_env = {k: v for k, v in os.environ.items()
                         if not k.startswith("RAPIDON_")}
            clean_env.update(env)
            with mock.patch.dict(os.environ, clean_env,
                                 clear=True), \
                    mock.patch.object(
                        _bootstrap, "embedded_source_dir",
                        return_value=source), \
                    mock.patch.object(
                        _bootstrap, "package_dir",
                        return_value=Path(tmp) / "pkg"):
                found = _variant.find_variant_binary("norender")
            self.assertIn("test-unknown", found)
            self.assertIn("norender", found)

    def test_explicit_paths_still_win(self):
        with tempfile.TemporaryDirectory() as tmp:
            explicit = Path(tmp) / "rapidon-driver-norender"
            explicit.write_text("#!/bin/sh\n")
            explicit.chmod(explicit.stat().st_mode | stat.S_IXUSR)
            env = {"RAPIDON_PLATFORM_OVERRIDE": "test-unknown",
                   "RAPIDON_NORENDER_DRIVER_PATH": str(explicit)}
            with mock.patch.dict(os.environ, env, clear=False):
                self.assertEqual(
                    _variant.find_variant_binary("norender"),
                    str(explicit))
            # Wrong-variant explicit path is refused, not swapped.
            with self.assertRaises(rapidon.DriverNotFoundError):
                _variant.find_variant_binary(
                    "render", driver_path=str(explicit))


class SmartDownloadTest(unittest.TestCase):
    """First-run download: SHA-256 gate, cache, marker, fallback."""

    def _archive(self, root: Path, corrupt: bool = False):
        import hashlib
        import io
        import tarfile

        archive = root / "rapidon-linux-x86_64.tar.xz"
        with tarfile.open(archive, "w:xz") as tar:
            for variant in ("render", "norender"):
                data = f"#!/bin/sh\necho {variant}-driver\n".encode()
                info = tarfile.TarInfo(f"{variant}/rapidon-driver")
                info.size = len(data)
                info.mode = 0o755
                tar.addfile(info, io.BytesIO(data))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        if corrupt:
            digest = "0" * 64
        assets = {"linux-x86_64": {
            "file": archive.name,
            "url": "https://example.invalid/" + archive.name,
            "sha256": digest,
            "size": archive.stat().st_size,
        }}
        env = {
            "RAPIDON_CACHE_DIR": str(root / "cache"),
            "RAPIDON_PLATFORM_OVERRIDE": "linux-x86_64",
            "RAPIDON_DOWNLOAD_BASE_URL": root.as_uri() + "/",
            "HOME": str(root),
        }
        return archive, assets, env

    def test_download_verifies_caches_and_reuses(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive, assets, env = self._archive(root)
            with mock.patch.object(_bootstrap, "_ASSETS", assets):
                found = _bootstrap.download_driver(
                    "norender", env=env)
                self.assertTrue(Path(found).is_file())
                self.assertTrue(os.access(found, os.X_OK))
                self.assertIn("linux-x86_64/norender", found)
                # Both variants cached + stamp written.
                render = Path(found).parent.parent / "render" \
                    / "rapidon-driver"
                self.assertTrue(render.is_file())
                stamp = (root / "cache" / "bin" / "linux-x86_64"
                         / ".rapidon-download.json")
                self.assertIn(assets["linux-x86_64"]["sha256"],
                              stamp.read_text())
                # Reuse: source gone, still resolves from cache.
                archive.unlink()
                again = _bootstrap.ensure_driver_binary(
                    "render", env=env)
                self.assertEqual(again, str(render))

    def test_hash_mismatch_never_executes_and_falls_back(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _archive, assets, env = self._archive(root, corrupt=True)
            with mock.patch.object(_bootstrap, "_ASSETS", assets):
                with self.assertRaises(
                        rapidon.DriverNotFoundError) as ctx:
                    _bootstrap.download_driver("norender", env=env)
                self.assertIn("SHA-256 mismatch", str(ctx.exception))
                self.assertIn("NOT executed", str(ctx.exception))
                cached = _bootstrap.cached_binary(
                    "norender", "linux-x86_64", env)
                self.assertFalse(cached.exists())
                # ensure(): download fails -> self-build fallback.
                source = root / "pkg" / "other" / "source_code"
                source.mkdir(parents=True)
                (source / "Cargo.toml").write_text("[workspace]\n")
                fake_bin = root / "fakebin"
                fake_bin.mkdir()
                cargo = fake_bin / "cargo"
                cargo.write_text(
                    "#!/bin/sh\n"
                    'mkdir -p "$CARGO_TARGET_DIR/release-dist"\n'
                    'printf "#!/bin/sh\\necho built\\n" > '
                    '"$CARGO_TARGET_DIR/release-dist/rapidon-driver"\n'
                    'chmod +x '
                    '"$CARGO_TARGET_DIR/release-dist/rapidon-driver"\n')
                cargo.chmod(0o755)
                env["PATH"] = f"{fake_bin}:{os.environ['PATH']}"
                with mock.patch.object(
                        _bootstrap, "embedded_source_dir",
                        return_value=source), \
                        mock.patch.object(
                            _bootstrap, "package_dir",
                            return_value=root / "pkg"):
                    built = _bootstrap.ensure_driver_binary(
                        "norender", env=env)
                self.assertTrue(Path(built).is_file())
                self.assertIn("linux-x86_64", built)

    def test_marker_pins_platform_override_wins(self):
        import types

        marker = types.ModuleType("rapidon_bin_android")
        marker.PLATFORM = "android"
        with mock.patch.dict(sys.modules,
                             {"rapidon_bin_android": marker}):
            self.assertEqual(_bootstrap.marker_platforms(),
                             ["android"])
            self.assertEqual(
                _bootstrap.requested_platform({}), "android")
            self.assertEqual(
                _bootstrap.requested_platform(
                    {"RAPIDON_PLATFORM_OVERRIDE": "macos"}),
                "macos")

    def test_no_download_no_self_build_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _archive, assets, env = self._archive(root)
            env["RAPIDON_NO_DOWNLOAD"] = "1"
            env["RAPIDON_NO_SELF_BUILD"] = "1"
            with mock.patch.object(_bootstrap, "_ASSETS", assets), \
                    mock.patch.object(
                        _bootstrap, "package_dir",
                        return_value=root / "pkg"):
                self.assertIsNone(
                    _bootstrap.ensure_driver_binary(
                        "norender", env=env))


if __name__ == "__main__":
    unittest.main()
