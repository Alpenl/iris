"""Check native distribution verification without installing or mounting anything."""

from contextlib import contextmanager
import hashlib
import io
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent / "release"))
import verify_payload as payload


class VerifyPayload(unittest.TestCase):
    def test_git_source_inventory_does_not_trust_packager(self):
        import package

        root = Path(__file__).resolve().parents[1]
        expected = payload.source_manifest(root)
        payload.require_same("source", expected, package.application_inputs())
        for missing in ("Cargo.lock", "tests/probes/media/timeline.mkv", "scripts/iris-plugin.py",
                        "apps/desktop/Cargo.toml", "third_party/gpui_renderer_d3d11/Cargo.toml"):
            index = b"".join(name.encode() + b"\0" for name in expected if name != missing)
            with self.subTest(missing=missing), patch.object(payload.subprocess, "check_output", return_value=index):
                with self.assertRaisesRegex(ValueError, f"required source inputs.*{missing}"):
                    payload.source_manifest(root)
        for name in ("CHANGELOG.md", "examples/registry.json", "tests/fixtures/preview/right.dng",
                     "tests/probes/media/timeline.mkv", "tests/probes/media/generate.py", "scripts/iris-plugin.py"):
            changed = dict(expected)
            del changed[name]
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "missing"):
                payload.require_same("source", expected, changed)

    @contextmanager
    def synthetic_index(self, root):
        # Keep the synthetic index separate even when invoked from a Git hook.
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_OPTIONAL_LOCKS="0")
        with patch.dict(os.environ, env, clear=True):
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run(["git", "add", "-A"], cwd=root, check=True)
            yield

    def test_build_inputs_outside_cargo_members_survive_and_omissions_fail(self):
        import package

        root = self.root.resolve()
        inputs = {
            "Cargo.toml", "Cargo.lock", "deny.toml", "rust-toolchain.toml", "CHANGELOG.md",
            "LICENSE-APACHE", "LICENSE-MIT", "examples/registry.json", "scripts/build-official-plugins.py",
            *("tests/fixtures/preview/" + f for f in ("README.md", "generate.py", "plain.jxl", "alpha.jxl", "right.dng")),
        }
        extra = {
            "contracts/public.json", "sdk/typescript/package-lock.json", "build/linux/recipe.toml",
            "plugins/bundled/demo/plugin.json", "Resources/icon.svg", "apps/desktop/build.rs", "tools/codegen/schema.json",
            "scripts/iris-plugin.py", "tests/probes/media/generate.py", "tests/probes/media/timeline.mkv",
            "crates/iris-media/tests/clockwise.jpg",
            "scripts/legacy_snapshot.py", "scripts/run_evidence.py", "scripts/docs_baseline.py",
            "scripts/fixtures/iris-next-baseline.json", "scripts/fixtures/iris-legacy-release.json",
        }
        unrelated = {"out/local.mkv", "tests/probes/media/debug.mkv", "tests/probes/media/out/local.mkv",
                     "scripts/fixtures/unrelated.json"}
        for name in inputs | extra | unrelated:
            f = root / name
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text("[workspace]\nmembers = []\n" if name == "Cargo.toml" else name, encoding="utf-8")
        with self.synthetic_index(root), patch.object(package, "ROOT", root):
            for cache in ("sdk/typescript/node_modules", "tools/codegen/target", "build/__pycache__"):
                (root / cache).mkdir(parents=True)
                (root / cache / "scratch").touch()
            expected = payload.source_manifest(root)
            self.assertEqual(set(expected), inputs | extra)
            payload.require_same("source", expected, package.application_inputs())
            destination = root / "out"
            package.application_source(destination)
            archive = destination / "source.tar.gz"
            staged = destination / "iris-source"
            package.source_archive(staged, archive, 0)
            payload.verify_app_source(archive, expected)
            (staged / "tests/probes/media/timeline.mkv").unlink()
            package.source_archive(staged, archive, 0)
            with self.assertRaisesRegex(ValueError, "missing=.*tests/probes/media/timeline.mkv"):
                payload.verify_app_source(archive, expected)
            for name in extra:
                with self.subTest(name=name):
                    f = root / name
                    data = f.read_bytes()
                    f.unlink()
                    with self.assertRaisesRegex(ValueError, "missing"):
                        payload.require_same("source", expected, package.application_inputs())
                    f.write_bytes(data)

    def test_source_directory_spelling_must_be_portable(self):
        import package

        for spelling in ("resources", "Apps", "Build", "Contracts", "SDK", "Tools", "Plugins/bundled", "plugins/Bundled"):
            directory = "Resources" if spelling == "resources" else spelling.lower()
            with self.subTest(spelling=spelling), tempfile.TemporaryDirectory(dir=self.root) as work:
                root = Path(work).resolve()
                wrong = root / spelling
                wrong.mkdir(parents=True)
                (wrong / "input").touch()
                (root / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
                with patch.object(package, "ROOT", root), self.assertRaisesRegex(RuntimeError, directory):
                    package.application_inputs()
                with self.synthetic_index(root), self.assertRaisesRegex(ValueError, f"Wrong case in Git, expected {directory}/"):
                    payload.source_manifest(root)

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.zip = self.root / "Iris.zip"

    def test_inno_must_match_portable_except_for_its_generated_uninstaller(self):
        folder = self.root / "Iris"
        folder.mkdir()
        with zipfile.ZipFile(self.zip, "w") as z:
            z.writestr("Iris/iris.exe", b"app")
            z.writestr("Iris/iris-updater.exe", b"helper")
            z.writestr("Iris/mpv.dll", b"media")
            for name in ("iris-thumbnails.exe", "IrisThumbnail.dll"):
                z.writestr("Iris/" + name, b"shell")
                (folder / name).write_bytes(b"shell")
        for f, body in (("iris.exe", b"app"), ("iris-updater.exe", b"helper"), ("mpv.dll", b"media"),
                        ("unins000.exe", b"u"), ("unins000.dat", b"u")):
            (folder / f).write_bytes(body)
        payload.verify_installed(self.zip, folder, windows=True)
        (folder / "unins000-other.exe").write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "extra=.*unins000-other.exe"):
            payload.verify_installed(self.zip, folder, windows=True)
        (folder / "unins000-other.exe").unlink()
        (folder / "mpv.dll").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "changed=.*mpv.dll"):
            payload.verify_installed(self.zip, folder, windows=True)
        (folder / "mpv.dll").unlink()
        with self.assertRaisesRegex(ValueError, "missing=.*mpv.dll"):
            payload.verify_installed(self.zip, folder, windows=True)

    def test_windows_archive_requires_native_updater_helper(self):
        folder = self.root / "Iris"
        folder.mkdir()
        with zipfile.ZipFile(self.zip, "w") as z:
            z.writestr("Iris/iris.exe", b"app")
        (folder / "iris.exe").write_bytes(b"app")
        with self.assertRaisesRegex(ValueError, "iris-updater\\.exe"):
            payload.verify_installed(self.zip, folder, windows=True)

        with zipfile.ZipFile(self.zip, "a") as z:
            z.writestr("Iris/iris-updater.exe", b"helper")
        with self.assertRaisesRegex(ValueError, "Explorer thumbnail"):
            payload.verify_installed(self.zip, folder, windows=True)

    def test_no_alias_or_traversal_or_links(self):
        for name in ("Iris/../a", "Iris//a", "Iris/./a", "Iris\\a", "Iris/A", "Iris/file:stream", "Other/a"):
            with self.subTest(name), zipfile.ZipFile(self.zip, "w") as z:
                z.writestr("Iris/a", b"a")
                z.writestr(name, b"x")
            with zipfile.ZipFile(self.zip) as z, self.assertRaises(ValueError):
                payload.zip_files(z, "Iris")
        with zipfile.ZipFile(self.zip, "w") as z:
            link = zipfile.ZipInfo("Iris/app")
            link.external_attr = (stat.S_IFLNK | 0o777) << 16
            z.writestr(link, b"/outside")
        with zipfile.ZipFile(self.zip) as z, self.assertRaisesRegex(ValueError, "link"):
            payload.zip_files(z, "Iris")

    @unittest.skipIf(sys.platform == "win32", "Unix executable bits")
    def test_mac_executable_mode_matches(self):
        folder = self.root / "Iris.app"
        binary = folder / "Contents/MacOS/iris"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"app")
        binary.chmod(0o755)
        with zipfile.ZipFile(self.zip, "w") as z:
            z.write(binary, "Iris.app/Contents/MacOS/iris")
            z.writestr("__MACOSX/._metadata", b"fork")
        with self.assertRaisesRegex(ValueError, "Quick Look extension"):
            payload.verify_installed(self.zip, folder, windows=False)
        ext = folder / "Contents/Helpers/IrisThumbnails.appex/Contents"
        (ext / "MacOS").mkdir(parents=True)
        with zipfile.ZipFile(self.zip, "a") as z:
            for name in ("Info.plist", "MacOS/IrisThumbnails"):
                file = ext / name
                file.write_bytes(b"ql")
                if name.startswith("MacOS"):
                    file.chmod(0o755)
                z.write(file, file.relative_to(self.root).as_posix())
        payload.verify_installed(self.zip, folder, windows=False)
        binary.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "changed=.*MacOS/iris"):
            payload.verify_installed(self.zip, folder, windows=False)

    def test_disk_image_detaches_even_on_failed_validation(self):
        with (patch.object(payload.subprocess, "run") as run,
              patch.object(Path, "is_mount", return_value=True),
              patch.object(payload, "verify_installed", side_effect=ValueError("bad payload"))):
            with self.assertRaisesRegex(ValueError, "bad payload"):
                payload.verify_dmg(self.root / "image.dmg", self.zip)
        commands = [call.args[0] for call in run.call_args_list]
        self.assertEqual([cmd[1] for cmd in commands], ["verify", "attach", "detach"])
        self.assertIn("-readonly", commands[1])
        self.assertEqual(commands[1][-2], commands[-1][-1])

    def test_sidecars_are_bound_to_both_package_and_checkout(self):
        stem = "Iris-0.0.35-macos-arm64"
        prefix = "Iris.app/Contents/Resources/compliance/"
        media = self.root / f"{stem}.corresponding-source.tar.gz"
        rust = self.root / f"{stem}.rust-corresponding-source.tar.gz"
        app = self.root / f"{stem}.iris-corresponding-source.tar.gz"
        media.write_bytes(b"media")
        rust.write_bytes(b"rust")
        with tarfile.open(app, "w:gz") as tar:
            entry = tarfile.TarInfo("Cargo.toml")
            entry.size = 4
            tar.addfile(entry, io.BytesIO(b"iris"))
        refs = "".join(f"{payload.sha256(p)}  {p.name}\n" for p in (media, rust, app))
        expected = {"Cargo.toml": hashlib.sha256(b"iris").hexdigest()}
        with zipfile.ZipFile(self.root / (stem + ".zip"), "w") as z:
            z.writestr(prefix + "sources.lock.json", b"lock")
            z.writestr(prefix + "CORRESPONDING-SOURCE.txt", refs)
        payload.verify_sources(self.root, stem, expected, b"lock")
        with self.assertRaisesRegex(ValueError, "media lock"):
            payload.verify_sources(self.root, stem, expected, b"new")
        with self.assertRaisesRegex(ValueError, "changed=.*Cargo.toml"):
            payload.verify_sources(self.root, stem, {"Cargo.toml": "wrong"}, b"lock")
        rust.write_bytes(b"else")
        with self.assertRaisesRegex(ValueError, "changed=.*rust-corresponding"):
            payload.verify_sources(self.root, stem, expected, b"lock")


if __name__ == "__main__":
    unittest.main()
