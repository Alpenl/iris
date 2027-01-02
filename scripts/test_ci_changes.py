"""Behavioral checks for the PR and local Checks selectors."""
from importlib.util import module_from_spec, spec_from_file_location
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("ci-changes.py")
spec = spec_from_file_location("ci_changes", SCRIPT)
changes = module_from_spec(spec)
spec.loader.exec_module(changes)

# docs_only, scripts_only, official_plugins_changed
DOCS = (True, False, False)
SCRIPTS = (False, True, False)
PLATFORMS = (False, False, False)
REBUILD = (False, False, True)


class PathPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.crates = changes.official_crates((changes.ROOT / changes.PLUGIN_BUILDER).read_bytes())

    def test_only_root_and_docs_markdown_or_exact_script_paths_are_lightweight(self):
        for paths, expected in [
            ([], REBUILD),
            (["CONTRIBUTING.md", "docs/sub dir/guide.md", "docs/.md"], DOCS),
            (["scripts/check-project.py"], SCRIPTS),
            (["scripts/photo-harness.py", "scripts/photo_frames.py", "scripts/test_photo_frames.py"], SCRIPTS),
            (["scripts/bench_photo.py", "scripts/dev_disk.py"], SCRIPTS),
            (["scripts/photo_matrix.py", "scripts/photo_matrix_heic.swift", "scripts/test-photo-pipeline.py", "scripts/test-photo-matrix.py",
              "scripts/test-photo-detail.py", "scripts/test-photo-culling.py", "scripts/acceptance_bundle.py"], SCRIPTS),
            ([".github/actions/photo-desktop/action.yml"], PLATFORMS),
            (["docs/TESTING.md", "docs/PLUGIN_V2_ARCHITECTURE.md"], SCRIPTS),
            (["scripts/test_docs.py", "scripts/docs_baseline.py"], SCRIPTS),
            (["scripts/iris_tasks.py", "scripts/test_iris_tasks.py"], SCRIPTS),
            (["scripts/iris_evidence.py", "scripts/test_iris_evidence.py"], SCRIPTS),
            ([f".agents/skills/iris-{role}/SKILL.md" for role in ("task", "fix", "review", "handoff")], SCRIPTS),
            ([".agents/skills/iris-task/extra.py"], PLATFORMS),
            (["scripts/fixtures/iris-next-baseline.json", "docs/FEATURES.md"], SCRIPTS),
            (["scripts/fixtures/iris-next-acceptance.json"], SCRIPTS),
            (["scripts/test_iris_governance.py", "scripts/test_user_docs.py"], SCRIPTS),
            (["scripts/docs_baseline.py", "apps/desktop/src/ui/mod.rs"], PLATFORMS),
            (["scripts/ci-changes.py", "scripts/fixtures/iris-next-baseline.json"], REBUILD),
            (["scripts/release/verify_upgrade.py", "scripts/release/verify_payload.py"], SCRIPTS),
            (["scripts/dev.py"], PLATFORMS),
            (["scripts/acceptance_report.py"], PLATFORMS),
            (["README.md", "scripts/test_ci_changes.py", "scripts/test_New_v2.py"], SCRIPTS),
            (["scripts/make-photo-test-media.sh", "scripts/release/build-delta.py",
              "scripts/release/windows-installer.iss", "scripts/release/sign-windows.ps1",
              ".github/workflows/release-policy.yml"], SCRIPTS),
            (["docs/TESTING.md", "scripts/ci-deps-hash.py", "apps/desktop/src/ui/mod.rs"], PLATFORMS),
            (["unknown", "Cargo.lock"], REBUILD),
        ]:
            with self.subTest(paths=paths):
                self.assertEqual(changes.classify(paths, self.crates)[:3], expected)

        for path in [
            "docs/picture.png", "examples/plugins/README.md", "docs/multi\rline.md", "docs/a.md\n",
            "scripts/test_.py", "scripts/test_near-miss.py", "scripts/tests/test_nested.py",
            "scripts/test_foo.py\n", "scripts/test_测试.py",
            "scripts/fixtures/iris-next-baseline.json.bak", "scripts/fixtures/new.json",
            ".github/pull_request_template.md", "scripts/new.py", "scripts/check-project.py.bak",
            "scripts/release/build-media.py", ".github/workflows/media-sdk.yml",
            ".github/workflows/next-preview.yml", "scripts/release/next_preview.py",
        ]:
            with self.subTest(path=path):
                self.assertEqual(changes.classify([path], self.crates)[:3], PLATFORMS)

    def test_window_drivers_and_fixtures_need_platform_builds(self):
        for path in ("scripts/probe_video.py", "scripts/probe_native_window.py", "scripts/probe_plugin_ui.py",
                     "scripts/playback_probes.py", "scripts/probe_photo_window.py", "scripts/probe_windows_uia.py",
                     "scripts/probe_profile_restart.py", "scripts/probe_profile_uia.py", "scripts/probe_gallery_uia.py",
                     "scripts/probe_library_uia.py",
                     "scripts/probe_photo_marks_uia.py",
                     "scripts/probe_animation_uia.py", "scripts/probe_slideshow_uia.py",
                     "scripts/probe_feedback_uia.py", "scripts/probe_forward_uia.py", "scripts/probe_ui_gallery.py",
                     "scripts/probe_folder_skip_uia.py",
                     "scripts/probe_account_uia.py", "scripts/probe_diagnostics_uia.py",
                     "scripts/probe_resume_uia.py",
                     "scripts/probe_workspace_uia.py",
                     "scripts/probe_update_preference.py",
                     "tests/probes/plugin_ui/command.js", "tests/probes/plugin_ui/panel.jsx",
                     "tests/probes/plugin_ui/plugin.json", "tests/probes/media/generate.py",
                     "tests/probes/media/timeline.mkv"):
            with self.subTest(path=path):
                self.assertEqual(changes.classify([path], self.crates)[:3], PLATFORMS)
        self.assertEqual(changes.classify(["tests/probes/other/source.rs"], self.crates)[:3], REBUILD)

    def test_next_and_unknown_production_inputs_require_rebuild(self):
        for path in (
            "contracts/public.json", "sdk/api/src/lib.rs", "sdk/typescript/index.ts",
            "plugins/bundled/guides/plugin.json", "apps/desktop/Cargo.toml", "tools/xtask/src/main.rs",
            "crates/iris-api-extra/src/lib.rs", "Resources/PluginsOld/index.json",
            "new-root/file.rs", "new-root/build.recipe", "unknown",
            ".md", "docs.md.txt", "fake\nREADME.md",
        ):
            with self.subTest(path=path):
                result = changes.classify(["docs/guide.md", "scripts/test_docs.py", "apps/desktop/src/ui/mod.rs", path],
                                          self.crates)
                self.assertEqual(result[:3], REBUILD)
                self.assertIn(ascii(path), result.reason)
        for path in ("apps/desktop/src/ui/mod.rs", "apps/desktop/src/ui/button.rs"):
            with self.subTest(path=path):
                self.assertEqual(changes.classify([path], self.crates)[:3], PLATFORMS)

    def test_release_documents_run_the_tests_that_read_them(self):
        for path in ("README.md", "README.zh-CN.md", "SECURITY.md", "docs/ARCHITECTURE.md",
                     "docs/DECISIONS.md", "docs/GOVERNANCE.md", "docs/PRODUCT.md", "CHANGELOG.md",
                     "scripts/release/release_notes.py"):
            with self.subTest(path=path):
                self.assertEqual(changes.classify([path], self.crates)[:3], SCRIPTS)
                self.assertEqual(changes.classify(["docs/TESTING.md", path], self.crates)[:3], SCRIPTS)
                self.assertEqual(changes.classify(["docs/TASKS.md", path], self.crates)[:3], SCRIPTS)
                self.assertEqual(changes.classify([path, "apps/desktop/src/ui/mod.rs"], self.crates)[:3], PLATFORMS)
                self.assertEqual(changes.classify([path, "Cargo.lock"], self.crates)[:3], REBUILD)

    def test_component_sandbox_probe_requires_platform_jobs_including_linux_native(self):
        for path in (
            "tests/probes/component/worker.rs",
            "scripts/test_component_probe.py",
            "scripts/probe_component_windows.py",
        ):
            with self.subTest(path=path):
                for mixed in ([path], ["docs/ARCHITECTURE.md", path], ["scripts/test_ci_changes.py", path]):
                    selected = changes.classify(mixed, self.crates)
                    self.assertEqual(selected[:3], PLATFORMS)
                    self.assertFalse(selected.docs_only or selected.scripts_only)
                self.assertEqual(changes.classify([path, "Cargo.lock"], self.crates)[:3], REBUILD)
        # Normal controls: portable unit suites remain scripts_only; ordinary docs remain docs_only.
        for path in ("scripts/test_ci_changes.py", "scripts/test_arch_rules.py", "scripts/test_official_packages.py"):
            with self.subTest(portable_suite=path):
                self.assertEqual(changes.classify([path], self.crates)[:3], SCRIPTS)
        for path in ("docs/TASKS.md", "CONTRIBUTING.md", "docs/FEATURES.md"):
            with self.subTest(ordinary_doc=path):
                self.assertEqual(changes.classify([path], self.crates)[:3], DOCS)

    def test_sdk_reference_inputs_cannot_skip_the_offline_consumer(self):
        # Documentation CI alone does not run scripts/test_sdk_reference.py.
        sdk = runpy.run_path(str(changes.ROOT / "tools/cli/sdk_reference.py"))
        sources = {Path(source).as_posix() for source in sdk["SOURCES"]}
        pages = {"docs/PLUGINS.md", "docs/PLUGIN_PLAYBACK.md", "docs/PLUGIN_API_0_0_1_MIGRATION.md"}
        self.assertTrue(pages <= sources)
        for path in sorted(sources):
            with self.subTest(path=path):
                selected = changes.classify([path], self.crates)
                self.assertFalse(selected.docs_only, path)
                if path in pages:
                    self.assertEqual(selected[:3], SCRIPTS)
        self.assertEqual(changes.classify(["docs/PLUGINS-notes.md", "docs/TASKS.md"], self.crates)[:3], DOCS)

    def test_profile_fixtures_and_delivery_inputs_keep_the_stronger_selection(self):
        for expected, paths in (
            (SCRIPTS, ("scripts/test_profile_restart.py", "scripts/test_profile_maintenance.py",
                       "scripts/test_sdk_reference.py", "scripts/test_next_install.py",
                       "scripts/release/package.py", "scripts/release/verify_payload.py")),
            (PLATFORMS, ("apps/desktop/src/ui/windows/session.rs", "scripts/probe_profile_maintenance.py",
                         "scripts/probe_profile_restart.py", "scripts/probe_linux_atspi.py",
                         "scripts/probe_linux_session.py", "scripts/release/fixtures/audio-switch.m4a",
                         "scripts/release/plugin_sdk.py", ".github/workflows/plugin-sdk-publish.yml",
                         "scripts/release/fetch-media-sdk.py", "scripts/release/verify-media.py",
                         "scripts/release/media-sdk-prebuilt.lock.json", "scripts/release/sources.lock.json")),
            (REBUILD, ("apps/desktop/src/startup/profile/fixture.rs", "apps/desktop/src/profile.rs",
                       "apps/desktop/tests/startup.rs", "crates/iris-data/src/profile.rs",
                       "tests/probes/plugin_runtime/worker.rs", "tests/probes/pdf_component/worker.rs",
                       "tests/fixtures/sdk/replay.rs", "tests/fixtures/sdk/0.0.9/bindings.d.ts",
                       "tests/fixtures/sdk/0.0.9/en.md", "tools/cli/sdk_reference.py",
                       "crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.lock",
                       "scripts/release/next_install.py", "scripts/release/next_install_layout.py",
                       "tests/probes/unknown/fixture.rs", "scripts/release/plugin_runtime.py")),
        ):
            for path in paths:
                with self.subTest(path=path):
                    for mixed in ([path], ["docs/PLUGINS.md", path], [path, "docs/PLUGINS.md"]):
                        self.assertEqual(changes.classify(mixed, self.crates)[:3], expected)

    def test_every_official_source_and_published_readme_requires_rebuild(self):
        builder = runpy.run_path(str(changes.ROOT / "scripts/build-official-plugins.py"))
        self.assertEqual(self.crates, builder["OFFICIAL_SOURCE_CRATES"])
        self.assertTrue({"iris-api", "iris-plugin-sdk", "iris-plugin-guides", "iris-plugin-webdav"} <= set(self.crates))
        inputs = [
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config", ".cargo/config.toml",
            "Resources/Plugins/index.json", "Resources/Plugins/README.md",
            "crates/iris-api/README.md", "crates/iris-plugin-sdk/README.md",
            "scripts/build-official-plugins.py", "scripts/official_source.py", "Resources/OfficialSource/0.0.9/inputs.json",
            "scripts/release/next_install.py", "scripts/release/next_install_layout.py",
            "scripts/run-plugin-v2-ci.py", "scripts/rust_tests.py",
            "scripts/release/plugin_runtime.py", "scripts/ci-changes.py", ".github/workflows/check.yml",
        ]
        for name in self.crates:
            inputs.extend(f"crates/{name}/{file}" for file in ("Cargo.toml", "src/lib.rs", "plugin.json"))
        for path in inputs:
            with self.subTest(path=path):
                result = changes.classify(["README.md", "scripts/check-project.py", path], self.crates)
                self.assertEqual(result[:3], REBUILD)

    def test_incomplete_or_ambiguous_git_output_is_never_a_docs_only_change(self):
        for raw in (b"README.md", b"README.md\0\0", b"\0"):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                changes.paths_z(raw)
        paths = changes.paths_z(b"docs/a.md\0src/\xff.rs\0")
        self.assertEqual(changes.classify(paths, self.crates)[:3], REBUILD)
        self.assertEqual(changes.classify(changes.paths_z(b"docs/\xff.md\0"), self.crates)[:3], PLATFORMS)
        with patch.object(changes, "git", side_effect=subprocess.CalledProcessError(1, "git diff")):
            self.assertEqual(changes.select(None, None, None)[:3], REBUILD)


class CacheInputsTests(unittest.TestCase):
    def test_next_dependencies_and_wasm_sources_invalidate_only_affected_keys(self):
        hashes = runpy.run_path(str(SCRIPT.with_name("ci-deps-hash.py")))["compute_hashes"]
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name in ("rust-toolchain.toml", "Cargo.toml", "Cargo.lock"):
            (root / name).touch()
        for path, expected in (
            ("apps/desktop/Cargo.toml", {"deps_hash"}),
            ("tools/cli/Cargo.toml", {"deps_hash"}),
            ("sdk/api/Cargo.toml", {"deps_hash", "wasm_deps_hash", "wasm_fixtures_hash"}),
            ("plugins/bundled/guides/Cargo.toml", {"deps_hash", "wasm_deps_hash", "wasm_fixtures_hash"}),
            ("sdk/api/src/lib.rs", {"wasm_fixtures_hash"}),
            ("contracts/public.json", {"wasm_fixtures_hash"}),
            ("plugins/bundled/guides/src/lib.rs", {"wasm_fixtures_hash"}),
            ("apps/desktop/src/ui/button.rs", set()),
            ("sdk/target/generated.rs", set()),
            ("sdk/typescript/node_modules/example/index.ts", set()),
        ):
            with self.subTest(path=path):
                before = hashes(root)
                file = root / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text('[dependencies]\nserde = "1"\n', encoding="utf-8")
                after = hashes(root)
                self.assertEqual({k for k in before if before[k] != after[k]}, expected)


class GitChangesTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "repo"
        self.root.mkdir()
        self.output = Path(temp.name) / "github-output"
        self.env = {key: val for key, val in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                        GITHUB_OUTPUT=str(self.output))
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.write(".gitignore", "target/\n")
        self.write("scripts/build-official-plugins.py",
                   'OFFICIAL_SOURCE_CRATES = ("iris-fixture",)\nraise RuntimeError("do not execute")\n')
        shutil.copyfile(SCRIPT, self.root / "scripts/ci-changes.py")
        self.write("README.md", "before\n")
        self.write("crates/iris-fixture/src/lib.rs", "official\n")
        self.commit()

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, env=self.env, check=True, capture_output=True)

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text(text, encoding="utf-8", newline="\n")

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "fixture")

    def check(self, expected, *args):
        before = "previous=keep\n"
        self.output.write_text(before, encoding="utf-8")
        result = subprocess.run(
            [sys.executable, "-B", "scripts/ci-changes.py", *args],
            env=self.env, cwd=self.root, text=True, encoding="utf-8", errors="replace",
            capture_output=True, check=True,
        )
        keys = ("docs_only", "scripts_only", "official_plugins_changed")
        outputs = "".join(f"{name}={str(value).lower()}\n" for name, value in zip(keys, expected))
        reason, actual = result.stdout.split("\n", 1)
        self.assertTrue(reason)
        self.assertEqual(actual, outputs, reason)
        extra = outputs if "--github-output" in args else ""
        self.assertEqual(self.output.read_text(encoding="utf-8"), before + extra)
        return reason

    def test_only_valid_receipts_with_matching_registration_skip_platform_builds(self):
        for name in ("iris_tasks.py", "docs_baseline.py", "run_evidence.py",
                     "fixtures/iris-next-baseline.json", "fixtures/iris-next-acceptance.json"):
            self.write("scripts/" + name, (SCRIPT.parent / name).read_text(encoding="utf-8"))
        pages = {}
        for name in ("FEATURES", "TASKS", "ACCEPTANCE"):
            body = (changes.ROOT / "docs" / (name + ".md")).read_text(encoding="utf-8")
            body = body.replace("- [x] <a ", "- [ ] <a ")
            pages[name] = re.sub(r'(?m)^(\| <a id="m.*\|) [^|]* \|$', r"\1 待验 |", body)
            self.write(f"docs/{name}.md", pages[name])
        self.commit()
        candidate = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=self.root, env=self.env, text=True,
        ).strip()
        summary = dict(schema=1, task="M0-4a", revision=candidate, base=candidate, dirty=False, scope="通用",
                       artifact_sha256="f"*64, run_id="job", review_id="review", performed_by="a",
                       reviewed_by="b", reviewed_on="2026-12-29",
                       checks=[dict(id=k, status="passed", sha256="a"*64, matched=1) for k in ("local", "ci")])
        for label, changeset, expected in (
                ("same", {}, SCRIPTS), ("self-review", {"reviewed_by": "a"}, REBUILD),
                ("stale", {"revision": "a"*40}, PLATFORMS), ("mixed", {}, PLATFORMS)):
            with self.subTest(label=label):
                self.git("switch", "-qc", label, candidate)
                raw = json.dumps(summary | changeset)
                rel = f"records/M0-4a/{hashlib.sha256(raw.encode()).hexdigest()}.json"
                self.write("docs/" + rel, raw)
                checklist = pages["TASKS"].replace('- [ ] <a id="m0-4a">', '- [x] <a id="m0-4a">')
                self.write("docs/TASKS.md", checklist + ("\nExtra edit\n" if label == "mixed" else ""))
                line, = (row for row in pages["ACCEPTANCE"].splitlines() if row.startswith('| <a id="m0-4a">'))
                self.write("docs/ACCEPTANCE.md", pages["ACCEPTANCE"].replace(
                    line, line.replace("待验 |", f"通过 [回执]({rel}) |")))
                self.commit()
                self.check(expected, "--base", candidate)
                self.check(REBUILD, "--event", "push")
                if label == "same":
                    self.git("switch", "-q", "main")
                    self.git("merge", "--no-ff", "-m", "register one result", label)
                    self.check(SCRIPTS, "--event", "pull_request")
                    # D2 registers a different result from the same C, after the merge of D1.
                    raw2 = json.dumps(summary | {"task": "M0-4b"})
                    rel2 = f"records/M0-4b/{hashlib.sha256(raw2.encode()).hexdigest()}.json"
                    self.write("docs/" + rel2, raw2)
                    self.write("docs/TASKS.md", checklist.replace('- [ ] <a id="m0-4b">', '- [x] <a id="m0-4b">'))
                    page = (self.root / "docs/ACCEPTANCE.md").read_text(encoding="utf-8")
                    row, = (r for r in page.splitlines() if r.startswith('| <a id="m0-4b">'))
                    self.write("docs/ACCEPTANCE.md", page.replace(row, row.replace("待验 |", f"通过 [回执]({rel2}) |")))
                    self.commit()
                    self.check(SCRIPTS, "--base", candidate)
                    self.check(SCRIPTS, "--base", "HEAD^")
                    self.git("switch", "-q", "--detach", "HEAD^")
                    self.write("unexpected", "uncommitted")
                    self.check(PLATFORMS, "--event", "pull_request")
                    (self.root / "unexpected").unlink()

    def test_live_inputs_select_the_same_checks_locally_on_commits_and_on_pr_merges(self):
        cases = (
            ("docs/ARCHITECTURE.md", SCRIPTS),
            ("docs/PRODUCT.md", SCRIPTS),
            ("SECURITY.md", SCRIPTS),
            ("docs/PLUGIN_PLAYBACK.md", SCRIPTS),
            ("scripts/test_component_probe.py", PLATFORMS),
            ("tests/probes/component/worker.rs", PLATFORMS),
            ("scripts/probe_profile_maintenance.py", PLATFORMS),
            ("tests/probes/media/timeline.mkv", PLATFORMS),
            ("scripts/release/next_install_layout.py", REBUILD),
            ("scripts/release/next_install.py", REBUILD),
            ("tests/probes/webdav_viewer/source.rs", REBUILD),
            ("tests/probes/photo_tiles/panorama.rs", REBUILD),
            ("tests/probes/sync_group/camera-a.mkv", REBUILD),
            ("tests/probes/sync_group/camera-b.mkv", REBUILD),
            ("tests/probes/sync_group/arm.c3d", REBUILD),
            ("tests/probes/sync_group/generate.py", REBUILD),
            ("tests/fixtures/sdk/0.0.9/en.md", REBUILD),
        )
        for index, (path, expected) in enumerate(cases):
            with self.subTest(path=path):
                branch = f"input-{index}"
                self.git("switch", "-qc", branch)
                self.write(path, "fixture\n")
                self.check(expected, "--local")
                self.commit()
                self.check(expected, "--base", "HEAD^")
                self.git("switch", "-q", "main")
                self.git("merge", "--no-ff", "-m", "merge fixture", branch)
                self.check(expected, "--event", "pull_request", "--github-output", str(self.output))

    def test_pr_compares_merge_to_first_parent_and_all_other_events_rebuild(self):
        self.git("switch", "-qc", "topic")
        self.write("docs/topic.md", "notes\n")
        self.commit()
        self.git("switch", "-q", "main")
        self.write("Cargo.lock", "main only\n")
        self.commit()
        self.git("merge", "--no-ff", "-m", "merge topic", "topic")
        for event in ("pull_request", "push", "merge_group", "workflow_dispatch", "schedule", "pull_request_target"):
            with self.subTest(event=event):
                self.check(DOCS if event == "pull_request" else REBUILD,
                           "--event", event, "--github-output", str(self.output))
        self.check(REBUILD, "--base", "HEAD^2", "--head", "HEAD")

    def test_single_parent_bad_revision_and_empty_diff_fail_closed(self):
        self.check(REBUILD, "--event", "pull_request")
        self.write("CONTRIBUTING.md", "after\n")
        self.commit()
        self.check(REBUILD, "--event", "pull_request")
        self.check(REBUILD, "--base", "missing")
        self.check(REBUILD, "--base", "HEAD")
        self.check(DOCS, "--base", "HEAD^")
        self.write("scripts/build-official-plugins.py", "OFFICIAL_SOURCE_CRATES = load()\n")
        self.commit()
        self.write("CONTRIBUTING.md", "docs-only change with invalid source list\n")
        self.commit()
        self.check(REBUILD, "--base", "HEAD^")
        self.check(DOCS, "--base", "HEAD~3", "--head", "HEAD~2")

    def test_pr_with_two_parents_still_needs_an_actual_change(self):
        for topic, expected in [("empty", REBUILD), ("checks", SCRIPTS)]:
            self.git("switch", "-qc", topic)
            if topic == "empty":
                self.git("commit", "--allow-empty", "-qm", "empty")
            else:
                self.write("scripts/test_new.py", "# test\n")
                self.commit()
            self.git("switch", "-q", "main")
            self.git("merge", "--no-ff", "-m", "merge topic", topic)
            self.check(expected, "--event", "pull_request", "--github-output", str(self.output))

    def test_renames_include_both_old_and_new_paths(self):
        self.git("mv", "README.md", "notes.md")
        self.commit()
        self.check(SCRIPTS, "--base", "HEAD^")
        source = "crates/iris-fixture/src/lib.rs"
        for old, new in [(source, "moved.md"), ("moved.md", source)]:
            self.git("mv", old, new)
            self.commit()
            self.assertIn(source, self.check(REBUILD, "--base", "HEAD^"))

    def test_local_includes_index_worktree_and_untracked_but_respects_ignores(self):
        self.write("CONTRIBUTING.md", "staged\n")
        self.git("add", "CONTRIBUTING.md")
        self.write("target/debug/generated.rs", "ignored\n")
        self.check(DOCS, "--local")
        self.write("scripts/check-project.py", "# new script\n")
        self.check(SCRIPTS, "--local")
        self.write("crates/new/src/main.rs", "new\n")
        self.check(REBUILD, "--local")
        (self.root / "crates/new/src/main.rs").unlink()
        self.write("crates/iris-fixture/src/lib.rs", "unstaged\n")
        index = self.root / ".git/index"
        before = index.read_bytes()
        self.check(REBUILD, "--local")
        self.assertEqual(index.read_bytes(), before)

    def test_local_staged_build_input_is_still_visible_after_an_unstaged_undo(self):
        source = "crates/iris-fixture/src/lib.rs"
        self.write(source, "staged\n")
        self.git("add", source)
        self.write(source, "official\n")
        self.write("README.md", "changed\n")
        self.check(REBUILD, "--local")

    @unittest.skipIf(os.name == "nt", "Windows excludes newline characters from filenames")
    def test_git_paths_are_nul_delimited_and_cannot_inject_outputs(self):
        self.write("docs/multi\nCargo.lock\nline.md", "notes\n")
        self.commit()
        self.check(PLATFORMS, "--base", "HEAD^")
        self.write("README.md\ndocs_only=true", "new\n")
        self.commit()
        self.check(REBUILD, "--base", "HEAD^")


if __name__ == "__main__":
    unittest.main()
