"""Offline source, export and cache challenges for M0-4h and M5-1h."""
from base64 import b64encode
from contextlib import redirect_stderr, redirect_stdout
from hashlib import sha256
from io import StringIO
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import preview
import site_delivery
from scripts import test_next_install, test_user_docs as docs
from scripts.test_package import _openssl_with_ed25519_rawin
from scripts.test_redelivery import delta_fixture


def signed_fixture(root, binary, notes):
    """The signing key lives only for this test. No real key files or installers."""
    sign = runpy.run_path(str(docs.ROOT / "scripts/release/sign-latest-manifest.py"))
    key = subprocess.check_output([binary, "genpkey", "-algorithm", "Ed25519"], timeout=10)
    public = subprocess.check_output([binary, "pkey", "-pubout", "-outform", "DER"], input=key, timeout=10)
    folder = root / "player"
    folder.mkdir()
    records = []
    for name in preview.legacy.inputs()[1]["player"]["downloads"]:
        data = ("offline sample " + name).encode()
        if not name.endswith(".delta.zip"):
            (folder / name).write_bytes(data)
        records.append(dict(name=name, size=len(data), sha256=sha256(data).hexdigest(),
                            url="https://github.com/Alpenl/iris/releases/download/v0.0.67/" + name))
    manifest = folder / "latest.json"
    data = json.dumps(dict(schema=1, tag="v0.0.67", version="0.0.67", notes=notes,
                           assets=records[:6], deltas=records[6:])).encode()
    manifest.write_bytes(data)
    signature = sign["sign_manifest"](manifest, key.decode(), [public[-32:]], binary)
    (folder / "latest.json.sig").write_bytes(signature)
    pins = dict(tag="v0.0.67", manifest_sha256=sha256(data).hexdigest(),
                signature_sha256=sha256(signature).hexdigest(),
                downloads={r["name"]: dict(size=r["size"], sha256=r["sha256"]) for r in records})
    return pins, b64encode(public[-32:])


def _clean_git_env():
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_NO_LAZY_FETCH"] = "1"
    return env


def _is_shallow_checkout():
    if not (docs.ROOT / ".git").exists():
        return False
    out = subprocess.run(
        ["git", "rev-parse", "--is-shallow-repository"],
        cwd=docs.ROOT,
        env=_clean_git_env(),
        capture_output=True,
        text=True,
    )
    return out.returncode == 0 and out.stdout.strip() == "true"


def _frozen_readme(lines_by_number):
    total = max(lines_by_number)
    rows = [""] * total
    for number, text in lines_by_number.items():
        rows[number - 1] = text
    return ("\n".join(rows) + "\n").encode("utf-8")


def _shallow_baseline_git():
    """Serve only the exact frozen 0.0.67 blobs read by preview.py on shallow clones.

    Reuses identical worktree files and exact reviewed SDK excerpts without
    weakening any SHA-256 selection, registry pin, or publication guard.
    """
    source = docs.BASELINE["source"]
    blobs = {
        "crates/iris-api/README.md": _frozen_readme({
            5: (
                "Rust crate 0.0.9 exposes wire API 0.0.9. See the [panel and text area guide]"
                "(https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PANELS.md) and the "
                "[Markdown notebook example](https://github.com/Alpenl/iris/tree/main/examples/plugins/study) "
                "alongside `examples/plugins/notes` and `examples/plugins/text-preview` in the same checkout. "
                "Use the minimum wire API required by your plugin in its manifest."
            ),
            7: (
                "See the [content panel guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_CONTENT.md) "
                "for rich text, collection reads, scoped editor submissions and optional file uploads."
            ),
            11: (
                "The playback contract separates source row identity, playable media identity and playlist position. "
                "API 0.1.3 also adds optional media details, explicit start intent, timed text and host-rendered "
                "audio views. See the [playback guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PLAYBACK.md)."
            ),
        }),
        "crates/iris-plugin-sdk/README.md": _frozen_readme({
            7: (
                "See the [content panel guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_CONTENT.md) "
                "for the `content` subscription, rich text, incremental collections, scoped editor submissions "
                "and explicit results."
            ),
            11: (
                "Declare the minimum API in the manifest. Use `SourceEntryBuilder::playback_id` for repeated items, "
                "`PageBuilder::revision` for finite groups and `StreamBuilder::playlist_index` to identify the "
                "current occurrence in a returned playlist. The host resolves media on demand. The helpers "
                "`ui::playback::open_with_start` and `ui::playback::set_timed_text` express start intent and attach "
                "a bounded transcript to the active media. See the [source and layout examples]"
                "(https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PLAYBACK.md) for authorization and limits."
            ),
            15: (
                "Use [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) or start a Rust "
                "library. Rust crates `iris-plugin-sdk` and `iris-api` 0.0.9 target wire API 0.0.9 (adding timed "
                "audience activity to timeline metadata). See the [panel and text area guide]"
                "(https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PANELS.md) and the [Markdown notebook example]"
                "(https://github.com/Alpenl/iris/tree/main/examples/plugins/study) alongside `examples/plugins/notes` "
                "and `examples/plugins/text-preview` in the same checkout. Cargo versions track Rust source "
                "compatibility. The manifest declares the minimum wire API. Until both `iris-plugin-sdk` and "
                "`iris-api` are available at the required version on crates.io, use a local checkout. Projects "
                "generated by `scripts/iris-plugin.py init` include both crates under `vendor/`. Commit this "
                "directory with the generated workflow so the same sources are available on CI."
            ),
        }),
        "examples/plugins/study/plugin.json": (docs.ROOT / "examples/plugins/study/plugin.json").read_bytes(),
        "LICENSE-MIT": (docs.ROOT / "LICENSE-MIT").read_bytes(),
        "LICENSE-APACHE": (docs.ROOT / "third_party/gpui_renderer_d3d11/LICENSE-APACHE").read_bytes(),
        "examples/registry.json": (docs.ROOT / "examples/registry.json").read_bytes(),
        "docs/PLUGIN_PANELS.md": (docs.ROOT / "docs/PLUGIN_PANELS.md").read_bytes(),
        "docs/PLUGIN_CONTENT.md": (docs.ROOT / "docs/PLUGIN_CONTENT.md").read_bytes(),
        "docs/PLUGIN_PLAYBACK.md": (docs.ROOT / "docs/PLUGIN_PLAYBACK.md").read_bytes(),
        "crates/iris-updater/update-signing.pub": (docs.ROOT / "crates/iris-updater/update-signing.pub").read_bytes(),
    }

    def fake_git(root, *args, optional=False):
        if args == ("cat-file", "-e", source):
            return b""
        if len(args) == 3 and args[:2] == ("cat-file", "blob") and args[2].startswith(source + ":"):
            rel = args[2].split(":", 1)[1]
            if rel in blobs:
                return blobs[rel]
        if optional:
            return None
        raise ValueError(f"unavailable Git object or history during {' '.join(args[:2])}")

    return fake_git


def _install_frozen_sources_or_fail(cls):
    """Use real Git objects when present; only true shallow clones use the pinned fixture."""
    source = docs.BASELINE["source"]
    if preview.legacy.git(docs.ROOT, "cat-file", "-e", source, optional=True) is not None:
        return
    if not _is_shallow_checkout():
        raise AssertionError(f"frozen commit {source} missing in non-shallow checkout")
    patcher = patch.object(preview.legacy, "git", side_effect=_shallow_baseline_git())
    patcher.start()
    cls.addClassCleanup(patcher.stop)


class SourceTests(unittest.TestCase):
    def test_missing_frozen_sources_never_enable_a_preview(self):
        with patch.object(preview.legacy, "git", side_effect=ValueError("missing object")):
            with self.assertRaisesRegex(ValueError, "missing object"):
                preview.sources()

    def test_a_candidate_cannot_replace_a_released_author_document(self):
        with patch.object(preview.legacy, "git", return_value=docs.read("crates/iris-api/README.md").encode()) as frozen:
            with self.assertRaisesRegex(ValueError, "unreviewed excerpt in crates/iris-api"):
                preview.sources()
            frozen.assert_called_once_with(docs.ROOT, "cat-file", "blob",
                                           docs.BASELINE["source"] + ":crates/iris-api/README.md")

    def test_document_mutations_do_not_enter_the_preview(self):
        # Match the exact document-specific rejection (never a generic shallow git cat-file error).
        for name, before, after, expected in (
            ("README.md", "enable telemetry by default", "disable telemetry by default",
             r"release guide mismatch in README\.md"),
            ("README.zh-CN.md", "默认开启遥测", "默认关闭遥测",
             r"release guide mismatch in README\.zh-CN\.md"),
            ("README.zh-CN.md", "首次安装随附", "自动更新随附",
             r"release guide mismatch in README\.zh-CN\.md"),
            ("README.md", "Iris never modifies", "![restricted](missing.svg) Iris never modifies",
             r"release guide mismatch in README\.md"),
            ("README.md", "Iris never modifies", "[internal](docs/TASKS.md) Iris never modifies",
             r"release guide mismatch in README\.md"),
            ("README.md", "Iris never modifies", "restricted-sample-18 Iris never modifies",
             r"release guide mismatch in README\.md"),
            ("README.md", "macos-arm64.dmg", "macos-x86_64.dmg",
             r"unreviewed excerpt in README\.md"),
            ("README.zh-CN.md", "LGPL 媒体库", "GPL 媒体库",
             r"unreviewed excerpt in README\.zh-CN\.md"),
            ("README.md", "en/guide/install/", "en/guide/gone/",
             r"unreviewed excerpt in README\.md"),
            ("SECURITY.md", "advisories/new", "advisories/new?redirect=elsewhere",
             r"unreviewed excerpt in SECURITY\.md"),
            ("CHANGELOG.md", "Choosing a new playback", "Unreleased playback",
             r"unreviewed excerpt in CHANGELOG\.md"),
            ("docs/GOVERNANCE.md", "../README.md)", "../docs/TASKS.md)",
             r"unapproved publication source"),
        ):
            with self.subTest(name=name, before=before, after=after):
                original = docs.read
                altered = original(name).replace(before, after)
                self.assertNotEqual(altered, original(name))
                with (
                    patch.object(docs, "read", lambda path, a=altered, n=name, o=original: a if path == n else o(path)),
                    patch.object(preview.legacy, "git", side_effect=ValueError("unavailable Git object or history")),
                ):
                    with self.assertRaisesRegex(ValueError, expected):
                        preview.sources()

    def test_shallow_clone_fixture_runs_preview_and_offline_site_without_skipping(self):
        with patch.object(preview.legacy, "git", side_effect=_shallow_baseline_git()):
            selected = preview.sources()
            report = preview.inspect_inputs(selected)
            self.assertEqual(report["player"], "0.0.67")
            self.assertFalse(report["publication_authorized"])
            with tempfile.TemporaryDirectory() as tmp:
                result = preview.export_offline(Path(tmp).resolve() / "site")
                self.assertEqual(len(result["review"]["files"]), 23)
                self.assertFalse(result["downloads_enabled"])

    def test_missing_frozen_commit_in_non_shallow_checkout_fails_closed(self):
        class Dummy:
            @classmethod
            def addClassCleanup(cls, _fn):
                pass

        with (
            patch.object(preview.legacy, "git", return_value=None),
            patch(f"{__name__}._is_shallow_checkout", return_value=False),
        ):
            with self.assertRaisesRegex(AssertionError, "non-shallow checkout"):
                _install_frozen_sources_or_fail(Dummy)


class PreviewTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        _install_frozen_sources_or_fail(cls)
        cls.selected = preview.sources()
        cls.report = preview.inspect_inputs(cls.selected)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.directory = self.root / "r1"
        self.draft, self.review = preview.prepare(self.report, now=100)

    def test_real_export_reads_back_without_engineering_or_wrong_release(self):
        active = self.review
        self.assertEqual(preview.stage(self.directory, self.draft, active, now=500), active.identity)
        self.assertEqual(preview.readback(self.directory, active, now=501), active.identity)
        self.assertFalse(self.report["publication_authorized"])
        self.assertFalse(self.report["installers_verified"])
        self.assertEqual(self.report["old_version"], "0.0.59")
        self.assertEqual(self.report["plugin_minima"]["community.bilibili"],
                         {"min_iris_version": "0.0.63", "api_version": "0.0.9"})
        self.assertEqual(self.report["plugin_minima"]["community.youtube"],
                         {"min_iris_version": "0.0.43", "api_version": "0.0.3"})
        self.assertEqual(len(active.files), 15)
        self.assertEqual(len(self.report["excluded_targets"]), 3)
        for versions in self.report["excluded_targets"].values():
            self.assertIn("0.4.0", versions)
        for name, _, _ in active.files:
            page = (self.directory / name).read_text(encoding="utf-8")
            self.assertIn("codex/iris-next", page)
            for forbidden in ("Unreleased", "0.0.66", "0.0.59", "/main/", "0.1.", "0.4.0", "docs/",
                              "/releases/", "<img", "<script", "community.bilibili", "iris-plugins.github.io"):
                self.assertNotIn(forbidden, page)
        en, zh = (self.draft[f"{lang}/index.html"] for lang in ("en", "zh-CN"))
        for text in ("enable telemetry by default", "sends no sign-in or telemetry", "Privacy mode and Safe Mode",
                     "automatically grants", "manual installs", "require your approval", "Choosing a new playback"):
            self.assertIn(text, en)
        for text in ("默认开启遥测", "不会发起登录或遥测", "隐私模式和安全模式", "自动授予", "新增权限", "缺少获准"):
            self.assertIn(text, zh)
        self.assertNotIn("Choosing a new playback", zh)
        self.assertNotIn("iris-api.html", zh)
        for page in (en, zh):
            self.assertIn("security/advisories/new", page)
            for term in ("MIT", "Apache", "LGPL", "compliance/"):
                self.assertIn(term, page)
            for name in self.report["installers"]:
                self.assertEqual(page.count(name), 1)
        for name in ("iris-api", "iris-plugin-sdk"):
            author = self.draft[f"en/{name}.html"]
            self.assertIn(f"{name} 0.0.9", author)
            self.assertIn("/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97/examples/plugins/study", author)
        for prefix, lang, anchor in (("en/", "en", "first-launch"), ("", "zh-CN", "首次打开")):
            alias = self.draft[f"iris-website/{prefix}guide/install/index.html"]
            self.assertIn(f'/{lang}/index.html#{anchor}"', alias)
            self.assertIn(f'id="{anchor}"', alias)

    def test_wrong_frozen_target_and_licensing_are_rejected(self):
        read = docs.read
        with patch.object(docs, "read", lambda name: "changed" if name == "LICENSE-MIT" else read(name)):
            with self.assertRaisesRegex(ValueError, "license"):
                preview.inspect_inputs(self.selected)
        git = preview.legacy.git

        def wrong_example(*args):
            data = git(*args)
            if args[-1].endswith("study/plugin.json"):
                return data.replace(b'"api_version": "0.0.9"', b'"api_version": "0.0.3"')
            return data

        with patch.object(preview.legacy, "git", wrong_example):
            with self.assertRaisesRegex(ValueError, "study example"):
                preview.inspect_inputs(self.selected)

    def test_frozen_author_guide_mutations_are_rejected(self):
        for name, before, after in (
            ("crates/iris-api/README.md", "tree/main/", "tree/v0.0.59/"),
            ("crates/iris-plugin-sdk/README.md", "target wire API 0.0.9", "target wire API 0.0.8"),
        ):
            with self.subTest(name=name):
                read = preview.release_text
                altered = read(name).replace(before, after)
                self.assertNotEqual(altered, read(name))
                with patch.object(preview, "release_text", lambda path: altered if path == name else read(path)):
                    with self.assertRaisesRegex(ValueError, "unreviewed excerpt in " + name):
                        preview.sources()
        with patch.object(preview.legacy, "git", side_effect=ValueError("missing object")):
            with self.assertRaisesRegex(ValueError, "missing object"):
                preview.inspect_inputs(self.selected)

    def test_unreviewed_text_outside_selected_paragraphs_is_never_exported(self):
        read = docs.read
        unrelated = "\n[internal](docs/TASKS.md)\n![restricted-sample-18](not-reviewed.png)\n"
        with patch.object(docs, "read", lambda p: read(p) + (unrelated if p in docs.GUIDES else "")):
            self.assertEqual(preview.pages(preview.sources(), self.report, 1), self.draft)

    def test_unknown_resources_and_fragments_stop_before_writing(self):
        for mutation in ('<img src="broken.png">', '<meta http-equiv="refresh" content="0;url=elsewhere">',
                         '<link rel="stylesheet" href="https://example.invalid/font.css">',
                         '<a download href="index.html">Verified installer</a>',
                         '<a href="index.html" ping="https://example.invalid/">Continue</a>',
                         '<form action="https://example.invalid/signin"></form>',
                         '<a href="index.html" onclick="location.reload()">Reload</a>',
                         '<a href="https://github.com/Alpenl/iris/releases/latest">bad</a>',
                         '<a href="https://example.invalid">external</a>', '<a href="index.html#L1">stale</a>',
                         '<a href="//example.invalid/index.html">foreign</a>', '<a href="missing.html">broken</a>',
                         '<a href="%2e%2e/private.html">bad</a>', '<a href="index.html?redirect=bad">bad</a>'):
            draft = dict(self.draft)
            draft["en/index.html"] += mutation
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                preview.check_links(draft, self.report)
            with self.assertRaises(ValueError):
                preview.stage(self.directory, draft, self.review, now=500)
            self.assertFalse(self.directory.exists())

    def test_admission_precedes_any_disk_write(self):
        for name, body in (("zh-CN/iris-api.html", self.draft["en/iris-api.html"]),
                           ("en/index.html", self.draft["zh-CN/index.html"]),
                           ("docs/TASKS.html", self.draft["en/index.html"]),
                           ("en/index.html", self.draft["en/index.html"] + "restricted-sample-18")):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "unreviewed"):
                preview.stage(self.directory, {**self.draft, name: body}, self.review, now=121)
            self.assertFalse(self.directory.exists())
        with self.assertRaisesRegex(ValueError, "expired"):
            preview.stage(self.directory, self.draft, self.review, now=self.review.expires)
        self.assertFalse(self.directory.exists())

    def test_cached_content_and_inventory_are_exact(self):
        active = self.review
        preview.stage(self.directory, self.draft, active, now=500)
        for path in ("search.json", "docs/TASKS.md", "zh-CN/iris-api.html", "en/old-download.zip", "image.png"):
            with self.subTest(path=path):
                copy = shutil.copytree(self.directory, self.root / path.replace("/", "-"))
                extra = copy / path
                extra.parent.mkdir(parents=True, exist_ok=True)
                extra.write_bytes(b"restricted-sample-18")
                with self.assertRaises(ValueError):
                    preview.readback(copy, active, now=501)
        page = self.directory / "zh-CN/index.html"
        original = page.read_bytes()
        page.write_bytes(original.replace("默认开启".encode(), "默认关闭".encode()))
        with self.assertRaisesRegex(ValueError, "digest"):
            preview.readback(self.directory, active, now=501)
        page.unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            preview.readback(self.directory, active, now=501)
        other = self.root / "same-bytes.html"
        other.write_bytes(original)
        page.hardlink_to(other)
        with self.assertRaisesRegex(ValueError, "linked"):
            preview.readback(self.directory, active, now=501)
        if os.name != "nt":
            page.unlink()
            page.symlink_to(other)
            with self.assertRaisesRegex(ValueError, "redirected"):
                preview.readback(self.directory, active, now=501)

    def test_withdrawn_and_stale_sites_are_not_recovery_points(self):
        old = self.review
        preview.stage(self.directory, self.draft, old, now=1000)
        recovery = self.root / "recovery"
        withdrawn, active = preview.prepare(self.report, now=1200, previous=old, withdrawn=True)
        preview.stage(recovery, withdrawn, active, now=1200)
        self.assertEqual(active.previous, old.identity)
        self.assertEqual(preview.readback(recovery, active, now=1201), active.identity)
        self.assertEqual(len(withdrawn), 13)
        for name, page in withdrawn.items():
            self.assertNotIn("0.0.67", page)
            self.assertNotIn("releases/", page)
            if name != "index.html":
                self.assertRegex(page, "撤回|withdrawn")
        with self.assertRaises(ValueError):
            preview.readback(self.directory, active, now=1201)
        for now in (1199, active.expires, active.expires + 1):
            with self.subTest(now=now), self.assertRaises(ValueError):
                preview.readback(recovery, active, now=now)
        with self.assertRaisesRegex(ValueError, "withdrawn version"):
            preview.prepare(self.report, now=1202, previous=active)
        with self.assertRaisesRegex(ValueError, "clock rollback"):
            preview.prepare(self.report, now=1199, previous=active, withdrawn=True)
        with self.assertRaisesRegex(ValueError, "unreviewed"):
            preview.stage(self.root / "r3", self.draft, active, now=1202)
        cached = "iris-website/en/guide/install/index.html"
        shutil.copyfile(self.directory / cached, recovery / cached)
        with self.assertRaises(ValueError):
            preview.readback(recovery, active, now=1201)

    def test_verified_assets_and_signed_erratum(self):
        binary = _openssl_with_ed25519_rawin()
        if binary is None:
            self.skipTest("full signed replay requires an OpenSSL with Ed25519 -rawin")
        old = {"en": "All installations ask for permission.", "zh-CN": "所有安装都要确认权限。"}
        notes = "\n".join([*old.values(), "restricted-sample-18"])
        player, keys = signed_fixture(self.root, binary, notes)
        folder = self.root / "player"
        signed = (folder / "latest.json").read_bytes()
        signature = (folder / "latest.json.sig").read_bytes()
        env = {"PATH": str(Path(binary).parent) + os.pathsep + os.environ["PATH"]}
        with patch.dict(os.environ, env):
            checked = preview.verify_downloads(self.root, player, keys)
            self.assertEqual(checked, signed)
            preview.stage(self.directory, self.draft, self.review, now=100)
            report = dict(self.report, installers_verified=True, manifest_sha256=player["manifest_sha256"],
                          installers={name: player["downloads"][name] for name in self.report["installers"]})
            options = dict(verified_manifest=checked, reviewed_notes=old, decision="M0-4h", issued="2026-12-29")
            draft, active = preview.prepare(report, now=101, previous=self.review, erratum=options)
            r2 = self.root / "r2"
            preview.stage(r2, draft, active, now=101)
            self.assertEqual(len(active.files), 19)
            for lang, excerpt in old.items():
                history = draft[f"{lang}/history.html"]
                fixed = draft[f"{lang}/erratum.html"]
                self.assertIn(excerpt, history)
                self.assertIn("erratum.html", history)
                self.assertIn("history.html", fixed)
                self.assertIn("index.html#plugins", fixed)
                self.assertIn("M0-4h", fixed)
                self.assertIn("ADR 0005 §3", fixed)
                self.assertIn(player["manifest_sha256"], fixed)
                self.assertRegex(fixed, "自动授予|automatically grants")
                self.assertNotIn(excerpt, fixed)
                self.assertEqual(draft[f"{lang}/index.html"].count("/releases/download/v0.0.67/"), 6)
            self.assertNotIn("restricted-sample-18", "".join(draft.values()))
            self.assertEqual((folder / "latest.json").read_bytes(), signed)
            self.assertEqual((folder / "latest.json.sig").read_bytes(), signature)
            self.assertEqual(preview.verify_downloads(self.root, player, keys), signed)
            with self.assertRaisesRegex(ValueError, "unreviewed"):
                preview.prepare(report, now=102, previous=active,
                                erratum=dict(options, reviewed_notes=dict(old, en="new text")))
            with self.assertRaisesRegex(ValueError, "lost correction"):
                preview.prepare(report, now=102, previous=active)
            with self.assertRaisesRegex(ValueError, "wrong signed manifest"):
                preview.prepare(report, now=102, previous=active,
                                erratum=dict(options, verified_manifest=checked + b"\n"))
            with self.assertRaisesRegex(ValueError, "signature"):
                preview.verify_downloads(self.root, player, b64encode(bytes(32)))
            package = folder / "Iris-0.0.67-macos-arm64.dmg"
            package.write_bytes(package.read_bytes()[::-1])
            with self.assertRaisesRegex(ValueError, "digest"):
                preview.verify_downloads(self.root, player, keys)
            package.unlink()
            with self.assertRaisesRegex(ValueError, "incomplete"):
                preview.verify_downloads(self.root, player, keys)


class OfflineSiteTests(test_next_install._Fixture):
    @classmethod
    def setUpClass(cls):
        _install_frozen_sources_or_fail(cls)

    def test_bilingual_tree_is_self_contained_and_cannot_advertise_unverified_files(self):
        result = preview.export_offline(self.out)
        self.assertEqual(Path(result["index"]), self.out / "index.html")
        self.assertFalse(result["downloads_enabled"] or result["publication_authorized"])
        self.assertTrue(result["manual_review_required"])
        self.assertFalse(result["installation_verified"] or result["signatures_checked"] or result["release_eligible"])
        self.assertIsNone(result["candidate"])
        self.assertEqual(len(result["review"]["files"]), 23)
        self.assertEqual(len(result["historical_minimums"]), 6)
        for name, _, checksum in result["review"]["files"]:
            page = (self.out / name).read_text(encoding="utf-8")
            self.assertEqual(preview.digest(page), checksum)
            self.assertTrue(name.endswith(".html"))
            self.assertNotRegex(page, r"https?:|<script|<iframe|<form|<img|/Users/|docs/|\.exe|\.dmg")
            self.assertIn("default-src 'none'", page)
            self.assertIn("Downloads disabled" if 'lang="en"' in page.split("<head>")[0] else "不可下载", page)
        for locale, other in (("en", "zh-Hans"), ("zh-Hans", "en")):
            def read(key):
                return (self.out / locale / f"{key}.html").read_text(encoding="utf-8")
            for page in ("index", "guide", "privacy", "recovery", "licenses", "history"):
                self.assertIn(f'href="../{other}/{page}.html"', read(page))
            for term in ("macos-arm64", "macos-x86_64", "windows-x86_64", "linux-x86_64", "AppImage", "DMG", "ZIP"):
                self.assertIn(term, read("index"))
            for term in ("iris.guides 0.0.7", "iris.webdav 0.0.13", "0.0.9", "Wayland", "X11"):
                self.assertIn(term, read("guide"))
            for term in ("Alpenl", "MIT", "Apache-2.0", "LGPL", "compliance/"):
                self.assertIn(term, read("licenses"))
            for term in ("0.0.59", "0.0.67", "community.youtube", "Iris 0.0.43", "API 0.0.3", "Iris 0.0.63"):
                self.assertIn(term, read("history"))
            self.assertIn("off by default" if locale == "en" else "默认关闭", read("privacy"))
            self.assertIn("enable telemetry by default" if locale == "en" else "默认开启遥测", read("history"))
            self.assertIn("Account &amp; diagnostics" if locale == "en" else "账号与诊断", read("history"))
        with self.assertRaises(FileExistsError):
            preview.export_offline(self.out)

    def test_valid_internal_paths_cannot_replace_an_approved_destination_or_wording(self):
        draft, review, _ = preview.prepare_offline(now=50)
        with self.assertRaisesRegex(ValueError, "unreachable"):
            preview.check_links({**draft, "unused.html": draft["index.html"]}, {}, offline=True)
        for before, replacement in (
            ("Downloads disabled", "Signed download available"),
            ('href="guide.html"', 'href="history.html"'),
            ('href="guide.html"', 'href="missing.html"'),
            ('href="guide.html"', 'href="index.html#missing"'),
            ('href="guide.html"', f'href="{preview.REPORT}"'),
            ("color-scheme: light dark", "background: url(https://example.invalid/)"),
        ):
            changed = dict(draft)
            changed["en/index.html"] = draft["en/index.html"].replace(before, replacement)
            self.assertNotEqual(changed, draft)
            with self.subTest(replacement=replacement):
                if "missing" in replacement or "https:" in replacement:
                    with self.assertRaises(ValueError):
                        preview.check_links(changed, {}, offline=True)
                with self.assertRaisesRegex(ValueError, "unreviewed"):
                    preview.stage(self.out, changed, review, now=51)
                self.assertFalse(self.out.exists())

    def test_withdrawals_cover_both_languages_and_stale_historical_routes(self):
        normal, before, _ = preview.prepare_offline(now=50)
        pages, active, _ = preview.prepare_offline(now=50, withdrawn=["windows-x86_64"])
        self.assertEqual(active.previous, before.identity)
        self.assertTrue(active.withdrawn)
        preview.stage(self.out, pages, active, now=51)
        for lang in ("en", "zh-Hans"):
            home = pages[f"{lang}/index.html"]
            self.assertIn("recovery.html#withdrawal", home)
            self.assertNotIn("Setup / ZIP" if lang == "en" else "安装程序 / ZIP", home)
            self.assertIn("DMG / ZIP", home)
            self.assertIn("Windows x64", pages[f"{lang}/recovery.html"])
            self.assertNotIn("Windows Setup" if lang == "en" else "Windows 的安装程序",
                             pages[f"{lang}/guide.html"])
            self.assertNotIn('id="install-windows-x86_64"', pages[f"{lang}/guide.html"])
            self.assertIn('id="install-linux-x86_64"', pages[f"{lang}/guide.html"])
            for route in ("getting-started", "install", "plugins", "privacy", "whats-new"):
                self.assertIn(f"/guide/{route}/index.html", pages[f"{lang}/history.html"])
        for name, page in pages.items():
            if name.startswith("iris-website/"):
                self.assertIn("recovery.html#withdrawal", page)
        alias = "iris-website/en/guide/install/index.html"
        (self.out / alias).write_bytes(normal[alias].encode())
        with self.assertRaises(ValueError):
            preview.readback(self.out, active, now=52)
        paused, _, details = preview.prepare_offline(now=53, withdrawn=["all"])
        self.assertEqual(len(details["withdrawn"]), 4)
        self.assertNotIn("DMG / ZIP", paused["index.html"])
        for invalid in (["all", "linux-x86_64"], ["macos"], ["macos-arm64", "macos-arm64"]):
            with self.assertRaisesRegex(ValueError, "withdrawal"):
                preview.prepare_offline(now=53, withdrawn=invalid)

    def test_local_assembly_is_checked_before_render_and_never_exported(self):
        result, digest = self.stage(self.source())
        site = self.root / "site"
        info = preview.export_offline(site, [(self.out, digest)])
        self.assertEqual(info["assemblies"], {"windows-x86_64": {"windows-setup": digest}})
        self.assertFalse(info["downloads_enabled"])
        home = (site / "en/index.html").read_text(encoding="utf-8")
        self.assertIn("Unsigned layout checked", home)
        self.assertIn("dev · 0.0.68 · build 7", home)
        self.assertNotIn(str(self.root), home)
        self.assertNotIn(result["commit"], home)
        self.assertFalse(list(site.rglob("*.exe")))
        with self.assertRaises(ValueError):
            preview.export_offline(self.out / "nested", [(self.out, digest)])
        with self.assertRaises(ValueError):
            preview.export_offline(self.root / "mismatch", [(self.out, "0" * 64)])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            preview.export_offline(self.root / "duplicate", [(self.out, digest)] * 2)
        old = self.out
        self.out = self.root / "different"
        _, other = self.stage(self.source(channel="preview"))
        with self.assertRaisesRegex(ValueError, "mixed candidate"):
            preview.export_offline(self.root / "mixed", [(old, digest), (self.out, other)])
        executable = next(old.rglob("iris.exe"))
        executable.unlink()
        with self.assertRaises((OSError, ValueError)):
            preview.export_offline(self.root / "absent", [(old, digest)])
        for folder in ("mismatch", "absent", "mixed", "duplicate"):
            self.assertFalse((self.root / folder).exists())

    def test_cached_guide_or_recovery_from_another_build_must_not_match(self):
        manifest = self.source()
        _, first = self.stage(manifest)
        old, _, _ = preview.prepare_offline(now=50, assemblies=[(self.out, first)])
        self.out = self.root / "later"
        _, second = self.stage(dict(manifest, build=8))
        updated, current, _ = preview.prepare_offline(now=50, assemblies=[(self.out, second)])
        directory = self.root / "site"
        preview.stage(directory, updated, current, now=51)
        for path in ("en/guide.html", "zh-Hans/recovery.html", "iris-website/en/guide/install/index.html"):
            with self.subTest(path=path):
                (directory / path).write_bytes(old[path].encode())
                with self.assertRaises(ValueError):
                    preview.readback(directory, current, now=52)
                (directory / path).write_bytes(updated[path].encode())
        self.assertEqual(preview.readback(directory, current, now=52), current.identity)

    def _seven(self):
        # These bytes deliberately contain no actual executable or publisher material.
        # A digest check must never make a signature or installation claim.
        build = "Iris-Next-stable-0.0.68-b23-"
        names = {
            "windows-x64-installer": "windows-x86_64-setup.exe", "windows-x64-zip": "windows-x86_64.zip",
            "macos-arm64-dmg": "macos-arm64.dmg", "macos-arm64-zip": "macos-arm64.zip",
            "macos-x64-dmg": "macos-x86_64.dmg", "macos-x64-zip": "macos-x86_64.zip",
            "linux-x64-appimage": "linux-x86_64.AppImage",
        }
        records = {}
        for role, suffix in names.items():
            raw = ("offline test data only " + role).encode()
            (self.payload / (build + suffix)).write_bytes(raw)
            records[build + suffix] = dict(role=role, sha256=sha256(raw).hexdigest(), size=len(raw))
        manifest = dict(schema=1, revision="a1" * 20, version="0.0.68", build=23, channel="stable",
                        legacy_notice=False, files=records)
        return build, names, records, manifest

    def test_seven_local_files_are_bound_to_reviewed_roles_and_never_turned_into_downloads(self):
        build, names, records, manifest = self._seven()

        def inputs(**changes):
            # The private fields of the artifact inventory must stay out of the preview.
            raw = json.dumps(dict(redelivery=dict(manifest, **changes), note="restricted-sample-18")).encode()
            self.build.write_bytes(raw)
            return self.payload, self.build, sha256(raw).hexdigest()

        files = inputs()
        result = preview.export_offline(self.out, packages=files)
        self.assertEqual(set(result["packages"]), names.keys())
        self.assertFalse(result["downloads_enabled"])
        for lang in ("en", "zh-Hans"):
            page = (self.out / lang / "index.html").read_text(encoding="utf-8")
            for name, row in records.items():
                self.assertEqual(page.count(name), 1)
                self.assertIn(row["sha256"], page)
                self.assertNotIn('href="' + name, page)
            self.assertNotIn("restricted-sample-18", page)
            self.assertIn("signatures" if lang == "en" else "签名", page)
        withdrawn, _, _ = preview.prepare_offline(now=50, packages=files, withdrawn=["macos-arm64"])
        for path, page in withdrawn.items():
            self.assertNotIn(build + "macos-arm64", page, path)
        self.assertIn(build + "macos-x86_64.dmg", withdrawn["index.html"])
        bad = self.root / "bad"
        for changes in (dict(channel="preview"), dict(build=24), dict(legacy_notice=True), dict(files={}),
                        dict(revision="0" * 40), dict(revision=docs.BASELINE["source"]),
                        dict(files={**records, build + "macos-arm64.dmg": records[build + "macos-x86_64.dmg"]})):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                preview.export_offline(bad, packages=inputs(**changes))
        files = inputs()
        with self.assertRaises(ValueError):
            preview.export_offline(bad, packages=(*files[:2], "0" * 64))
        target = self.payload / (build + "linux-x86_64.AppImage")
        target.write_bytes(target.read_bytes()[::-1])
        with self.assertRaisesRegex(ValueError, "digest"):
            preview.export_offline(bad, packages=files)
        target.unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            preview.export_offline(bad, packages=files)
        self.assertFalse(bad.exists())

    def _candidate(self, tag="stable-v0.0.68"):
        _, _, records, source = self._seven()
        source.update(repository="test-only/offline-review", tag=tag)
        base = f"https://github.com/{source['repository']}/releases/"
        prefix = f"{base}download/{tag}/"
        assets = []
        for name, row in records.items():
            row["url"] = prefix + name
            assets.append(dict(name=name, url=row["url"], sha256=row["sha256"], size=row["size"]))
        return source, dict(schema=1, tag=tag, html_url=base + "tag/" + tag, version="0.0.68", assets=assets,
                            notes="private-note-never-export"), prefix

    def _pin(self, source, feed, prefix):
        # Local unsigned data. Re-pin even malformed documents to test the contents independently.
        raw = feed if isinstance(feed, bytes) else json.dumps(feed).encode()
        (self.payload / "offline.json").write_bytes(raw)
        source["files"]["offline.json"] = dict(role="manifest", url=prefix + "offline.json", size=len(raw),
                                                sha256=sha256(raw).hexdigest())
        data = json.dumps(dict(redelivery=source)).encode()
        self.build.write_bytes(data)
        return self.payload, self.build, sha256(data).hexdigest()

    def test_local_asset_check_and_cached_single_platform_withdrawal(self):
        source, feed, prefix = self._candidate()
        inputs = self._pin(source, feed, prefix)
        args = ["--packages", *map(str, inputs), "--check-manifest", "--withdraw", "macos-arm64"]
        with redirect_stdout(StringIO()) as out:
            preview.main(["--offline", str(self.out), *args])
        result = json.loads(out.getvalue())
        self.assertTrue(result["asset_fields_checked"])
        self.assertEqual(result["manifest_sha256"], source["files"]["offline.json"]["sha256"])
        self.assertFalse(result["cache_only"])
        for flag in ("manifest_signature_checked", "platform_signatures_checked", "signatures_checked",
                     "release_eligible", "feed_decoded", "public_fetch_verified", "downloads_enabled"):
            self.assertIs(result[flag], False)
        pages = {n: (self.out / n).read_text(encoding="utf-8") for n, _, _ in result["review"]["files"]}
        for name, page in pages.items():
            self.assertNotIn("private-note-never-export", page, name)
            self.assertNotIn("https:", page, name)
            self.assertNotIn("install-macos-arm64", page, name)
            self.assertNotIn("macos-arm64.dmg", page, name)
            self.assertIn("0.0.68", page, name)
        for lang in ("zh-Hans", "en"):
            home = pages[f"{lang}/index.html"]
            self.assertIn("macos-x86_64.dmg", home)
            self.assertIn("recovery.html#withdrawal", home)
            self.assertIn("guide.html#install-macos-x86_64", home)
            self.assertIn('id="install-macos-x86_64"', pages[f"{lang}/guide.html"])
            self.assertIn("未核对清单签名" if lang == "zh-Hans" else "signature was not checked", home)
        stamps = {n: (self.out / n).stat().st_mtime_ns for n in pages}
        with redirect_stdout(StringIO()) as out:
            preview.main(["--check-site", str(self.out), *args])
        self.assertTrue(json.loads(out.getvalue())["cache_only"])
        self.assertEqual(stamps, {n: (self.out / n).stat().st_mtime_ns for n in pages})
        with self.assertRaises(ValueError):
            preview.export_offline(self.out, packages=inputs, check_manifest=True, check_site=True)
        # A refreshed inventory can differ outside the seven desktop roles.
        changed = self._pin(dict(source, enabled=[]), feed, prefix)
        with self.assertRaises(ValueError):
            preview.export_offline(self.out, packages=changed, check_manifest=True,
                                   withdrawn=["macos-arm64"], check_site=True)
        revised = self._pin(source, dict(feed, notes="changed"), prefix)
        with self.assertRaises(ValueError):
            preview.export_offline(self.out, packages=revised, check_manifest=True,
                                   withdrawn=["macos-arm64"], check_site=True)
        for lang in ("zh-Hans", "en"):
            self.assertIn(result["manifest_sha256"], pages[f"{lang}/index.html"])

    def test_repinning_a_stale_or_ambiguous_manifest_does_not_make_its_entries_match(self):
        source, feed, prefix = self._candidate()
        first, *rest = feed["assets"]
        wrong = [dict(feed, version="0.0.67"), dict(feed, schema=True), dict(feed, tag="preview"),
                 dict(feed, html_url=feed["html_url"] + "/other"), dict(feed, channel="dev"),
                 dict(feed, assets=rest), dict(feed, assets=[rest[0], *rest]),
                 b"not an asset document", b'{"schema":2,' + json.dumps(feed).encode()[1:]]
        for change in (dict(name=first["name"].replace("b23", "b24")), dict(size=True), dict(sha256="0" * 64),
                       dict(role="windows-x64-zip"), dict(platform="macos-arm64"), dict(url=rest[0]["url"])):
            wrong.append(dict(feed, assets=[dict(first, **change), *rest]))
        for index, document in enumerate(wrong):
            with self.subTest(index=index), self.assertRaises(ValueError):
                site_delivery.package_files(self._pin(source, document, prefix), docs.BASELINE["source"], True)
        for tag in ("preview", "stable-v0.0.67", "latest"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                site_delivery.package_files(self._pin(*self._candidate(tag)), docs.BASELINE["source"], True)
        inputs = self._pin(source, feed, prefix)
        with self.assertRaises(ValueError):
            preview.export_offline(self.out, packages=inputs)
        path = self.payload / "offline.json"
        path.write_bytes(path.read_bytes()[::-1])
        with self.assertRaisesRegex(ValueError, "digest"):
            preview.export_offline(self.out, packages=inputs, check_manifest=True)
        path.unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            preview.export_offline(self.out, packages=inputs, check_manifest=True)
        self.assertFalse(self.out.exists())

    def _delta(self, source, feed, prefix, platform, kind, full=None):
        name = f"Iris-Next-0.0.67-to-0.0.68-{platform}.delta.zip"
        program, raw, tree = delta_fixture(platform)
        package = next(a for a in feed["assets"] if a["name"].endswith("-" + platform + ".zip"))
        (self.payload / package["name"]).write_bytes(program)
        for row in (package, source["files"][package["name"]]):
            row.update(size=len(program), sha256=sha256(program).hexdigest())
        (self.payload / name).write_bytes(raw)
        item = dict(url=prefix + name, size=len(raw), sha256=sha256(raw).hexdigest(),
                    from_version="0.0.67", platform=platform, target_kind=kind,
                    full_size=full or len(program), target_tree_sha256=tree)
        source["files"][name] = dict(role="delta", **item)
        return dict(item, name=name)

    def test_windows_delta_uses_smaller_of_setup_and_zip_like_release_builder(self):
        source, feed, prefix = self._candidate()
        setup = next(a for a in feed["assets"] if a["name"].endswith("-setup.exe"))
        raw = b"small test" * 100
        (self.payload / setup["name"]).write_bytes(raw)
        for row in (setup, source["files"][setup["name"]]):
            row.update(size=len(raw), sha256=sha256(raw).hexdigest())
        delta = self._delta(source, feed, prefix, "windows-x86_64", "windows_dir", len(raw))
        feed["deltas"] = [dict(delta, inno_compatible=True)]
        with self.assertRaises(ValueError):
            site_delivery.package_files(self._pin(source, feed, prefix), docs.BASELINE["source"], True)
        source["files"][delta["name"]]["inno_compatible"] = True
        site_delivery.package_files(self._pin(source, feed, prefix), docs.BASELINE["source"], True)
        full = next(a["size"] for a in feed["assets"] if a["name"].endswith("-windows-x86_64.zip"))
        self.assertGreater(full, len(raw))
        feed["deltas"][0]["full_size"] = full
        with self.assertRaises(ValueError):
            site_delivery.package_files(self._pin(source, feed, prefix), docs.BASELINE["source"], True)

    def test_delta_must_match_the_physical_file_and_the_correct_update_zip(self):
        source, feed, prefix = self._candidate()
        delta = self._delta(source, feed, prefix, "macos-arm64", "mac_app_zip")
        full = delta["full_size"]

        def check(deltas):
            inputs = self._pin(source, dict(feed, deltas=deltas), prefix)
            return site_delivery.package_files(inputs, docs.BASELINE["source"], True)

        self.assertEqual(check([delta])[0], ("0.0.68", 23, source["revision"], "stable"))
        for change in (dict(from_version="0.0.68"), dict(platform="macos-x86_64"), dict(platform="linux-x86_64"),
                       dict(inno_compatible=True), dict(full_size=full + 1), dict(target_kind="windows_dir"),
                       dict(target_tree_sha256="0"), dict(target_tree_sha256="f" * 64), dict(size=3)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                check([dict(delta, **change)])
        source["files"][delta["name"]]["target_tree_sha256"] = "f" * 64
        with self.assertRaisesRegex(ValueError, "delta payload"):
            check([dict(delta, target_tree_sha256="f" * 64)])
        source["files"][delta["name"]]["target_tree_sha256"] = delta["target_tree_sha256"]
        with self.assertRaises(ValueError):
            check([])
        (self.payload / delta["name"]).unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            check([delta])

    def test_no_incomplete_signed_or_local_review_can_fall_back_to_an_empty_site(self):
        missing = str(self.root / "missing")
        for options, status in ((["--captures", missing], 2), (["--check-manifest"], 2),
                                (["--publishers", missing], 2), (["--publishers-sha256", "unknown"], 2), (
            ["--captures", str(self.payload), "--receipt", missing, "--artifact", missing, "--support", missing,
             "--next-keys", missing, "--receipt-sha256", "unknown", "--next-keys-sha256", "unknown",
             "--revision", "unknown", "--version", "unknown", "--build", "0"], 1)):
            with self.subTest(options=options), redirect_stderr(StringIO()) as err, self.assertRaises(SystemExit) as exit:
                preview.main(["--offline", str(self.out), *options])
            self.assertEqual(exit.exception.code, status)
            self.assertNotIn(missing, err.getvalue())
            self.assertFalse(self.out.exists())


if __name__ == "__main__":
    # Generic shallow checks can still run source challenges. The standalone
    # rehearsal must not report success without frozen objects or signed replay.
    result = unittest.main(exit=False).result
    raise SystemExit(0 if result.testsRun and result.wasSuccessful() and not result.skipped else 1)
