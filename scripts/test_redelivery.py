"""Synthetic handoffs only. No downloads, installations, release accounts or trusted keys."""
import base64
import contextlib
from copy import deepcopy
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
import zipfile

if __package__:
    from . import iris_evidence as evidence
    from . import iris_tasks as tasks
    from .test_package import _openssl_with_ed25519_rawin
    from .release import publish_release
    from .release import redelivery as tool
else:
    import iris_evidence as evidence
    import iris_tasks as tasks
    from test_package import _openssl_with_ed25519_rawin
    from release import publish_release
    from release import redelivery as tool


def encode(value):
    return (json.dumps(value, sort_keys=True) + "\n").encode()


def digest(raw):
    return sha256(raw).hexdigest()


def archive(comment=b""):
    result = io.BytesIO()
    with zipfile.ZipFile(result, "w") as z:
        z.writestr(zipfile.ZipInfo("Iris Next/iris.exe"), b"identical test payload")
        z.comment = comment
    return result.getvalue()


def plugin_archive(pid, version="0.0.1", minimum="0.0.68"):
    result = io.BytesIO()
    with zipfile.ZipFile(result, "w") as archive:
        manifest = dict(id=pid, version=version, min_iris_version=minimum)
        archive.writestr(zipfile.ZipInfo("plugin.json"), encode(manifest))
    return result.getvalue()


def delta_fixture(platform):
    """An independently computed copy-only delta over a tiny, inert archive."""
    windows = platform.startswith("windows")
    root = "Iris Next" if windows else "Iris Next.app"
    path = "iris.exe" if windows else "Contents/MacOS/iris"
    data = platform.encode().ljust(2048, b".")
    program = io.BytesIO()
    with zipfile.ZipFile(program, "w") as archive:
        info = zipfile.ZipInfo(root + "/" + path)
        info.create_system = 3
        info.external_attr = 0o100755 << 16
        archive.writestr(info, data)
    row = dict(op="copy", path=path, size=len(data), sha256=digest(data), mode=0o755)
    tree = digest(f'F\t{path}\t{len(data)}\t{digest(data)}\n'.encode())
    delta = io.BytesIO()
    with zipfile.ZipFile(delta, "w") as archive:
        archive.writestr("delta-manifest.json", encode(dict(schema=1, from_version="0.0.67", to_version="0.0.68",
                         platform=platform, root_dir=root, entries=[row], deleted=[])))
    return program.getvalue(), delta.getvalue(), tree


def support_snapshot(revision, enabled, files):
    """Locally pinned fixtures. No official IDs or author approvals are inferred."""
    root = Path(__file__).resolve().parents[1]
    registry = json.loads((root / "examples/registry.json").read_bytes())
    frozen = json.loads((root / "scripts/fixtures/iris-legacy-release.json").read_bytes())
    index = json.loads((root / "Resources/Plugins/index.json").read_bytes())
    bundled = {row["id"]: dict(version=row["version"], sha256=row["sha256"])
               for row in index["packages"]}
    official = {row["role"]: dict(id="fixture." + row["role"], version="0.0.1",
                                 sha256=row["sha256"], url=row["url"])
                for row in files.values() if row["role"].startswith("official-")}
    community = {}
    for entry in registry["entries"]:
        pin = frozen["community"][entry["id"]]
        community[entry["id"]] = dict(version=pin["tag"][1:], sha256=pin["sha256"],
                                      github_spec=entry["github_spec"])
    return dict(schema=1, revision=revision, enabled=list(enabled), registry=registry,
                pptx="included" if "M3-2f" in enabled else "deferred", discovery=None,
                bundled=bundled, official=official, community=community)


class Redelivery(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Use a disposable test key and the real verifier. Never load a signing environment variable.
        # The system executable on macOS can create the key yet lack -rawin.
        # Use the same capable installation for all signing and readback steps.
        binary = _openssl_with_ed25519_rawin()
        if binary is None:
            raise RuntimeError("Redelivery tests require OpenSSL with Ed25519 and pkeyutl -rawin")
        selected = Path(binary).resolve()
        env = patch.dict(os.environ, PATH=str(Path(binary).absolute().parent) + os.pathsep + os.environ.get("PATH", ""))
        env.start()
        cls.addClassCleanup(env.stop)
        if Path(tool.shutil.which("openssl") or "").resolve() != selected:
            raise RuntimeError("OpenSSL on the test PATH differs from the selected signer")
        pem = subprocess.run([binary, "genpkey", "-algorithm", "ed25519"],
                             capture_output=True, check=True).stdout
        public = subprocess.run([binary, "pkey", "-pubout", "-outform", "DER"], input=pem,
                                capture_output=True, check=True).stdout[-32:]
        cls.keys = base64.b64encode(public) + b"\n"
        cls.binary, cls.pem, cls.public = binary, pem.decode(), public

    def sign(self, raw):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "feed"
            path.write_bytes(raw)
            return publish_release.sign.sign_manifest(path, self.pem, [self.public], self.binary)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.readback = self.root / "readback"
        self.revision = "7" * 40
        self.identity = dict(schema=1, revision=self.revision, version="0.0.68", build=23,
                             channel="stable", legacy_notice=False)
        self.repository = "test-only/isolated-next"
        self.tag = "stable-v0.0.68"
        self.site = "https://github.com/" + self.repository + "/releases/download/" + self.tag + "/"
        stem = "Iris-Next-stable-0.0.68-b23-"
        self.packages = {
            "windows-x64-installer": stem + "windows-x86_64-setup.exe",
            "windows-x64-zip": stem + "windows-x86_64.zip",
            "macos-arm64-dmg": stem + "macos-arm64.dmg",
            "macos-arm64-zip": stem + "macos-arm64.zip",
            "macos-x64-dmg": stem + "macos-x86_64.dmg",
            "macos-x64-zip": stem + "macos-x86_64.zip",
            "linux-x64-appimage": stem + "linux-x86_64.AppImage",
        }
        labels = self.packages | {
            "manifest": "next-feed", "signature": "next-feed.sig",
            "iris-source": "iris.tar.gz", "rust-source": "rust.tar.gz", "media-source": "media.tar.gz",
            "sdk": "sdk.crate", "official-documents": "documents.irisplugin",
            "official-highlights": "highlights.irisplugin", "official-culling": "culling.irisplugin",
            "official-notes": "notes.irisplugin", "component:M3-2f": "slides.bin",
            "entry-en": "en.html", "entry-zh-Hans": "zh.html",
            "recovery-en": "recovery-en.html", "recovery-zh-Hans": "recovery-zh.html",
        }
        self.bytes = {name: ("fixture " + role).encode() for role, name in labels.items()}
        for role, name in labels.items():
            if role.startswith("official-"):
                self.bytes[name] = plugin_archive("fixture." + role)
        self.zip = self.packages["windows-x64-zip"]
        self.bytes[self.zip] = archive()
        self.feed = dict(schema=1, version=self.identity["version"], tag=self.tag,
                         html_url=f"https://github.com/{self.repository}/releases/tag/{self.tag}",
                         assets=[dict(name=name, url=self.site + name, size=len(self.bytes[name]),
                                      sha256=digest(self.bytes[name])) for name in self.packages.values()])
        self.manifest = self.bytes["next-feed"] = encode(self.feed)
        self.bytes["next-feed.sig"] = self.sign(self.manifest)
        self.files = {}
        for role, name in labels.items():
            host = "https://example.invalid/" if role.startswith(("entry-", "recovery-")) else self.site
            raw = self.bytes[name]
            self.files[name] = dict(role=role, size=len(raw), sha256=digest(raw), url=host + name)
        self.delivery = dict(self.identity, repository=self.repository, tag=self.tag, enabled=["M3-2f"],
                             files=self.files)
        self.controls = {"redelivery": self.delivery, "other_internal_records": []}
        self.snapshots = {}
        for lang in ("en", "zh-Hans"):
            folder = self.readback / lang
            folder.mkdir(parents=True)
            urls = {}
            for name, row in self.files.items():
                if row["role"].startswith(("entry-", "recovery-")) and not row["role"].endswith("-" + lang):
                    continue
                (folder / name).write_bytes(self.bytes[name])
                urls[name] = row["url"]
            self.snapshots[lang] = dict(self.identity, locale=lang, files=urls)
            (folder / "capture.json").write_bytes(encode(self.snapshots[lang]))
        self.support = encode(support_snapshot(self.revision, self.delivery["enabled"], self.files))
        (self.root / "support").write_bytes(self.support)
        (self.root / "keys").write_bytes(self.keys)
        self.receipt = dict(schema=1, task="M5-2b", base="5" * 40, revision=self.revision, dirty=False,
                            scope="发行", run_id="test-only", review_id="test-review",
                            performed_by="fixture-a", reviewed_by="fixture-b", reviewed_on="2026-01-01",
                            enabled=["M3-2f"], support_sha256=digest(self.support), coverage_sha256="4" * 64,
                            packages={k: self.files[n]["sha256"] for k, n in self.packages.items()},
                            checks=[dict(id=key, matched=1, status="passed", sha256=digest(key.encode()))
                                    for key in ("local", "ci", "windows", "macos", "linux-x11", "linux-wayland",
                                                "release")])
        self.args = ["--receipt", str(self.root / "receipt"), "--artifact", str(self.root / "inventory"),
                     "--support", str(self.root / "support"), "--captures", str(self.readback),
                     "--next-keys", str(self.root / "keys"), "--next-keys-sha256", digest(self.keys),
                     "--revision", self.revision, "--version", "0.0.68", "--build", "23"]
        self.pin()

    def pin(self):
        raw = encode(self.controls)
        (self.root / "inventory").write_bytes(raw)
        self.receipt["artifact_sha256"] = digest(raw)
        (self.root / "receipt").write_bytes(encode(self.receipt))
        self.pinned = self.args + ["--receipt-sha256", digest(encode(self.receipt))]

    def pin_support(self, document):
        self.support = document if isinstance(document, bytes) else encode(document)
        (self.root / "support").write_bytes(self.support)
        self.receipt["support_sha256"] = digest(self.support)
        self.pin()

    def resign(self, feed):
        raw = feed if isinstance(feed, bytes) else encode(feed)
        for name, body in (("next-feed", raw), ("next-feed.sig", self.sign(raw))):
            for locale in self.snapshots:
                (self.readback / locale / name).write_bytes(body)
            self.files[name].update(size=len(body), sha256=digest(body))
        self.pin()

    def test_summary_alone_cannot_detect_repackaging(self):
        # A valid public receipt has no paths to a fresh public capture.
        actual = archive(b"different outer bytes")
        with zipfile.ZipFile(io.BytesIO(actual)) as z:
            self.assertEqual(z.read("Iris Next/iris.exe"), b"identical test payload")
        self.assertNotEqual(digest(actual), self.receipt["packages"]["windows-x64-zip"])
        (self.readback / "en" / self.zip).write_bytes(actual)
        tasks.check_receipt("M5-2b", dict(scope="发行", required_checks=["local", "ci", *tasks.CHECKS["发行"]]),
                            self.receipt)
        self.reject("changed or unreadable")

    def _staged(self, channel="stable"):
        if __package__:
            from .test_next_candidate import _desktop_zip, _snapshots
            from .test_next_install import native_container
        else:
            from test_next_candidate import _desktop_zip, _snapshots
            from test_next_install import native_container

        (self.root / "Cargo.toml").write_bytes(b'[workspace.package]\nversion = "0.0.68"\n')
        root = self.root / "staged"
        root.mkdir()
        runs, jobs = _snapshots()
        run = runs["workflow_runs"][0]
        run["head_sha"] = self.revision
        for job in jobs["jobs"]:
            job["head_sha"] = self.revision
        self.controls["next_checks"] = dict(head_sha=self.revision, run_id=run["id"], run_attempt=run["run_attempt"],
                                            job_ids={j["name"]: j["id"] for j in jobs["jobs"]},
                                            snapshot_consistent=True)
        (self.root / "runs").write_bytes(encode(runs))
        (self.root / "jobs").write_bytes(encode(jobs))
        for asset in self.feed["assets"]:
            name = asset["name"]
            role = self.files[name]["role"]
            if role.endswith("-zip"):
                raw, _ = _desktop_zip(role.removesuffix("-zip").replace("x64", "x86_64"),
                                      version="0.0.68", build=23, commit=self.revision, channel=channel)
            else:
                raw = native_container(role)
            self.receipt["packages"][role] = digest(raw)
            self.files[name].update(size=len(raw), sha256=digest(raw))
            asset.update(size=len(raw), sha256=digest(raw))
            for lang in self.snapshots:
                (self.readback / lang / name).write_bytes(raw)
        self.resign(self.feed)
        for name, row in self.files.items():
            lang = "zh-Hans" if row["role"].endswith("-zh-Hans") else "en"
            (root / name).write_bytes((self.readback / lang / name).read_bytes())
        return dict(build=23, support="support", next_keys="keys", next_keys_sha256=digest(self.keys),
                    files="staged", runs="runs", jobs="jobs")

    def test_private_draft_checks_every_staged_file_across_phases_and_uses_registered_readback(self):
        inputs = self._staged()
        record = encode(self.receipt)
        path = self.root / "docs/records/M5-2b" / (digest(record) + ".json")
        path.parent.mkdir(parents=True)
        path.write_bytes(record)
        rows = {"M5-2b": dict(evidence_links=[path.relative_to(self.root / "docs").as_posix()])}

        def check(stage, data):
            evidence.check_delivery(self.root, rows, self.root, self.root / "inventory",
                                    dict(self.receipt, task=stage), data)

        for stage in ("M5-1e", "M5-2a"):
            check(stage, inputs)
            for name in (self.zip, "next-feed.sig", "documents.irisplugin", "media.tar.gz", "en.html", "zh.html"):
                original = self.root / "staged" / name
                previous = original.read_bytes()
                original.write_bytes(b"x" * len(previous))
                with self.subTest(stage=stage, name=name), self.assertRaisesRegex(ValueError, "comparison stopped"):
                    check(stage, inputs)
                original.write_bytes(previous)

        qualification = dict(stage="candidate-qualification", candidate_sha256=self.receipt["artifact_sha256"],
                             approval_id="test-qualification", commit=self.revision, performed_by="fixture-build",
                             reviewed_by="fixture-review", reviewed_on="2026-01-01")
        publication = dict(qualification, stage="release-publication", approval_id="test-publication")
        (self.root / "qualification").write_bytes(encode(qualification))
        for missing in (inputs, dict(inputs, qualification="qualification")):
            with self.assertRaisesRegex(ValueError, "delivery controls"):
                check("M5-2b", missing)
        delivery = dict(inputs, qualification="qualification", publication="publication")
        for wrong in (dict(approval_id="test-qualification"), dict(candidate_sha256="7" * 64),
                      dict(reviewed_on="2026-01-02"), dict(commit="f" * 40)):
            (self.root / "publication").write_bytes(encode(publication | wrong))
            with self.subTest(wrong=wrong), self.assertRaisesRegex(ValueError, "comparison stopped"):
                check("M5-2b", delivery)
        (self.root / "publication").write_bytes(encode(publication))
        check("M5-2b", delivery)

        readback = {k: v for k, v in inputs.items() if k not in {"files", "runs", "jobs"}} | {"captures": "readback"}
        check("M5-2c", readback)
        with self.assertRaisesRegex(ValueError, "delivery controls"):
            check("M5-2c", dict(readback, receipt="self-reported"))
        path.write_bytes(record + b" ")
        with self.assertRaisesRegex(ValueError, "comparison stopped"):
            check("M5-2c", readback)
        path.write_bytes(record)
        (self.readback / "zh-Hans" / "iris.tar.gz").unlink()
        with self.assertRaisesRegex(ValueError, "comparison stopped"):
            check("M5-2c", readback)

    def test_draft_rejects_relabelled_dev_zip_rerun_and_inventory_change(self):
        controls = self._staged("dev")
        record = dict(self.receipt, task="M5-1e")
        paths = {name: self.root / controls[name] for name in ("files", "support", "next_keys", "runs", "jobs")}
        args = dict(paths, artifact=self.root / "inventory", record=record, version="0.0.68",
                    build=23, next_keys_sha256=digest(self.keys))
        with self.assertRaisesRegex(ValueError, "staged programs"):
            tool.verify_staged(**args)
        original = json.loads(paths["jobs"].read_bytes())
        for key in ("id", "run_attempt", "run_id"):
            changed = deepcopy(original)
            changed["jobs"][0][key] += 100
            paths["jobs"].write_bytes(encode(changed))
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "Checks|qualification"):
                tool.verify_staged(**args)
        paths["jobs"].write_bytes(encode(original))
        args["artifact"].write_bytes(encode(self.controls) + b" ")
        with self.assertRaisesRegex(ValueError, "digest"):
            tool.verify_staged(**args)

    def test_staged_zip_still_requires_the_offline_runtime_after_signing(self):
        controls = self._staged()
        root = self.root / "staged"

        def rewrite(path, omit=None):
            out = io.BytesIO()
            with zipfile.ZipFile(path) as src, zipfile.ZipFile(out, "w") as dst:
                for entry in src.infolist():
                    if entry.filename != omit:
                        dst.writestr(entry, src.read(entry))
                if "macos-" in path.name and omit is None:
                    # This extra file tests packaging layout only. It grants no trust.
                    seal = zipfile.ZipInfo("Iris Next.app/Contents/_CodeSignature/CodeResources")
                    seal.external_attr = 0o100644 << 16
                    dst.writestr(seal, b"inert layout fixture")
            return out.getvalue()

        mac = root / self.packages["macos-arm64-zip"]
        windows = root / self.zip
        mac.write_bytes(rewrite(mac))
        tool._staged_programs(root, self.delivery)
        for path, member in (
            (windows, "Iris Next/libmpv-2.dll"),
            (windows, "Iris Next/iris-pdf-worker.sha256"),
            (mac, "Iris Next.app/Contents/MacOS/iris-pdf-worker"),
            (mac, "Iris Next.app/Contents/Resources/iris-pdf-worker.sha256"),
            (mac, "Iris Next.app/Contents/Info.plist"),
        ):
            original = path.read_bytes()
            changed_bytes = rewrite(path, member)
            with zipfile.ZipFile(path) as src, zipfile.ZipFile(io.BytesIO(changed_bytes)) as changed:
                self.assertIn(member, src.namelist())
                self.assertNotIn(member, changed.namelist())
            path.write_bytes(changed_bytes)
            with self.subTest(member=member), self.assertRaises(ValueError):
                tool._staged_programs(root, self.delivery)
            path.write_bytes(original)

        # Even when every independently compared outer digest and the test
        # feed have been updated, a missing worker must block the draft.
        mac.write_bytes((self.readback / "en" / mac.name).read_bytes())
        body = rewrite(windows, "Iris Next/iris-pdf-worker.exe")
        windows.write_bytes(body)
        self.receipt["packages"]["windows-x64-zip"] = digest(body)
        self.files[self.zip].update(size=len(body), sha256=digest(body))
        asset = next(row for row in self.feed["assets"] if row["name"] == self.zip)
        asset.update(size=len(body), sha256=digest(body))
        self.resign(self.feed)
        for name in ("next-feed", "next-feed.sig"):
            (root / name).write_bytes((self.readback / "en" / name).read_bytes())
        paths = {key: self.root / controls[key] for key in ("files", "support", "next_keys", "runs", "jobs")}
        with self.assertRaisesRegex(ValueError, "staged programs"):
            tool.verify_staged(**paths, artifact=self.root / "inventory", record=dict(self.receipt, task="M5-1e"),
                               version="0.0.68", build=23, next_keys_sha256=digest(self.keys))

    def invoke(self, args=None):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = tool.main(self.pinned if args is None else args)
        self.assertNotIn(str(self.root), out.getvalue() + err.getvalue())
        return rc, out.getvalue(), err.getvalue()

    def reject(self, reason="", args=None):
        rc, out, err = self.invoke(args)
        self.assertEqual((rc, out), (1, ""), err)
        self.assertIn(reason, err)
        self.assertIn("Comparison stopped", err)

    def test_isolated_cli_checks_both_captures_without_creating_an_approval(self):
        def contents():
            return {p.relative_to(self.root): digest(p.read_bytes())
                    for p in self.root.rglob("*") if p.is_file()}

        before = contents()
        result = subprocess.run([sys.executable, "-I", "-B", tool.__file__, *self.pinned],
                                capture_output=True, text=True, cwd=self.root)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(contents(), before)
        self.assertNotIn(str(self.root), result.stdout)
        report = json.loads(result.stdout)
        self.assertEqual(report["packages"], 7)
        self.assertEqual(report["receipt_sha256"], digest(encode(self.receipt)))
        self.assertEqual(report["inventory_sha256"], digest(encode(self.controls)))
        self.assertEqual(report["support_sha256"], digest(self.support))
        self.assertEqual(report["next_keys_sha256"], digest(self.keys))
        self.assertEqual(report["files_per_locale"], {"en": 20, "zh-Hans": 20})
        self.assertEqual(report["capture_sha256"], {
            lang: digest((self.readback / lang / "capture.json").read_bytes()) for lang in self.snapshots})
        self.assertTrue(report["manual_review_required"])
        self.assertTrue(report["asset_fields_checked"])
        self.assertEqual(report["support"], dict(bundled=2, official=4, community=6, discovery=None))
        self.assertFalse(any(report[k] for k in ("release_eligible", "public_fetch_verified", "history_audited",
                                                "installation_verified", "feed_decoded")))
        self.assertNotIn("task", report)
        self.assertNotIn("checks", report)

    def test_each_retrieved_file_is_mandatory_in_its_own_language(self):
        for locale, snapshot in self.snapshots.items():
            for name in snapshot["files"]:
                file = self.readback / locale / name
                with self.subTest(locale=locale, name=name):
                    file.unlink()
                    self.reject("missing file")
                    file.write_bytes(self.bytes[name])

    def test_same_size_changes_wrong_language_and_extra_files_are_rejected(self):
        for locale, snapshot in self.snapshots.items():
            for name in snapshot["files"]:
                file = self.readback / locale / name
                raw = self.bytes[name]
                with self.subTest(locale=locale, name=name):
                    file.write_bytes(bytes([raw[0] ^ 1]) + raw[1:])
                    self.reject("changed or unreadable")
                    file.write_bytes(raw)
        extra = self.readback / "en" / "wrong-channel.exe"
        extra.touch()
        self.reject("unexpected file")
        extra.unlink()
        (self.readback / "preview").mkdir()
        self.reject("unexpected capture")

    def test_observed_addresses_and_build_identity_are_independent_of_bytes(self):
        for locale, data in self.snapshots.items():
            path = self.readback / locale / "capture.json"
            for changes in (dict(channel="preview"), dict(revision="1" * 40), dict(build=True),
                            dict(version="0.0.69"), dict(build=22), dict(locale="other"),
                            dict(schema=True), dict(legacy_notice=True), dict(approved=True),
                            dict(files={**data["files"], self.zip: "https://example.invalid/other"}),
                            dict(files={self.zip: data["files"][self.zip]})):
                with self.subTest(locale=locale, fields=list(changes)):
                    path.write_bytes(encode(data | changes))
                    self.reject("capture identity")
            path.write_bytes(encode(data))

    def test_untrusted_controls_cannot_be_replaced_or_self_reported(self):
        for name in ("keys", "receipt", "inventory", "support"):
            p = self.root / name
            data = p.read_bytes()
            p.write_bytes(data + b"\n")
            with self.subTest(name=name):
                self.reject("independent input")
            p.write_bytes(data)
        for flag, value in (("--revision", "9" * 40), ("--version", "0.1.0"), ("--version", "0.0.69"),
                            ("--build", "4"), ("--build", "65536"), ("--receipt-sha256", "a" * 64),
                            ("--next-keys-sha256", "b" * 64), ("--artifact", str(self.root / "receipt")),
                            ("--support", str(self.readback / "en/sdk.crate"))):
            args = self.pinned.copy()
            args[args.index(flag) + 1] = value
            with self.subTest(flag=flag):
                self.reject(args=args)

    def test_earlier_stage_self_review_empty_checks_and_stale_release_cannot_replace_delivery(self):
        original = dict(self.receipt)
        for changes in (dict(task="M5-2a"), dict(task="M5-2c"), dict(checks=[]), dict(dirty=True),
                        dict(reviewed_by="fixture-a"), dict(revision="8" * 40), dict(enabled=["M0-6d"]),
                        dict(checks=original["checks"][:-1]), dict(support_sha256="f" * 64),
                        dict(packages={**original["packages"], "windows-x64-zip": "b" * 64})):
            with self.subTest(fields=list(changes)):
                self.receipt = original | changes
                self.pin()
                self.reject()

    def test_private_manifest_cannot_drop_an_entire_role_or_promote_another_channel(self):
        before = self.delivery.copy()
        for name in self.files:
            with self.subTest(removed=name):
                self.controls["redelivery"] = before | {"files": {k: v for k, v in self.files.items() if k != name}}
                self.pin()
                self.reject("missing or duplicated delivery role")
        for changes in (dict(enabled=[]), dict(channel="dev"), dict(revision="8" * 40), dict(legacy_notice=True),
                        dict(repository="ALPENL/IRIS"), dict(tag="latest"), dict(tag="next-preview-0.0.68"),
                        dict(build="23"), dict(schema=True), dict(stage="offline-unsigned")):
            with self.subTest(fields=list(changes)):
                self.controls["redelivery"] = before | changes
                self.pin()
                self.reject()

    def test_stable_package_names_are_bound_to_their_role(self):
        original = self.files.pop(self.zip)
        for name in (self.zip.replace("stable", "preview"), self.zip.replace("b23", "b1"),
                     self.zip.replace("windows", "linux"), self.zip.replace("0.0.68", "0.0.69")):
            self.files[name] = original | {"url": self.site + name}
            self.pin()
            with self.subTest(name=name):
                self.reject("desktop file")
            del self.files[name]

    def test_update_urls_and_sizes_must_also_fit_the_updater(self):
        for repo, tag in (("test-only/next..live", self.tag), (self.repository, "stable."),
                          (self.repository, "v" * 161)):
            origin = f"https://github.com/{repo}/releases/download/{tag}/"
            rows = {name: row | {"url": row["url"].replace(self.site, origin)}
                    for name, row in self.files.items()}
            for lang, snapshot in self.snapshots.items():
                urls = {name: rows[name]["url"] for name in snapshot["files"]}
                (self.readback / lang / "capture.json").write_bytes(encode(snapshot | {"files": urls}))
            self.controls["redelivery"] = self.delivery | dict(repository=repo, tag=tag, files=rows)
            self.pin()
            with self.subTest(repo=repo, tag=tag):
                self.reject("invalid stable Next origin")
        for name in ("feed..sig", "f" * 161):
            rows = self.files.copy()
            rows[name] = rows.pop("next-feed.sig") | {"url": self.site + name}
            for lang, snapshot in self.snapshots.items():
                folder = self.readback / lang
                urls = snapshot["files"].copy()
                del urls["next-feed.sig"]
                urls[name] = rows[name]["url"]
                (folder / "capture.json").write_bytes(encode(snapshot | {"files": urls}))
                (folder / "next-feed.sig").rename(folder / name)
            self.controls["redelivery"] = self.delivery | dict(files=rows)
            self.pin()
            with self.subTest(name=name):
                self.reject("download channel")
            for lang, snapshot in self.snapshots.items():
                folder = self.readback / lang
                (folder / name).rename(folder / "next-feed.sig")
                (folder / "capture.json").write_bytes(encode(snapshot))
        self.controls["redelivery"] = self.delivery
        self.files[self.zip]["size"] = (256 << 20) + 1
        self.pin()
        self.reject("oversized update")

    def test_same_download_cannot_contribute_twice_or_redirect_to_legacy(self):
        original = self.files["documents.irisplugin"]
        for changes in (dict(sha256=self.files["notes.irisplugin"]["sha256"]),
                        dict(url=self.files["notes.irisplugin"]["url"]), dict(role="official-notes"),
                        dict(role="component:M3-2m"), dict(size=False), dict(sha256="wrong")):
            self.files["documents.irisplugin"] = original | changes
            self.pin()
            with self.subTest(changes=changes):
                self.reject()
        self.files["documents.irisplugin"] = original
        for bad in ("http://example.invalid/path", "https://user:secret@example.invalid/a",
                    "https://example.invalid/?token=secret", "https://example.invalid/../x",
                    "https://example.invalid/%2e%2e/x", "https://example.invalid/latest/next-feed",
                    "https://github.com/Alpenl/iris/releases/download/v0.0.68/next-feed"):
            with self.subTest(bad=bad):
                self.files["next-feed"]["url"] = bad
                self.pin()
                self.reject()

    def test_matching_wrong_signature_or_changed_manifest_cannot_pass_even_when_repinned(self):
        for name, body in (("next-feed", self.manifest + b" "), ("next-feed.sig", base64.b64encode(bytes(64)))):
            for lang in self.snapshots:
                (self.readback / lang / name).write_bytes(body)
            record = self.files[name].copy()
            self.files[name].update(size=len(body), sha256=digest(body))
            self.pin()
            with self.subTest(name=name):
                self.reject("signature mismatch")
            self.files[name] = record
            for lang in self.snapshots:
                (self.readback / lang / name).write_bytes(self.bytes[name])

    def test_valid_signature_does_not_bind_a_different_feed_to_the_inventory(self):
        first, *rest = self.feed["assets"]
        malformed = [b"opaque signed bytes", b'{"schema":1,' + self.manifest[1:]]
        for change in (dict(url=rest[0]["url"]), dict(sha256="0" * 64), dict(size=True),
                       dict(name=rest[0]["name"]), dict(size=first["size"] + 1)):
            malformed.append(dict(self.feed, assets=[dict(first, **change), *rest]))
        for index, feed in enumerate([
            *malformed, dict(self.feed, schema=True), dict(self.feed, channel="preview"),
            dict(self.feed, version="0.0.67"), dict(self.feed, tag="stable-v0.0.67"),
            dict(self.feed, html_url="https://github.com/Alpenl/iris/releases/tag/v0.0.68"),
            dict(self.feed, assets=rest), dict(self.feed, deltas=[first]),
        ]):
            with self.subTest(index=index):
                self.resign(feed)
                self.reject("signed update")

    def test_consistent_signed_urls_cannot_relabel_a_different_tag_version(self):
        tag = "stable-v0.0.69"
        self.delivery["tag"] = tag
        for row in self.files.values():
            row["url"] = row["url"].replace(self.tag, tag)
        for lang, snapshot in self.snapshots.items():
            urls = {name: self.files[name]["url"] for name in snapshot["files"]}
            (self.readback / lang / "capture.json").write_bytes(encode(snapshot | {"files": urls}))
        self.resign(json.loads(self.manifest.decode().replace(self.tag, tag)))
        self.reject("tag")

    def test_pinned_support_must_match_the_full_commitment_even_when_discovery_is_off(self):
        original = json.loads(self.support)
        for group in ("official", "community", "bundled"):
            for key in original[group]:
                broken = deepcopy(original)
                del broken[group][key]
                with self.subTest(omitted=key):
                    self.pin_support(broken)
                    self.reject("support")
        for group, field, value in (
            ("community", "github_spec", "somewhere/else"), ("community", "sha256", "a" * 64),
            ("community", "version", "17.0.0"), ("official", "url", "https://example.invalid/another"),
            ("official", "version", "0.1.0"), ("official", "sha256", "a" * 64),
            ("bundled", "sha256", "a" * 64), ("bundled", "version", "0.0.1"),
        ):
            with self.subTest(group=group, field=field):
                broken = deepcopy(original)
                next(iter(broken[group].values()))[field] = value
                self.pin_support(broken)
                self.reject("support")
        for changed in (b"opaque", dict(original, revision="e" * 40), dict(original, enabled=[]),
                        dict(original, registry={"schema_version": 2, "entries": []}),
                        dict(original, discovery={"sha256": "1" * 64, "ids": []}),
                        dict(original, pptx="deferred"), dict(original, schema=True)):
            with self.subTest(change=type(changed)):
                self.pin_support(changed)
                self.reject("support")

    def test_new_bundled_version_needs_archive_source_and_independent_unrevoked_distribution(self):
        import official_packages

        candidates = official_packages.bundled_candidates()
        pid = "iris.webdav"
        version, package = candidates[pid]
        original = self.root / (pid + ".irisplugin")
        original.write_bytes(package)
        now = int(time.time())
        claim = dict(schema="iris-plugin-release/v1", publisher=digest(self.public), repository="fixture/player",
                     plugin_id=pid, version=version, sha256=digest(package), host_version=self.identity["version"],
                     approved_at=now - 20, valid_until=now + 600, allow_rollback=False, dependencies=[])
        controls = dict(issuers={pid: dict(repository="fixture/player", public_key=self.keys.decode().strip())},
                        revocations=dict(publishers=[], repositories=[], versions={}))
        path = self.root / "issuers.json"
        key = self.root / "isolated-test.key"
        key.write_text(self.pem)

        def sign(document, *, update_protocol=False):
            raw = encode(document)
            message = self.root / "statement"
            message.write_bytes(raw)
            if update_protocol:
                signature = self.sign(raw)
            else:
                data = subprocess.run([self.binary, "pkeyutl", "-sign", "-rawin", "-inkey", str(key),
                                      "-in", str(message)], capture_output=True, check=True).stdout
                signature = base64.b64encode(data)
                self.assertFalse(publish_release.sign.verify_manifest_signature(raw, signature,
                                                                              [self.public], self.binary))
            snapshot = json.loads(self.support)
            snapshot["bundled"][pid] = dict(version=version, sha256=digest(package), manifest=raw.decode(),
                                             signature=signature.decode().strip())
            self.pin_support(snapshot)

        def inputs(data):
            path.write_bytes(encode(data))
            return [*self.pinned, "--publishers", str(path), "--publishers-sha256", digest(encode(data))]

        with patch.object(official_packages, "bundled_candidates", return_value=candidates):
            sign(claim)
            self.reject("support")  # The supplied bytes never vouch for their own issuer.
            args = inputs(controls)
            rc, out, error = self.invoke(args)
            self.assertEqual(rc, 0, error)
            self.assertEqual(json.loads(out)["publishers_sha256"], digest(encode(controls)))
            self.reject("support", args[:-1] + ["d" * 64])
            original.write_bytes(package + b"changed")
            self.reject("support", args)
            original.write_bytes(package)
            for field, denied in (("repositories", ["fixture/player"]), ("versions", {pid: [version]}),
                                  ("publishers", [claim["publisher"]]),
                                  ("versions", {"iris.guides": ["0.0.7"]}),
                                  ("versions", {"fixture.official-documents": ["0.0.1"]}),
                                  ("versions", {"community.bilibili": ["0.0.5"]}),
                                  ("versions", {"community.slate": ["0.1.4"]}),
                                  ("repositories", ["iris-plugins/iris-plugin-youtube"])):
                with self.subTest(denied=field, target=denied):
                    revoked = deepcopy(controls)
                    revoked["revocations"][field] = denied
                    self.reject("support", inputs(revoked))
            # Only the independently pinned host supplies denials. A publisher
            # cannot revoke another package via its own record or signed claim.
            withdrawn = dict(versions={"iris.guides": ["0.0.7"]}, repositories=[], publishers=[])
            foreign = deepcopy(controls)
            foreign["issuers"][pid]["revocations"] = withdrawn
            self.reject("support", inputs(foreign))
            for wrong in ({"repository": "another/repo"}, {"approved_at": now + 3600}, {"valid_until": now},
                          {"allow_rollback": True}, {"dependencies": [{}]}, {"host_version": "0.0.1"},
                          {"sha256": "a" * 64}, {"plugin_id": "iris.guides"}, {"version": "0.0.1"},
                          {"revocations": withdrawn}):
                with self.subTest(changes=wrong):
                    sign(claim | wrong)
                    self.reject("support", inputs(controls))
            sign(claim, update_protocol=True)
            self.reject("support", inputs(controls))

    def test_denials_apply_to_the_exact_supported_release_even_without_new_bundles(self):
        path = self.root / "host-denials.json"

        def inputs(controls):
            path.write_bytes(encode(controls))
            return [*self.pinned, "--publishers", str(path), "--publishers-sha256", digest(encode(controls))]

        # The feed host is a download address. It identifies neither the
        # package publisher nor a registered community repository.
        controls = dict(issuers={}, revocations=dict(
            versions={"iris.guides": ["0.0.6"], "unrelated.download": ["0.0.7"], "community.slate": ["0.1.3"]},
            publishers=[digest(self.public)], repositories=[self.repository, "iris-plugins/unrelated"]))
        code, _, err = self.invoke(inputs(controls))
        self.assertEqual(code, 0, err)
        self.reject("support", inputs(dict(controls, issuers={"iris.guides": {}})))
        controls["revocations"]["versions"]["iris.guides"].append("0.0.7")
        self.reject("support", inputs(controls))

    def test_discovery_is_separate_from_delivery_and_cannot_reduce_supported_packages(self):
        self.receipt["enabled"] = self.delivery["enabled"] = ["M0-5b", "M0-5i", "M3-2f", "M3-3d"]
        snapshot = support_snapshot(self.revision, self.delivery["enabled"], self.files)
        self.pin_support(snapshot)
        self.reject("support")
        snapshot["discovery"] = {"sha256": "7" * 64, "ids": ["community.youtube", "new.discovery"]}
        self.pin_support(snapshot)
        rc, out, err = self.invoke()
        self.assertEqual(rc, 0, err)
        scope = json.loads(out)["support"]
        self.assertEqual(scope["community"], 6)
        self.assertEqual(scope["discovery"], {"found": 2, "supported_not_found": 5})
        del snapshot["community"]["community.bilibili"]
        self.pin_support(snapshot)
        self.reject("support")

    def test_repinning_another_official_archive_cannot_override_manifest_identity_or_host_floor(self):
        name, role = "notes.irisplugin", "official-notes"
        snapshot = json.loads(self.support)
        for raw in (b"random", plugin_archive("fixture.another"),
                    plugin_archive("fixture.official-notes", version="0.0.2"),
                    plugin_archive("fixture.official-notes", minimum="0.0.69")):
            for locale in self.snapshots:
                (self.readback / locale / name).write_bytes(raw)
            self.files[name].update(size=len(raw), sha256=digest(raw))
            snapshot["official"][role]["sha256"] = digest(raw)
            self.pin_support(snapshot)
            self.reject("official")

    def test_unapproved_attachment_or_investigation_cannot_be_switched_on_by_both_receipts(self):
        for enabled in (["M0-6d", "M3-2f"], ["M3-2f", "M4-2f"]):
            self.receipt["enabled"] = self.delivery["enabled"] = enabled
            self.pin_support(support_snapshot(self.revision, enabled, self.files))
            self.reject()

    def test_legacy_or_empty_keyring_and_missing_verifier_stop_comparison(self):
        with patch.object(tool.shutil, "which", return_value=None):
            self.reject("OpenSSL")
        for key in (b"# empty\n", self.keys * 2, self.keys * 33, publish_release.sign.DEFAULT_PUBLIC_KEYS.read_bytes()):
            (self.root / "keys").write_bytes(key)
            args = self.pinned.copy()
            args[args.index("--next-keys-sha256") + 1] = digest(key)
            self.reject("key", args)

    def test_absent_legacy_key_information_cannot_establish_key_separation(self):
        legacy = self.root / "legacy"
        legacy.write_bytes(b"# empty legacy keys\n")
        with patch.object(tool.release.sign, "DEFAULT_PUBLIC_KEYS", legacy):
            self.reject("key")

    def test_frozen_legacy_revision_cannot_be_relabelled_as_next(self):
        frozen = Path(__file__).with_name("fixtures") / "iris-legacy-release.json"
        commit = json.loads(frozen.read_bytes())["player"]["commit"]
        self.args[self.args.index("--revision") + 1] = commit
        self.receipt["revision"] = self.delivery["revision"] = commit
        for lang, snapshot in self.snapshots.items():
            (self.readback / lang / "capture.json").write_bytes(encode(snapshot | {"revision": commit}))
        self.pin()
        self.reject("candidate revision")

    def test_unshipped_optional_component_is_absent_and_extra_authorized_sdk_material_is_checked(self):
        self.receipt["enabled"] = self.delivery["enabled"] = []
        del self.files["slides.bin"]
        extra = b"a separate SDK artifact"
        self.files["author.zip"] = dict(role="sdk", url=self.site + "author.zip",
                                        size=len(extra), sha256=digest(extra))
        self.pin_support(support_snapshot(self.revision, [], self.files))
        for lang, snapshot in self.snapshots.items():
            folder = self.readback / lang
            (folder / "slides.bin").unlink()
            (folder / "author.zip").write_bytes(extra)
            del snapshot["files"]["slides.bin"]
            snapshot["files"]["author.zip"] = self.site + "author.zip"
            (folder / "capture.json").write_bytes(encode(snapshot))
        self.assertEqual(self.invoke()[0], 0)
        (self.readback / "en/author.zip").unlink()
        self.reject("missing file")

    def test_approved_delta_must_use_the_next_channel(self):
        name = "Iris-Next-0.0.67-to-0.0.68-macos-arm64.delta.zip"
        package, raw, tree = delta_fixture("macos-arm64")
        target = self.packages["macos-arm64-zip"]
        next(a for a in self.feed["assets"] if a["name"] == target).update(size=len(package), sha256=digest(package))
        self.files[target].update(size=len(package), sha256=digest(package))
        self.receipt["packages"]["macos-arm64-zip"] = digest(package)
        self.files[name] = dict(role="delta", size=len(raw), sha256=digest(raw), url=self.site + name,
                                platform="macos-arm64", from_version="0.0.67", target_kind="mac_app_zip",
                                target_tree_sha256=tree)
        for lang, snapshot in self.snapshots.items():
            (self.readback / lang / target).write_bytes(package)
            (self.readback / lang / name).write_bytes(raw)
            snapshot["files"][name] = self.site + name
            (self.readback / lang / "capture.json").write_bytes(encode(snapshot))
        delta = dict(name=name, size=len(raw), sha256=digest(raw), url=self.site + name, platform="macos-arm64",
                     from_version="0.0.67", target_kind="mac_app_zip", target_tree_sha256=tree)
        self.resign(dict(self.feed, deltas=[delta]))
        self.assertEqual(self.invoke()[0], 0)
        self.resign(dict(self.feed, deltas=[dict(delta, from_version="0.0.68")]))
        self.reject("signed update")
        changed = dict(delta, target_tree_sha256="f" * 64)
        self.resign(dict(self.feed, deltas=[changed]))
        self.reject("signed update")
        self.files[name]["target_tree_sha256"] = "f" * 64
        self.pin()
        self.reject("signed update")
        self.files[name]["target_tree_sha256"] = tree
        for lang in self.snapshots:
            (self.readback / lang / name).write_bytes(b"unrelated")
        self.files[name].update(size=9, sha256=digest(b"unrelated"))
        self.resign(dict(self.feed, deltas=[dict(delta, size=9, sha256=digest(b"unrelated"))]))
        self.reject("signed update")
        for lang in self.snapshots:
            (self.readback / lang / name).write_bytes(raw)
        self.files[name].update(size=len(raw), sha256=digest(raw))
        self.resign(dict(self.feed, deltas=[delta]))
        self.files[name]["url"] = "https://github.com/Alpenl/iris/releases/download/v0.0.68/" + name
        self.pin()
        self.reject("download channel")

    def test_duplicate_json_keys_aliases_and_path_injection_fail(self):
        path = self.readback / "en/capture.json"
        raw = path.read_bytes()
        path.write_bytes(b'{"schema":1,' + raw[1:])
        self.reject()
        path.write_bytes(raw)
        for name in ("../outside", "sub/file", "C:stream", "sdk.crate.", "SDK.crate", "capture.json",
                     "NUL.txt", "latest.json", "next-feed.sig/child"):
            self.files[name] = self.files["sdk.crate"] | {"url": self.site + "extra", "role": "sdk"}
            self.pin()
            with self.subTest(name=name):
                self.reject()
            del self.files[name]

    def test_linked_public_bytes_or_swapped_files_during_verification_fail(self):
        file = self.readback / "zh-Hans" / self.zip
        peer = self.readback / "en" / self.zip
        file.unlink()
        file.hardlink_to(peer)
        self.reject()
        file.unlink()
        if sys.platform != "win32":
            file.symlink_to(peer)
            self.reject()
            file.unlink()
        file.write_bytes(self.bytes[self.zip])
        verify = tool.release.sign.verify_manifest_signature

        def change(*args):
            if args and peer.read_bytes() == self.bytes[self.zip]:
                peer.write_bytes(b"changed after the first transfer")
            return verify(*args)

        with patch.object(tool.release.sign, "verify_manifest_signature", side_effect=change):
            self.reject("changed during comparison")

    def test_program_files_rejects_declared_zip_file_size_mismatch(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
            info = zipfile.ZipInfo("Iris/iris.exe", date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o100755 << 16
            zf.writestr(info, b"hello")
        good_raw = buf.getvalue()

        # Normal control: declared file_size matches actual extracted byte count.
        with zipfile.ZipFile(io.BytesIO(good_raw), "r") as zf:
            files = tool.program_files(zf, "Iris/")
        self.assertEqual(files["iris.exe"]["size"], 5)
        self.assertEqual(files["iris.exe"]["sha256"], digest(b"hello"))

        # Counterexample A (IR-104): patch both Local File Header (offset +22) and Central
        # Directory (offset +24) uncompressed size to 9999 for a 5-byte deflated member.
        # Python's zipfile accepts this without BadZipFile; program_files must fail closed.
        cd_pos = good_raw.index(b"PK\x01\x02")
        inflated = bytearray(good_raw)
        inflated[22:26] = (9999).to_bytes(4, "little")
        inflated[cd_pos + 24 : cd_pos + 28] = (9999).to_bytes(4, "little")
        with zipfile.ZipFile(io.BytesIO(inflated), "r") as zf:
            self.assertEqual(zf.infolist()[0].file_size, 9999)
            with self.assertRaisesRegex(tool.Mismatch, "ZIP member size mismatch"):
                tool.program_files(zf, "Iris/")

        # Counterexample B: under-declared file_size in ZIP header is also rejected.
        truncated = bytearray(good_raw)
        truncated[22:26] = (2).to_bytes(4, "little")
        truncated[cd_pos + 24 : cd_pos + 28] = (2).to_bytes(4, "little")
        with zipfile.ZipFile(io.BytesIO(truncated), "r") as zf:
            with self.assertRaises((tool.Mismatch, zipfile.BadZipFile)):
                tool.program_files(zf, "Iris/")

        # Counterexample C: stream yielding more bytes than declared file_size aborts early.
        class _CountingStream(io.BytesIO):
            def __init__(self, data):
                super().__init__(data)
                self.bytes_read = 0

            def read(self, size=-1):
                chunk = super().read(size)
                self.bytes_read += len(chunk)
                return chunk

        class _OverrunArchive:
            def __init__(self):
                entry = zipfile.ZipInfo("Iris/iris.exe")
                entry.external_attr = 0o100755 << 16
                entry.file_size = 10
                self._entry = entry
                self.stream = _CountingStream(b"A" * (256 * 1024))

            def infolist(self):
                return [self._entry]

            def open(self, _entry):
                return self.stream

        overrun = _OverrunArchive()
        with self.assertRaisesRegex(tool.Mismatch, "ZIP member size mismatch"):
            tool.program_files(overrun, "Iris/")
        self.assertLess(overrun.stream.bytes_read, 256 * 1024)


if __name__ == "__main__":
    unittest.main()
