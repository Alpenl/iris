"""The unsigned path must never mint publication evidence, even with all platforms present."""
import json
from pathlib import Path
import tempfile
import unittest

if __package__:
    from .release import next_preview as preview
else:
    from release import next_preview as preview


class NextPreviewTests(unittest.TestCase):
    commit = "1" * 40
    version = "0.0.67"

    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name).resolve()

    def create(self, target="macos-arm64"):
        root = self.root / target
        files = root / "artifacts"
        files.mkdir(parents=True)
        artifacts = {}
        for suffix in preview.SUFFIXES[target.split("-")[0]]:
            name = f"Iris-Next-dev-{self.version}-b18-{target}{suffix}"
            (files / name).write_bytes(name.encode())
            artifacts[name] = preview.install.record(name.encode(), suffix == ".AppImage")
        self.doc = {
            "schema": 1, "channel": "dev", "stage": "offline-unsigned", "release_eligible": False,
            "target": target, "build": 18, "version": self.version, "commit": self.commit,
            "artifacts": artifacts, "unsigned": {"iris": "2" * 64},
            "rust_host": preview.HOSTS[target][1], "source_tree_sha256": "6" * 64,
            "assemblies": {form: {"startup_checked": True, "build_sha256": "3" * 64,
                                   "program_tree_sha256": "4" * 64} for form in preview.install.FORMS[target]},
            "sdk_manifest_sha256": None if target == "linux-x86_64" else "5" * 64,
            "appimage_runtime_sha256": preview.RUNTIME_SHA256 if target == "linux-x86_64" else None,
        }
        self.target, self.receipt = target, root / "dev-build.json"
        self.save()

    def save(self, **changes):
        self.receipt.write_text(json.dumps(self.doc | changes), encoding="utf-8")

    def verify(self):
        preview.verify(self.receipt.parent, self.target, self.commit, 18, self.version, "6" * 64)

    def test_every_native_target_and_both_container_types(self):
        self.assertEqual({entry["target"]: entry["runner"] for entry in preview.matrix()["include"]}, {
            "macos-arm64": "macos-15", "macos-x86_64": "macos-15-intel",
            "windows-x86_64": "windows-2025", "linux-x86_64": "ubuntu-24.04",
        })
        self.assertEqual({os: set(suffixes) for os, suffixes in preview.SUFFIXES.items()}, {
            "windows": {"-setup.exe", ".zip"}, "macos": {".dmg", ".zip"},
            "linux": {".AppImage", ".AppDir.tar.gz"},
        })
        for target in preview.install.FORMS:
            with self.subTest(target=target):
                self.create(target)
                self.verify()
                self.save(artifacts={})
                with self.assertRaises(ValueError):
                    self.verify()

    def test_refuses_changed_identity_wrong_runtime_or_missing_launch(self):
        self.create("linux-x86_64")
        for delta in ({"release_eligible": True}, {"channel": "preview"}, {"schema": True},
                      {"build": 19}, {"version": "0.0.66"}, {"commit": "a" * 40}, {"stage": "release"},
                      {"target": "windows-x86_64"}, {"appimage_runtime_sha256": "9" * 64},
                      {"assemblies": {}}, {"sdk_manifest_sha256": "2" * 64},
                      {"source_tree_sha256": "1" * 64}, {"rust_host": "x86_64-pc-windows-msvc"}):
            with self.subTest(delta=delta), self.assertRaises(ValueError):
                self.save(**delta)
                self.verify()
        self.doc["assemblies"]["linux-extracted"]["startup_checked"] = False
        self.save()
        with self.assertRaises(ValueError):
            self.verify()

    def test_rejects_unknown_files_renamed_packages_duplicate_fields_and_changed_bytes(self):
        self.create("windows-x86_64")
        folder = self.receipt.parent / "artifacts"
        first, second = sorted(folder.iterdir())
        extra = folder / "latest.json"
        extra.write_bytes(b"more")
        with self.assertRaises(ValueError):
            self.verify()
        extra.unlink()
        self.receipt.write_text('{"schema":1,' + json.dumps(self.doc)[1:], encoding="utf-8")
        with self.assertRaises(ValueError):
            self.verify()
        self.save()
        second.write_bytes(b"x" * second.stat().st_size)
        with self.assertRaises(ValueError):
            self.verify()
        second.write_bytes(second.name.encode())
        self.verify()
        self.doc["artifacts"]["iris.exe"] = self.doc["artifacts"].pop(first.name)
        first.rename(folder / "iris.exe")
        self.save()
        with self.assertRaises(ValueError):
            self.verify()

    def test_trigger_is_an_explicit_read_only_preview(self):
        workflow = (preview.ROOT / ".github/workflows/next-preview.yml").read_text(encoding="utf-8")
        for expected in ("branches: [codex/iris-next]", "github.repository == 'Alpenl/iris'",
                         "github.ref == 'refs/heads/codex/iris-next'", "github.event_name == 'push'",
                         "contains(github.event.head_commit.message, '[next-preview]')",
                         "contents: read", "persist-credentials: false", "if-no-files-found: error",
                         "next_preview.py matrix", "next_preview.py build", "next_preview.py verify"):
            self.assertIn(expected, workflow)
        for forbidden in ("secrets.", ": write", "workflow_dispatch", "pull_request", "release-build",
                          "publish_release", "actions/cache", "environment:"):
            self.assertNotIn(forbidden, workflow)


if __name__ == "__main__":
    unittest.main()
