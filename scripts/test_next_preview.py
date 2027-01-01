"""The unsigned path must never mint publication evidence, even with all platforms present."""
import hashlib
import json
import os
from pathlib import Path
import tomllib
import unittest
from unittest.mock import patch

if __package__:
    from . import test_next_install as fixtures
    from .release import next_preview as preview
else:
    import test_next_install as fixtures
    from release import next_preview as preview


class NextPreviewTests(fixtures._Fixture):
    commit = "1" * 40
    version = "0.0.67"

    def test_apple_preparation_uses_the_offline_tree_without_touching_global_cargo(self):
        lock = (preview.ROOT / "Cargo.lock").read_bytes()
        gpui, = [slug for slug, row in preview.rebuild.locked_crates(lock).items() if row["name"] == "gpui"]
        for target, (_, host) in preview.HOSTS.items():
            scratch = self.root / target
            scratch.mkdir()
            with self.subTest(target=target), patch.dict(os.environ, CARGO_HOME="original"), \
                    patch.object(preview.subprocess, "run") as run:
                if target.startswith("macos-"):
                    vendor = scratch / "rust-vendor"
                    path = vendor / gpui / "src/gpui.rs"
                    path.parent.mkdir(parents=True)
                    path.write_bytes(b"locked source")
                    env = preview.prepare_cargo(target, scratch)
                    run.assert_called_once_with(
                        ["cargo", "vendor", "--locked", "--versioned-dirs", vendor],
                        cwd=preview.ROOT, check=True, stdout=preview.subprocess.DEVNULL,
                    )
                    self.assertEqual(Path(env["CARGO_HOME"]), scratch / ".cargo")
                    self.assertEqual((vendor / "gpui/src/gpui.rs").read_bytes(), b"locked source")
                else:
                    env = preview.prepare_cargo(target, scratch)
                    run.assert_called_once_with(["cargo", "fetch", "--locked", "--target", host],
                                                cwd=preview.ROOT, check=True)
                    self.assertEqual(env["CARGO_HOME"], "original")
                self.assertEqual(os.environ["CARGO_HOME"], "original")

    def create(self, target="macos-arm64"):
        install = preview.install
        root = self.root / target
        files = root / "artifacts"
        files.mkdir(parents=True)
        form = {"macos": "macos-app", "windows": "windows-zip", "linux": "linux-extracted"}[target.split("-")[0]]
        self.payload = root / "inputs"
        self.payload.mkdir()
        build = self.source(target, form)
        build.update(version=self.version, commit=self.commit, build=18)
        self.build.write_bytes(install.encode(build))
        digest = hashlib.sha256(self.build.read_bytes()).hexdigest()
        assembly = install.stage(self.payload, self.build, digest, root / "staged")
        programs = [build["identity"]["executable"], install.pdf_paths(build["identity"])[0]]
        unsigned = {Path(key).name: build["files"][key]["sha256"] for key in programs}
        artifacts = {}
        for suffix in preview.SUFFIXES[target.split("-")[0]]:
            name = f"Iris-Next-dev-{self.version}-b18-{target}{suffix}"
            if suffix in (".zip", ".AppDir.tar.gz"):
                data = (root / "staged" / name).read_bytes()
            else:
                role = {".dmg": "macos-dmg", "-setup.exe": "windows-x64-installer",
                        ".AppImage": "linux-x64-appimage"}[suffix]
                data = fixtures.native_container(role)
            (files / name).write_bytes(data)
            artifacts[name] = install.record(data, suffix == ".AppImage")
        toolchain = tomllib.loads((preview.ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
        self.doc = {
            "schema": 1, "channel": "dev", "stage": "offline-unsigned", "release_eligible": False,
            "target": target, "build": 18, "version": self.version, "commit": self.commit,
            "artifacts": artifacts, "unsigned": unsigned, "toolchain": toolchain,
            "rust_host": preview.HOSTS[target][1], "source_tree_sha256": "6" * 64,
            "assemblies": {form: {"startup_checked": True, "build_sha256": "3" * 64,
                                   "program_tree_sha256": "4" * 64} for form in preview.install.FORMS[target]},
            "sdk_manifest_sha256": None if target == "linux-x86_64" else "5" * 64,
            "appimage_runtime_sha256": preview.RUNTIME_SHA256 if target == "linux-x86_64" else None,
        }
        self.doc["assemblies"][form].update(build_sha256=digest, program_tree_sha256=assembly["program_tree_sha256"])
        self.target, self.receipt = target, root / "dev-build.json"
        self.save()

    def save(self, **changes):
        self.receipt.write_text(json.dumps(self.doc | changes), encoding="utf-8")
        self.pin = hashlib.sha256(self.receipt.read_bytes()).hexdigest()

    def verify(self):
        preview.verify(self.receipt.parent, self.target, self.commit, 18, self.version, "6" * 64, self.pin)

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
        self.pin = hashlib.sha256(self.receipt.read_bytes()).hexdigest()
        with self.assertRaises(ValueError):
            self.verify()
        self.save()
        original = second.read_bytes()
        second.write_bytes(b"x" * second.stat().st_size)
        with self.assertRaises(ValueError):
            self.verify()
        second.write_bytes(original)
        self.verify()
        self.doc["artifacts"]["iris.exe"] = self.doc["artifacts"].pop(first.name)
        first.rename(folder / "iris.exe")
        self.save()
        with self.assertRaises(ValueError):
            self.verify()

    def test_renamed_artifacts_must_still_match_the_installed_program(self):
        for target in preview.install.FORMS:
            with self.subTest(target=target):
                self.create(target)
                folder = self.receipt.parent / "artifacts"
                for old in list(self.doc["artifacts"]):
                    new = old.replace("-b18-", "-b19-")
                    (folder / old).rename(folder / new)
                    self.doc["artifacts"][new] = self.doc["artifacts"].pop(old)
                self.save(build=19)
                with self.assertRaises(ValueError):
                    preview.verify(self.receipt.parent, self.target, self.commit, 19, self.version, "6" * 64, self.pin)

    def test_changed_receipt_and_incomplete_or_inconsistent_programs_are_rejected(self):
        self.create("linux-x86_64")
        self.receipt.write_bytes(self.receipt.read_bytes() + b"\n")
        with self.assertRaisesRegex(ValueError, "receipt digest mismatch"):
            self.verify()
        for delta in ({"unsigned": {}}, {"toolchain": "unknown"}, {"extra": True},
                      {"unsigned": self.doc["unsigned"] | {"iris-pdf-worker": "0" * 64}}):
            with self.subTest(delta=delta), self.assertRaises(ValueError):
                self.save(**delta)
                self.verify()
        for key in ("build_sha256", "program_tree_sha256"):
            row = self.doc["assemblies"]["linux-extracted"] | {key: "0" * 64}
            self.save(assemblies=self.doc["assemblies"] | {"linux-extracted": row})
            with self.assertRaisesRegex(ValueError, "program tree"):
                self.verify()
        image, = (name for name in self.doc["artifacts"] if name.endswith(".AppImage"))
        self.doc["artifacts"][image]["executable"] = False
        self.save()
        with self.assertRaisesRegex(ValueError, "invalid package record"):
            self.verify()

    def test_trigger_is_an_explicit_read_only_preview(self):
        workflow = (preview.ROOT / ".github/workflows/next-preview.yml").read_text(encoding="utf-8")
        for expected in ("branches: [codex/iris-next]", "github.repository == 'Alpenl/iris'",
                         "github.ref == 'refs/heads/codex/iris-next'", "github.event_name == 'push'",
                         "contains(github.event.head_commit.message, '[next-preview]')",
                         "contents: read", "persist-credentials: false", "if-no-files-found: error",
                         "next_preview.py matrix", "next_preview.py build", "next_preview.py verify",
                         "steps.package.outputs.sha256", '--dev-build-sha256 "$RECEIPT"',
                         'Dev receipt $TARGET $receipt'):
            self.assertIn(expected, workflow)
        for forbidden in ("secrets.", ": write", "workflow_dispatch", "pull_request", "release-build",
                          "publish_release", "actions/cache", "environment:"):
            self.assertNotIn(forbidden, workflow)

    def test_native_isolation_checks_are_independent_of_guest_assembly(self):
        workflow = (preview.ROOT / ".github/workflows/next-preview.yml").read_text(encoding="utf-8")
        steps = [step for step in workflow.split("\n      - ") if "tests/probes/component/slides.py" in step]
        self.assertEqual(len(steps), 1)
        step, = steps
        for token in ("set -euo pipefail", "scripts/test_component_probe.py",
                      "scripts/probe_photo_tiles.py", "cargo test --locked --offline",
                      "--message-format=json-render-diagnostics"):
            self.assertIn(token, step)
        for skip in ("if:", "continue-on-error", "|| true"):
            self.assertNotIn(skip, step)

    def test_each_platform_reviews_the_same_independently_rebuilt_plugin_bytes(self):
        workflow = (preview.ROOT / ".github/workflows/next-preview.yml").read_text(encoding="utf-8")
        producer, native = workflow.split("\n  package:\n")
        for folder in ("guests", "rebuilt"):
            self.assertIn(f'official_packages.py assemble "$RUNNER_TEMP/{folder}"', producer)
        self.assertIn('verify-candidates "$RUNNER_TEMP/rebuilt" --index-sha256 "$pin"', producer)
        compare = producer.index('diff -qr "$RUNNER_TEMP/guests" "$RUNNER_TEMP/rebuilt"')
        self.assertLess(compare, producer.index("actions/upload-artifact@"))
        self.assertNotIn("official_packages.py assemble", native)
        self.assertIn("needs.guests.outputs.artifact", native)
        self.assertIn("needs.guests.outputs.pin", native)
        self.assertIn('verify-candidates "$RUNNER_TEMP/guests" --index-sha256 "$PIN"', native)
        self.assertIn('rehearse "$RUNNER_TEMP/guests" "$PIN"', native)
        for step in native.split("\n      - "):
            if "needs.guests.outputs" in step:
                self.assertNotIn("runner.os", step)
                self.assertNotIn("continue-on-error", step)


if __name__ == "__main__":
    unittest.main()
