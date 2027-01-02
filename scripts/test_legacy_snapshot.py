"""M0-1a/b/c. Never download, install or execute code from a package in a test."""
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

if __package__:
    from . import legacy_snapshot as legacy
else:
    import legacy_snapshot as legacy


class LegacyTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.entry = dict(id="community.test", github_spec="owner/example", api_version="0.0.3",
                          min_iris_version="0.0.43", permissions_hint=["read_state"])
        self.directory = self.root / self.entry["id"]
        self.directory.mkdir()
        self.filename = "community.test-v0.1.4.irisplugin"

    def package(self, **changes):
        # Historical tags remain as published, even outside the current development series.
        manifest = dict(id=self.entry["id"], version="0.1.4", api_version="0.0.3", permissions=["read_state"],
                        author="Test", entry="plugin.wasm") | changes
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as package:
            package.writestr("plugin.json", json.dumps(manifest))
            package.writestr("plugin.wasm", b"never executed")
        data = stream.getvalue()
        (self.directory / self.filename).write_bytes(data)
        digest = sha256(data).hexdigest()
        sums = f"{digest} {self.filename}\n".encode()
        (self.directory / "SHA256SUMS").write_bytes(sums)
        return dict(tag="v0.1.4", size=len(data), sha256=digest, sums_sha256=sha256(sums).hexdigest())

    def test_published_bytes_and_manifest_identity_are_independent_checks(self):
        pin = self.package()
        result = legacy.verify_package(self.root, self.entry, pin)
        self.assertEqual(result["author"], "Test")
        self.assertFalse(result["web_indicators"])
        self.package(author="rebuilt")
        with self.assertRaisesRegex(ValueError, "SHA256SUMS|digest"):
            legacy.verify_package(self.root, self.entry, pin)
        for changes in (dict(version="0.0.1"), dict(api_version="0.0.9"), dict(id="other"),
                        dict(dependencies=["extra"]), dict(permissions=[])):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, "manifest"):
                legacy.verify_package(self.root, self.entry, self.package(**changes))

    def test_missing_or_inconsistent_published_checksum_never_verified(self):
        pin = self.package()
        path = self.directory / "SHA256SUMS"
        original = path.read_bytes()
        for data in (original * 2, original.replace(b"test", b"other"), b"0" * 64 + original[64:]):
            path.write_bytes(data)
            with self.subTest(data=data[:10]), self.assertRaisesRegex(ValueError, "SHA256SUMS"):
                legacy.verify_package(self.root, self.entry, pin | dict(sums_sha256=sha256(data).hexdigest()))
        path.unlink()
        with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
            legacy.verify_package(self.root, self.entry, pin)

    def test_nested_web_contribution_records_a_static_followup_only(self):
        release = self.package(contributions={"panels": [{"webview": True}]})
        self.assertTrue(legacy.verify_package(self.root, self.entry, release)["web_indicators"])

    def test_release_requires_signature_and_checks_installer_if_supplied(self):
        folder = self.root / "player"
        folder.mkdir()
        original = b"synthetic application"
        records = [
            {"name": f"asset{i}", "url": f"https://github.com/Alpenl/iris/releases/download/v0.0.67/asset{i}",
             "sha256": sha256(original).hexdigest(), "size": len(original)} for i in range(9)
        ]
        data = json.dumps(dict(schema=1, tag="v0.0.67", version="0.0.67", assets=records[:6],
                               deltas=records[6:])).encode()
        (folder / "latest.json").write_bytes(data)
        signature = b"synthetic signature"
        (folder / "latest.json.sig").write_bytes(signature)
        downloads = {r["name"]: {"sha256": r["sha256"], "size": r["size"]} for r in records}
        player = dict(tag="v0.0.67", manifest_sha256=sha256(data).hexdigest(),
                      signature_sha256=sha256(signature).hexdigest(), downloads=downloads)
        # Existing signer tests exercise real keys. Here the switch isolates hand-off and scope.
        verifier = {"parse_public_keys": lambda text: [text], "verify_manifest_signature": lambda *args: False}
        with patch.object(legacy.runpy, "run_path", return_value=verifier):
            with self.assertRaisesRegex(ValueError, "signature"):
                legacy.verify_release(self.root, player, b"fixture")
            verifier["verify_manifest_signature"] = lambda *args: args == (data, signature, ["fixture"])
            self.assertEqual(legacy.verify_release(self.root, player, b"fixture"), [])
            (folder / "asset0").write_bytes(original)
            self.assertEqual(legacy.verify_release(self.root, player, b"fixture"), ["asset0"])
            (folder / "asset0").write_bytes(original[::-1])
            with self.assertRaisesRegex(ValueError, "digest"):
                legacy.verify_release(self.root, player, b"fixture")
            (folder / "asset0").unlink()
            downloads.pop("asset0")
            with self.assertRaisesRegex(ValueError, "scope"):
                legacy.verify_release(self.root, player, b"fixture")

    def test_pinned_release_and_registry_cannot_shrink(self):
        baseline, pins = legacy.inputs()
        self.assertEqual(pins["player"]["commit"], baseline["source"])
        self.assertEqual(pins["player"]["tag"], "v" + baseline["guide"]["player"])
        self.assertEqual(len(pins["player"]["downloads"]), 9)
        self.assertEqual(len(pins["community"]), 6)
        for data in pins["community"].values():
            self.assertRegex(data["sha256"], "^[0-9a-f]{64}$")
            self.assertRegex(data["commit"], "^[0-9a-f]{40}$")
            self.assertRegex(data["sums_sha256"], "^[0-9a-f]{64}$")
            self.assertGreater(data["size"], 0)

    def test_no_borrowing_head_or_other_worktree_when_source_is_missing(self):
        # Even with a populated parent checkout, only the supplied repository can provide the source.
        repo = self.root / "other"
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        with patch.dict(os.environ, GIT_DIR=str(legacy.ROOT / ".git")):
            with self.assertRaisesRegex(ValueError, "frozen commit"):
                legacy.snapshot(repo, None)

    def test_shallow_refs_do_not_imply_ancestry_or_replace_the_frozen_commit(self):
        def git(*args):
            return subprocess.check_output(
                ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "-c", "commit.gpgsign=false", *args], cwd=self.root, text=True).strip()

        git("init", "-q", "-b", "main")
        git("commit", "-qm", "frozen", "--allow-empty")
        old = git("rev-parse", "HEAD")
        git("commit", "-qm", "later", "--allow-empty")
        git("clone", "-q", "--no-local", "--depth=1", ".", "shallow")
        shallow = self.root / "shallow"
        refs = legacy.local_refs(shallow, old, "v0.0.67")
        self.assertTrue(refs["shallow"])
        self.assertNotIn("only_in_frozen", refs["refs/heads/main"])
        with patch.object(legacy, "inputs", return_value=({"source": old, "guide": {}}, {"player": {}})):
            with self.assertRaisesRegex(ValueError, "frozen commit"):
                legacy.snapshot(shallow, None)
        git("tag", "v0.0.67")
        with self.assertRaisesRegex(ValueError, "local release tag"):
            legacy.local_refs(self.root, old, "v0.0.67")

    def test_control_names_come_from_source_and_each_matches_one_owner(self):
        # Synthetic source keeps the counterexamples runnable in a shallow checkout.
        direct = [f"action_{i}" for i in range(94)]
        ratings = [f"star_{i}" for i in range(6)]
        fields = [f"field_{i}" for i in range(98)]
        owners = {"actions": {"F01": direct, "F02": ratings}, "settings": {"F03": fields}}
        catalog = (
            "pub const PHOTO_RATING_ACTIONS: [&str; 6] = [\n"
            + "".join(f'    "{name}",\n' for name in ratings)
            + "];\npub const ACTIONS: &[ActionEntry] = &[\n"
            + "".join(f'    act(\n        "{name}", C_PLAY, PLAYBACK, ["a"; 4]),\n' for name in direct)
            + "".join(f'    rating({i}, "x", "x"),\n' for i in range(6)) + "];\n"
        )
        settings = ("settings! {\n" + "".join(f"    {name}: bool => bool,\n" for name in fields)
                    + "    (field_0, field_1),\n}\n    outside: bool => bool,\n")
        result = legacy.control_inventory(catalog, settings, owners)
        self.assertEqual(result["actions"]["star_2"], "F02")
        self.assertEqual(result["settings"]["field_0"], "F03")
        for kind, source, before, after in (
            ("actions", catalog, '    act(\n        "action_0", C_PLAY, PLAYBACK, ["a"; 4]),\n', ""),
            ("actions", catalog, '"action_0"', '"action_1"'),
            ("actions", catalog, "rating(0,", "rating(1,"),
            ("settings", settings, "    field_0: bool => bool,\n", ""),
            ("settings", settings, "field_0:", "field_1:"),
            ("settings", settings, "field_0:", "renamed:"),
        ):
            changed = source.replace(before, after)
            self.assertNotEqual(changed, source)
            with self.subTest(kind=kind, before=before), self.assertRaisesRegex(ValueError, kind):
                legacy.control_inventory(changed if kind == "actions" else catalog,
                                         changed if kind == "settings" else settings, owners)
        owners["actions"]["F04"] = ["action_0"]
        with self.assertRaisesRegex(ValueError, "actions"):
            legacy.control_inventory(catalog, settings, owners)

    def test_complete_source_or_explicit_missing_history(self):
        source = legacy.inputs()[0]["source"]
        clean_env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        clean_env["GIT_NO_LAZY_FETCH"] = "1"
        has_git = (legacy.ROOT / ".git").exists()
        exists = has_git and not subprocess.run(
            ["git", "--no-replace-objects", "cat-file", "-e", f"{source}^{{commit}}"],
            env=clean_env, cwd=legacy.ROOT, capture_output=True).returncode
        shallow = has_git and subprocess.run(
            ["git", "rev-parse", "--is-shallow-repository"],
            env=clean_env, cwd=legacy.ROOT, capture_output=True, text=True).stdout.strip() == "true"
        result = subprocess.run([sys.executable, "-B", str(legacy.ROOT / "scripts/legacy_snapshot.py")],
                                cwd=self.root, capture_output=True, text=True)
        if not exists:
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("frozen commit", result.stderr)
            if shallow:
                self.skipTest(f"shallow checkout omits frozen commit {source}")
            self.fail(f"frozen commit {source} missing in non-shallow checkout")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["source"]["commit"], source)
        self.assertEqual(len(report["controls"]["actions"]), 100)
        self.assertEqual(len(report["controls"]["settings"]), 98)
        self.assertEqual(report["controls"]["actions"]["toggle_pause"], "F01")
        self.assertIn("behavior_replay", report["not_verified"])
        self.assertEqual(len(report["bundled"]), 2)
        self.assertEqual(len(report["community"]), 6)
        self.assertEqual(len(report["examples"]), 21)
        self.assertTrue(all(r["tree"] and "min_iris_version" in r for r in report["examples"]))
        self.assertEqual(report["source"]["media_sdk"], "media-sdk-v11")
        self.assertEqual(len(report["source"]["media_targets"]), 3)
        self.assertEqual(report["source"]["toolchain"], "1.100.0")
        self.assertIsNone(report["release"]["signature_verified"])
        self.assertFalse(any(row["verified"] for row in report["community"]))
        self.assertIn("offline_replay", report["not_verified"])

    def test_snapshot_extraction_pipeline_executes_without_full_repo_history(self):
        """Exercise legacy_snapshot.snapshot() end-to-end even in shallow-clone CI."""
        baseline, pins = legacy.inputs()
        repo = self.root / "synthetic-frozen"
        repo.mkdir()

        def git(*args):
            env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
            env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            return subprocess.check_output(
                ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "-c", "commit.gpgsign=false", *args],
                cwd=repo, env=env, text=True).strip()

        def write(rel, data):
            target = repo / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            if isinstance(data, bytes):
                target.write_bytes(data)
            else:
                target.write_text(data, encoding="utf-8", newline="\n")

        git("init", "-q", "-b", "main")
        write("Cargo.toml", f'[workspace.package]\nversion = "{baseline["guide"]["player"]}"\n')
        write("Cargo.lock", "# lock\n")
        write("rust-toolchain.toml", '[toolchain]\nchannel = "1.100.0"\n')
        for crate, ver in baseline["guide"]["crates"].items():
            write(f"crates/{crate}/Cargo.toml", f'[package]\nname = "{crate}"\nversion = "{ver}"\n')
        sources_lock = b'{"schema": 1}\n'
        build_media = b"# media recipe\n"
        write("scripts/release/sources.lock.json", sources_lock)
        write("scripts/release/build-media.py", build_media)
        write("scripts/release/media-sdk-prebuilt.lock.json", json.dumps({
            "release_tag": "media-sdk-v11",
            "sources_lock_sha256": sha256(sources_lock).hexdigest(),
            "build_media_sha256": sha256(build_media).hexdigest(),
            "targets": {"macos-arm64": {}, "windows-x86_64": {}, "linux-x86_64": {}},
        }))
        write("crates/iris-updater/update-signing.pub", (legacy.ROOT / "crates/iris-updater/update-signing.pub").read_bytes())
        write("Resources/PluginRollback.json", b"{}\n")
        write("third_party/README.md", "fixture\n")

        actions = [name for names in baseline["actions"].values() for name in names]
        ratings = [name for name in actions if name.startswith("rate_") or name == "clear_rating"]
        if len(ratings) != 6:
            ratings = actions[-6:]
        direct = [name for name in actions if name not in ratings]
        catalog_path = baseline["actions_source"].split("#", 1)[0]
        settings_path = baseline["settings_source"].split("#", 1)[0]
        write(catalog_path, (
            "pub const PHOTO_RATING_ACTIONS: [&str; 6] = [\n"
            + "".join(f'    "{n}",\n' for n in ratings)
            + "];\npub const ACTIONS: &[ActionEntry] = &[\n"
            + "".join(f'    act(\n        "{n}", C_PLAY, PLAYBACK, ["a"; 4]),\n' for n in direct)
            + "".join(f'    rating({i}, "x", "x"),\n' for i in range(6)) + "];\n"
        ))
        settings_fields = [name for names in baseline["settings"].values() for name in names]
        write(settings_path, "settings! {\n" + "".join(f"    {n}: bool => bool,\n" for n in settings_fields) + "}\n")

        packages = []
        for pid in baseline["guide"]["bundled"]:
            buf = io.BytesIO()
            with zipfile.ZipFile(buf, "w") as zf:
                zf.writestr("plugin.json", json.dumps({
                    "id": pid, "version": "0.0.7", "api_version": "0.0.9",
                    "author": "Iris", "min_iris_version": "0.0.60", "entry": "plugin.wasm",
                }))
                zf.writestr("plugin.wasm", b"\x00asm")
            raw = buf.getvalue()
            fname = f"{pid}.irisplugin"
            write(f"Resources/Plugins/{fname}", raw)
            packages.append({"id": pid, "version": "0.0.7", "file": fname, "sha256": sha256(raw).hexdigest()})
        write("Resources/Plugins/index.json", json.dumps({"packages": packages}))

        write("examples/plugins/shared/helper.rs", "// shared\n")
        for i in range(11):
            write(f"examples/plugins/wasm-{i}/plugin.json", json.dumps({
                "id": f"example.wasm.{i}", "version": "0.0.1", "api_version": "0.0.9",
                "author": "Iris", "min_iris_version": "0.0.60", "entry": "plugin.wasm",
            }))
        for i in range(5):
            write(f"examples/plugins/theme-{i}/plugin.json", json.dumps({
                "id": f"example.theme.{i}", "version": "0.0.1", "api_version": "0.0.9",
                "author": "Iris", "min_iris_version": "0.0.60", "theme": {"name": f"T{i}"},
            }))
        for i in range(5):
            write(f"examples/plugins/ws-{i}/plugin.json", json.dumps({
                "id": f"example.ws.{i}", "version": "0.0.1", "api_version": "0.0.9",
                "author": "Iris", "min_iris_version": "0.0.60", "workbench": {"id": f"W{i}"},
            }))
        write("examples/registry.json", (legacy.ROOT / "examples/registry.json").read_bytes())

        git("add", ".")
        git("commit", "-qm", "synthetic frozen baseline")
        commit = git("rev-parse", "HEAD")
        patched_baseline = dict(baseline, source=commit)
        patched_pins = dict(pins, player=dict(pins["player"], commit=commit))
        with patch.object(legacy, "inputs", return_value=(patched_baseline, patched_pins)):
            report = legacy.snapshot(repo, None)
        self.assertEqual(report["source"]["commit"], commit)
        self.assertEqual(len(report["controls"]["actions"]), 100)
        self.assertEqual(len(report["controls"]["settings"]), 98)
        self.assertEqual(len(report["bundled"]), 2)
        self.assertEqual(len(report["community"]), 6)
        self.assertEqual(len(report["examples"]), 21)
        self.assertEqual(report["source"]["media_sdk"], "media-sdk-v11")
        self.assertEqual(report["source"]["toolchain"], "1.100.0")

        # Negative check: dropping an example manifest fails snapshot() cleanly.
        (repo / "examples/plugins/ws-0/plugin.json").unlink()
        git("add", "-A")
        git("commit", "-qm", "drop one example")
        bad_commit = git("rev-parse", "HEAD")
        with patch.object(
            legacy,
            "inputs",
            return_value=(dict(baseline, source=bad_commit), dict(pins, player=dict(pins["player"], commit=bad_commit))),
        ):
            with self.assertRaisesRegex(ValueError, "incomplete example inventory"):
                legacy.snapshot(repo, None)


if __name__ == "__main__":
    unittest.main()
