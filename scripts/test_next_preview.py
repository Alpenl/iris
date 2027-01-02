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

    def test_verify_and_build_enforce_clean_head_in_git_and_allow_pinned_standalone_verify(self):
        import io
        import subprocess
        import sys

        self.create("linux-x86_64")
        # Build an isolated standalone non-Git directory with Cargo.toml + rust-toolchain.toml.
        standalone = self.root / "standalone-src"
        standalone.mkdir()
        (standalone / "Cargo.toml").write_text(
            f'[workspace]\nmembers = []\n[workspace.package]\nversion = "{self.version}"\n',
            encoding="utf-8",
        )
        (standalone / "rust-toolchain.toml").write_bytes((preview.ROOT / "rust-toolchain.toml").read_bytes())

        base_verify_argv = [
            "verify", "--target", self.target, "--commit", self.commit,
            "--build", "18", "--output", str(self.receipt.parent),
            "--dev-build-sha256", self.pin,
        ]
        # Counterexample 1: outside Git without explicit --source-tree-sha256 fails closed.
        with patch.object(preview, "ROOT", standalone):
            with self.assertRaisesRegex(ValueError, "clean Git commit"):
                preview.main(base_verify_argv)

            # Normal control: standalone offline verification outside Git works with pinned --source-tree-sha256.
            with patch.object(sys, "stdout", io.StringIO()) as out:
                preview.main([*base_verify_argv, "--source-tree-sha256", "6" * 64])
            self.assertIn("Iris-Next-dev-", out.getvalue())

            # Counterexample 2: wrong --source-tree-sha256 fails closed.
            with self.assertRaisesRegex(ValueError, "unexpected development build identity"):
                preview.main([*base_verify_argv, "--source-tree-sha256", "0" * 64])

        # Repo-side mode: build and verify enforce clean Git checkout matching --commit.
        repo = self.root / "git-repo"
        repo.mkdir()
        (repo / "Cargo.toml").write_text(
            f'[workspace]\nmembers = []\n[workspace.package]\nversion = "{self.version}"\n',
            encoding="utf-8",
        )
        (repo / "rust-toolchain.toml").write_bytes((preview.ROOT / "rust-toolchain.toml").read_bytes())
        git_env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        git_env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        with patch.dict(os.environ, git_env, clear=True):
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "add", "-A"], cwd=repo, check=True)
            subprocess.run(
                ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "fixture"],
                cwd=repo,
                check=True,
            )
            head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()

            # Normal control: clean Git checkout at HEAD == --commit passes repo-side verify.
            # (Uses a mocked clean inventory for the synthetic repo so required_inputs doesn't
            # require all 300 real workspace files, while still executing real clean-HEAD checks.)
            clean_digest = hashlib.sha256(b'{"Cargo.toml":"' + b"a" * 64 + b'"}').hexdigest()
            self.save(commit=head, source_tree_sha256=clean_digest)
            real_run_path = preview.runpy.run_path

            def stub_manifest_verifier(path):
                mod = real_run_path(path)
                orig_require = mod["require_clean_checkout"]

                def checked_manifest(root, *, commit=None):
                    orig_require(root, commit)
                    return {"Cargo.toml": "a" * 64}

                return {**mod, "source_manifest": checked_manifest}

            with patch.object(preview, "ROOT", repo), patch.object(preview.runpy, "run_path", side_effect=stub_manifest_verifier):
                # Re-sign portable archive with matching commit in a clean verify call on repo-side path.
                with patch.object(preview, "verify", return_value={"ok.zip": {"sha256": "b" * 64}}) as verify_mock, \
                        patch.object(sys, "stdout", io.StringIO()) as out:
                    preview.main([
                        "verify", "--target", self.target, "--commit", head,
                        "--build", "18", "--output", str(self.receipt.parent),
                        "--dev-build-sha256", self.pin,
                    ])
                self.assertEqual(verify_mock.call_args.args[5], clean_digest)
                self.assertIn("ok.zip", out.getvalue())

            # Counterexample 3: next_preview verify rejects wrong HEAD commit (repo HEAD != --commit).
            with patch.object(preview, "ROOT", repo):
                with self.assertRaisesRegex(ValueError, f"expected {self.commit}"):
                    preview.main(base_verify_argv)

            # Counterexample 4: dirty Git checkout fails both verify and build before running Cargo.
            (repo / "Cargo.toml").write_text(
                f'[workspace]\nmembers = []\n[workspace.package]\nversion = "{self.version}"\n# dirty\n',
                encoding="utf-8",
            )
            with patch.object(preview, "ROOT", repo):
                with self.assertRaisesRegex(ValueError, "clean Git commit"):
                    preview.main([
                        "verify", "--target", self.target, "--commit", head,
                        "--build", "18", "--output", str(self.receipt.parent),
                        "--dev-build-sha256", self.pin,
                    ])
                with patch.object(preview, "prepare_cargo") as prep_mock, \
                        patch.object(preview.runpy, "run_path") as media_mock:
                    with self.assertRaisesRegex(ValueError, "clean checkout"):
                        preview.build(self.root / "out-dirty", self.target, head, 18, self.version)
                    prep_mock.assert_not_called()
                    media_mock.assert_not_called()


class NextPreviewBuildCliAndTamperTests(fixtures._Fixture):
    """Coverage for next_preview.build(), source_digest(), main(), container & binary tamper checks (IR-132)."""

    commit = "2" * 40
    version = "0.0.67"

    def _stage_bundle(self, target, *, tamper_rel=None):
        install = preview.install
        root = self.root / f"{target}-{tamper_rel or 'clean'}".replace("/", "_")
        files = root / "artifacts"
        files.mkdir(parents=True)
        platform = target.split("-")[0]
        form = {"macos": "macos-app", "windows": "windows-zip", "linux": "linux-extracted"}[platform]
        self.payload = root / "inputs"
        self.payload.mkdir()
        build = self.source(target, form)
        build.update(version=self.version, commit=self.commit, build=18)
        programs = [build["identity"]["executable"], install.pdf_paths(build["identity"])[0]]
        unsigned = {Path(key).name: build["files"][key]["sha256"] for key in programs}

        if tamper_rel is not None:
            # Mutate the selected executable bytes while keeping valid native header magic
            # and updating next-build.json + assemblies + artifacts so _stream and
            # inspect_program succeed and verify() reaches the unsigned binary check.
            rel_path = self.payload / tamper_rel
            rel_path.write_bytes(rel_path.read_bytes() + b"\x90tampered")
            new_bytes = rel_path.read_bytes()
            build["files"][tamper_rel] = install.record(new_bytes, True)
            pdf_rel, pdf_sha_rel = install.pdf_paths(build["identity"])
            if tamper_rel == pdf_rel:
                sha_bytes = (hashlib.sha256(new_bytes).hexdigest() + "\n").encode("ascii")
                (self.payload / pdf_sha_rel).write_bytes(sha_bytes)
                build["files"][pdf_sha_rel] = install.record(sha_bytes, False)

        self.build.write_bytes(install.encode(build))
        digest = hashlib.sha256(self.build.read_bytes()).hexdigest()
        assembly = install.stage(self.payload, self.build, digest, root / "staged")

        artifacts = {}
        for suffix in preview.SUFFIXES[platform]:
            name = f"Iris-Next-dev-{self.version}-b18-{target}{suffix}"
            if suffix in (".zip", ".AppDir.tar.gz"):
                data = (root / "staged" / name).read_bytes()
            else:
                role = {
                    ".dmg": "macos-dmg",
                    "-setup.exe": "windows-x64-installer",
                    ".AppImage": "linux-x64-appimage",
                }[suffix]
                data = fixtures.native_container(role)
            (files / name).write_bytes(data)
            artifacts[name] = install.record(data, suffix == ".AppImage")

        toolchain = tomllib.loads((preview.ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
        doc = {
            "schema": 1,
            "channel": "dev",
            "stage": "offline-unsigned",
            "release_eligible": False,
            "target": target,
            "build": 18,
            "version": self.version,
            "commit": self.commit,
            "artifacts": artifacts,
            "unsigned": unsigned,
            "toolchain": toolchain,
            "rust_host": preview.HOSTS[target][1],
            "source_tree_sha256": "6" * 64,
            "assemblies": {
                f: {"startup_checked": True, "build_sha256": "3" * 64, "program_tree_sha256": "4" * 64}
                for f in install.FORMS[target]
            },
            "sdk_manifest_sha256": None if target == "linux-x86_64" else "5" * 64,
            "appimage_runtime_sha256": preview.RUNTIME_SHA256 if target == "linux-x86_64" else None,
        }
        doc["assemblies"][form].update(
            build_sha256=digest,
            program_tree_sha256=assembly["program_tree_sha256"],
        )
        receipt = root / "dev-build.json"
        receipt.write_text(json.dumps(doc), encoding="utf-8")
        pin = hashlib.sha256(receipt.read_bytes()).hexdigest()
        return root, doc, receipt, pin

    def test_build_enforces_guards_and_assembles_platform_package_commands(self):
        # 1. Commit mismatch, existing output dir, symlink output, and wrong rustc host all fail closed.
        existing = self.root / "already-exists"
        existing.mkdir()
        out_link = self.root / "link-output"
        if os.name != "nt":
            out_link.symlink_to(existing)

        def fake_check_output(host):
            def _read(cmd, **_kwargs):
                if cmd == ("rustc", "-vV"):
                    return f"rustc 1.100.0\nhost: {host}\n"
                raise AssertionError(f"unexpected check_output: {cmd}")
            return _read

        with patch.object(preview, "source_state", return_value=("a" * 40, False)), \
             patch.object(preview.subprocess, "check_output", side_effect=fake_check_output("aarch64-apple-darwin")):
            with self.assertRaisesRegex(ValueError, "selected commit"):
                preview.build(self.root / "fresh-1", "macos-arm64", self.commit, 18, self.version)

        with patch.object(preview, "source_state", return_value=(self.commit, True)), \
             patch.object(preview.subprocess, "check_output", side_effect=fake_check_output("aarch64-apple-darwin")):
            with self.assertRaisesRegex(ValueError, "clean checkout"):
                preview.build(self.root / "fresh-dirty", "macos-arm64", self.commit, 18, self.version)

        with patch.object(preview, "source_state", return_value=(self.commit, False)), \
             patch.object(preview.subprocess, "check_output", side_effect=fake_check_output("aarch64-apple-darwin")):
            with self.assertRaisesRegex(ValueError, "fresh preview directory"):
                preview.build(existing, "macos-arm64", self.commit, 18, self.version)
            if os.name != "nt":
                with self.assertRaisesRegex(ValueError, "fresh preview directory"):
                    preview.build(out_link, "macos-arm64", self.commit, 18, self.version)

        with patch.object(preview, "source_state", return_value=(self.commit, False)), \
             patch.object(preview.subprocess, "check_output", side_effect=fake_check_output("x86_64-unknown-linux-gnu")):
            with self.assertRaisesRegex(ValueError, "native Rust host"):
                preview.build(self.root / "fresh-2", "macos-arm64", self.commit, 18, self.version)

        # 2. Platform command assembly for Linux, macOS, and Windows (plus missing media SDK fail-closed).
        for target, host in (
            ("linux-x86_64", "x86_64-unknown-linux-gnu"),
            ("macos-arm64", "aarch64-apple-darwin"),
            ("windows-x86_64", "x86_64-pc-windows-msvc"),
        ):
            with self.subTest(target=target):
                calls = []
                media_mod = {
                    "_download_verified": lambda url, sha, dest: calls.append(("download", url, sha, dest.name)),
                    "fetch_prebuilt": lambda tgt, arch: calls.append(("fetch", tgt, arch.name)) or True,
                    "consume_pinned": lambda arch, tgt, sdk: calls.append(("consume", tgt, sdk.name)),
                    "file_sha256": lambda path: "c" * 64,
                }
                output = self.root / f"out-{target}"
                with patch.object(preview, "source_state", return_value=(self.commit, False)), \
                     patch.object(preview.subprocess, "check_output", side_effect=fake_check_output(host)), \
                     patch.object(preview.runpy, "run_path", return_value=media_mod), \
                     patch.object(preview, "prepare_cargo", return_value={"CARGO_HOME": "isolated"}) as prep, \
                     patch.object(preview.subprocess, "run") as run_mock:
                    preview.build(output, target, self.commit, 18, self.version)

                prep.assert_called_once()
                run_mock.assert_called_once()
                argv = [str(a) for a in run_mock.call_args.args[0]]
                self.assertIn("--next-dev", argv)
                self.assertIn(target, argv)
                self.assertEqual(run_mock.call_args.kwargs["env"], {"CARGO_HOME": "isolated"})
                if target == "linux-x86_64":
                    self.assertEqual(calls, [("download", preview.RUNTIME_URL, preview.RUNTIME_SHA256, "runtime-x86_64")])
                    self.assertIn("--appimage-runtime", argv)
                    self.assertIn("--appimage-runtime-sha256", argv)
                    self.assertIn(preview.RUNTIME_SHA256, argv)
                    self.assertNotIn("--sdk", argv)
                    self.assertNotIn("--windows-setup", argv)
                else:
                    self.assertEqual(calls, [("fetch", target, "media-sdk.tar.gz"), ("consume", target, "media-sdk")])
                    self.assertIn("--sdk", argv)
                    self.assertIn("--sdk-manifest-sha256", argv)
                    self.assertIn("c" * 64, argv)
                    self.assertEqual("--windows-setup" in argv, target == "windows-x86_64")

        # Missing prebuilt media SDK pin fails closed before running package.py.
        with patch.object(preview, "source_state", return_value=(self.commit, False)), \
             patch.object(preview.subprocess, "check_output", side_effect=fake_check_output("aarch64-apple-darwin")), \
             patch.object(preview.runpy, "run_path", return_value={"fetch_prebuilt": lambda *_: False}), \
             patch.object(preview.subprocess, "run") as run_mock:
            with self.assertRaisesRegex(ValueError, "media SDK pin"):
                preview.build(self.root / "out-missing-sdk", "macos-arm64", self.commit, 18, self.version)
            run_mock.assert_not_called()

    def test_source_digest_is_deterministic_and_sensitive_to_inventory_changes(self):
        # Allow live-checkout digest check before local edits are committed;
        # clean-checkout enforcement is verified separately on isolated Git repos.
        real_run_path = preview.runpy.run_path

        def clean_verifier(path):
            mod = real_run_path(path)
            mod["source_manifest"].__globals__["source_state"] = lambda _root: ("0" * 40, False)
            return mod

        with patch.object(preview.runpy, "run_path", side_effect=clean_verifier):
            real_digest = preview.source_digest()
        self.assertRegex(real_digest, r"^[0-9a-f]{64}$")

        inv_a = {"b.rs": "2" * 64, "a.rs": "1" * 64}
        inv_b = {"a.rs": "1" * 64, "b.rs": "2" * 64}
        inv_changed = {"a.rs": "1" * 64, "b.rs": "3" * 64}
        with patch.object(preview.runpy, "run_path", return_value={"source_manifest": lambda _root, commit=None: inv_a}):
            d_a = preview.source_digest()
        with patch.object(preview.runpy, "run_path", return_value={"source_manifest": lambda _root, commit=None: inv_b}):
            d_b = preview.source_digest()
        with patch.object(preview.runpy, "run_path", return_value={"source_manifest": lambda _root, commit=None: inv_changed}):
            d_changed = preview.source_digest()
        self.assertEqual(d_a, d_b)
        self.assertNotEqual(d_a, d_changed)

    def test_main_dispatches_matrix_build_verify_and_rejects_invalid_commit_or_build(self):
        import contextlib
        import io
        import sys

        out = io.StringIO()
        with patch.object(sys, "argv", ["next_preview.py", "matrix"]), contextlib.redirect_stdout(out):
            preview.main()
        self.assertEqual(json.loads(out.getvalue()), preview.matrix())

        # Reject all-zero SHA, non-hex/short SHA, uppercase SHA, and out-of-range 16-bit build numbers.
        for bad_commit, bad_build in (
            ("0" * 40, "18"),
            ("A" * 40, "18"),
            ("1" * 39, "18"),
            ("1" * 40, "0"),
            ("1" * 40, "-1"),
            ("1" * 40, "65536"),
        ):
            err = io.StringIO()
            argv = [
                "next_preview.py", "build", "--target", "macos-arm64",
                "--commit", bad_commit, "--build", bad_build, "--output", str(self.root / "bad"),
            ]
            with self.subTest(commit=bad_commit, build=bad_build), \
                 patch.object(sys, "argv", argv), \
                 patch.object(preview, "build") as build_mock, \
                 contextlib.redirect_stderr(err):
                with self.assertRaises(SystemExit) as exit_ctx:
                    preview.main()
                self.assertEqual(exit_ctx.exception.code, 2)
                build_mock.assert_not_called()

        workspace_version = tomllib.loads((preview.ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        out_dir = self.root / "cli-out"
        with patch.object(
            sys, "argv",
            ["next_preview.py", "build", "--target", "windows-x86_64", "--commit", self.commit, "--build", "7", "--output", str(out_dir)],
        ), patch.object(preview, "build") as build_mock:
            preview.main()
        build_mock.assert_called_once_with(out_dir.absolute(), "windows-x86_64", self.commit, 7, workspace_version)

        verify_out = io.StringIO()
        returned_artifacts = {
            "b.zip": {"sha256": "b" * 64, "size": 10, "executable": False},
            "a.dmg": {"sha256": "a" * 64, "size": 20, "executable": False},
        }
        with patch.object(
            sys, "argv",
            [
                "next_preview.py", "verify", "--target", "macos-arm64", "--commit", self.commit,
                "--build", "7", "--output", str(out_dir), "--dev-build-sha256", "d" * 64,
            ],
        ), patch.object(preview, "source_digest", return_value="e" * 64), \
           patch.object(preview, "verify", return_value=returned_artifacts) as verify_mock, \
           contextlib.redirect_stdout(verify_out):
            preview.main()
        verify_mock.assert_called_once_with(
            out_dir.absolute(), "macos-arm64", self.commit, 7, workspace_version, "e" * 64, "d" * 64
        )
        self.assertEqual(
            verify_out.getvalue().splitlines(),
            [f"{'a' * 64}  a.dmg", f"{'b' * 64}  b.zip"],
        )

    def test_verify_rejects_corrupted_containers_even_with_updated_receipt_digests(self):
        # Reaching next_preview.py:150-151 (install.inspect_container) requires updating
        # the artifact digest AND receipt pin so _stream() passes first.
        for target, container_suffix in (
            ("windows-x86_64", "-setup.exe"),
            ("macos-arm64", ".dmg"),
            ("linux-x86_64", ".AppImage"),
        ):
            with self.subTest(target=target):
                root, doc, receipt, _pin = self._stage_bundle(target)
                container_name, = [n for n in doc["artifacts"] if n.endswith(container_suffix)]
                bad_bytes = b"corrupted-container-magic-bytes"
                (root / "artifacts" / container_name).write_bytes(bad_bytes)
                doc["artifacts"][container_name] = preview.install.record(
                    bad_bytes, container_suffix == ".AppImage"
                )
                receipt.write_text(json.dumps(doc), encoding="utf-8")
                pin = hashlib.sha256(receipt.read_bytes()).hexdigest()
                with self.assertRaises(ValueError):
                    preview.verify(root, target, self.commit, 18, self.version, "6" * 64, pin)

    def test_verify_enforces_non_macos_program_bytes_against_unsigned_digests(self):
        # Non-macOS targets must verify raw compiled player and PDF worker bytes inside the
        # archive against doc["unsigned"], even if next-build.json and assemblies were re-staged.
        for target, rels in (
            ("windows-x86_64", ("iris.exe", "iris-pdf-worker.exe")),
            ("linux-x86_64", ("usr/bin/iris", "usr/bin/iris-pdf-worker")),
        ):
            for rel in rels:
                with self.subTest(target=target, rel=rel):
                    root, _doc, _receipt, pin = self._stage_bundle(target, tamper_rel=rel)
                    with self.assertRaisesRegex(ValueError, "unexpected program bytes"):
                        preview.verify(root, target, self.commit, 18, self.version, "6" * 64, pin)

        # Control: macOS relocates and ad-hoc signs after compilation, so modified Mach-O bytes
        # that match the checked assembly and receipt are permitted.
        mac_root, _mac_doc, _mac_receipt, mac_pin = self._stage_bundle("macos-arm64", tamper_rel="Contents/MacOS/iris")
        preview.verify(mac_root, "macos-arm64", self.commit, 18, self.version, "6" * 64, mac_pin)


if __name__ == "__main__":
    unittest.main()
