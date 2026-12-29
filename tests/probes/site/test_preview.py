"""Offline source, export and cache challenges for M0-4h and M5-1h."""
from base64 import b64encode
from hashlib import sha256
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
from scripts import test_user_docs as docs
from scripts.test_package import _openssl_with_ed25519_rawin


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
        for name, before, after in (
            ("README.md", "enable telemetry by default", "disable telemetry by default"),
            ("README.zh-CN.md", "默认开启遥测", "默认关闭遥测"),
            ("README.zh-CN.md", "首次安装随附", "自动更新随附"),
            ("README.md", "Iris never modifies", "![restricted](missing.svg) Iris never modifies"),
            ("README.md", "Iris never modifies", "[internal](docs/TASKS.md) Iris never modifies"),
            ("README.md", "Iris never modifies", "restricted-sample-18 Iris never modifies"),
            ("README.md", "macos-arm64.dmg", "macos-x86_64.dmg"),
            ("README.zh-CN.md", "LGPL 媒体库", "GPL 媒体库"),
            ("README.md", "en/guide/install/", "en/guide/gone/"),
            ("SECURITY.md", "advisories/new", "advisories/new?redirect=elsewhere"),
            ("CHANGELOG.md", "Choosing a new playback", "Unreleased playback"),
            ("docs/GOVERNANCE.md", "../README.md)", "../docs/TASKS.md)"),
        ):
            with self.subTest(name=name, before=before, after=after):
                original = docs.read
                altered = original(name).replace(before, after)
                self.assertNotEqual(altered, original(name))
                with patch.object(docs, "read", lambda path: altered if path == name else original(path)):
                    with self.assertRaises(ValueError):
                        preview.sources()


class PreviewTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if preview.legacy.git(docs.ROOT, "cat-file", "-e", docs.BASELINE["source"], optional=True) is None:
            raise unittest.SkipTest("missing frozen checkout, run the full probe with local release objects")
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


if __name__ == "__main__":
    # Generic shallow checks can still run source challenges. The standalone
    # rehearsal must not report success without frozen objects or signed replay.
    result = unittest.main(exit=False).result
    raise SystemExit(0 if result.testsRun and result.wasSuccessful() and not result.skipped else 1)
