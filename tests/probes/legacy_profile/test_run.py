"""Offline counterexamples for M0-1d. No legacy application or user profile."""
from hashlib import sha256
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import inspect_copy
import run


def contents(root):
    return {path.relative_to(root).as_posix(): path.read_bytes()
            for path in root.rglob("*") if path.is_file()}


class ProfileTests(unittest.TestCase):
    def setUp(self):
        parent = Path(self.enterContext(tempfile.TemporaryDirectory(prefix=""))).resolve()
        self.source = parent / "s"
        self.new = parent / "r"
        run.run("create", self.source)
        self.base = self.source / "base"
        self.profile = self.base / "p"
        self.index = self.source / "inventory.json"

    def test_fixed_reference_recipe_and_complete_inventory(self):
        run.run("verify", self.source)
        data = self.index.read_bytes()
        # Anchor the reviewed synthetic inputs independently of the generator.
        self.assertEqual(sha256(data).hexdigest(),
                         "20be960fd197ded7352f1960d43e67d937edaef34255be579cec27325d3c5ca4")
        files = contents(self.source)
        del files["inventory.json"]
        self.assertEqual(json.loads(data)["sha256"], {k: sha256(v).hexdigest() for k, v in files.items()})
        # 80 UTF-16 units for TEMP, eight random characters, separators and NUL.
        for name in files:
            self.assertLessEqual(80 + 1 + 8 + len("/s/" + name) + 1, 260)
        baseline, pins = run.legacy_snapshot.inputs()
        with patch.object(run.legacy_snapshot, "inputs", return_value=(dict(baseline, source="0" * 40), pins)):
            with self.assertRaisesRegex(RuntimeError, "frozen source"):
                run.run("create", self.new)
        self.assertFalse(self.new.exists())

    def test_profile_relationships_and_distinct_export_scopes(self):
        files = contents(self.base)
        queue = json.loads(files["p/queue.json"])["items"]
        self.assertEqual([item["title"] for item in queue], ["Clip One", "第二段"])
        records = files["p/records.tsv"].decode().splitlines()
        recent = files["p/recent.tsv"].decode().splitlines()
        self.assertEqual(len(records), 1)
        uri, *fields = records[0].split("\t")
        self.assertEqual(fields, ["1", "42.500", "120.000"])
        self.assertEqual(bytes.fromhex(uri).decode(), queue[0]["uri"])
        self.assertEqual(recent, [uri + "\t" + b"Clip One".hex()])
        lines = files["works/list.m3u8"].decode().splitlines()
        self.assertEqual(lines[1::2], ["#EXTINF:-1,Clip One", "#EXTINF:-1,第二段"])
        self.assertEqual(lines[2::2], [item["uri"] for item in queue])
        frame = files["works/frame.jpg"]
        digest = sha256(frame).hexdigest()
        folder = "p/notes/notes.attachments/" + sha256(b"notes").hexdigest()
        self.assertEqual(files[f"{folder}/{digest}.jpg"], frame)
        self.assertIn(f"attachment:{digest}".encode(), files["p/notes/notes.md"])
        self.assertNotIn(f"{folder}/{'ab' * 32}.jpg", files)
        self.assertEqual(json.loads(files["backup.json"])["sections"],
                         {"keymap_json": files["p/keymap.json"].decode()})
        bindings = json.loads(files["p/keymap.json"])
        self.assertEqual(bindings["overrides"], {"toggle_loop": "k"})
        self.assertEqual(bindings["extra_bindings"], {"seek_forward": ["d", "alt-d"]})
        self.assertEqual(set(contents(self.base / "portable_data")),
                         {"settings.conf", "keymap.json", "queue.json", "recent.tsv", "records.tsv",
                          "annotations.json", "folder-skips.json"})
        marks = json.loads(files["p/annotations.json"])
        self.assertEqual(sorted(marks), [
            "file:///iris-fixture/A/clip.mp4",
            "file:///iris-fixture/A/photo.jpg",
            "file:///iris-fixture/B/clip.mp4",
        ])
        clip_a = marks["file:///iris-fixture/A/clip.mp4"]
        photo_a = marks["file:///iris-fixture/A/photo.jpg"]
        clip_b = marks["file:///iris-fixture/B/clip.mp4"]
        self.assertEqual(set(clip_a["markers"]), {"east", "west", "beyond"})
        self.assertEqual(
            (clip_a["markers"]["east"]["position_ms"], clip_a["markers"]["west"]["position_ms"]),
            ("6400", "6400"),
        )
        self.assertEqual(
            (clip_a["markers"]["east"]["color"], clip_a["markers"]["west"]["color"]),
            ("blue", "orange"),
        )
        beyond = clip_a["markers"]["beyond"]
        self.assertEqual(beyond["position_ms"], "185000")
        self.assertGreater(int(beyond["position_ms"]), run.DURATION_MS)
        self.assertIsNone(beyond["color"])
        self.assertEqual((clip_a["rating"], clip_a["color"], clip_a["rejected"]), (4, "green", False))
        self.assertEqual((photo_a["rating"], photo_a["color"], photo_a["rejected"]), (5, "purple", True))
        self.assertEqual((clip_b["rating"], clip_b["color"], clip_b["rejected"]), (1, "red", True))
        self.assertEqual(files["portable_data/annotations.json"], files["p/annotations.json"])
        rules = json.loads(files["p/folder-skips.json"])
        self.assertEqual(rules["folders"], {
            "/iris-fixture/A": dict(intro_seconds=8, outro_seconds=35),
            "/iris-fixture/B": dict(intro_seconds=15, outro_seconds=12),
        })
        self.assertEqual(files["portable_data/folder-skips.json"], files["p/folder-skips.json"])
        for name, data in files.items():
            if not name.startswith("p/"):
                self.assertNotIn(b"synthetic-private-marker", data)

    def test_unmatched_note_identity_is_specific_to_each_fixture(self):
        frozen = sha256(b"unavailable synthetic media").hexdigest()
        maintenance = sha256(b"file:///legacy/offline%20sample.mkv").hexdigest()
        self.assertEqual(json.loads(self.index.read_bytes())["base"]["p"]["unmatched_stem"], frozen)
        run.probe.legacy_source(self.new)
        for root, stem, other in ((self.profile, frozen, maintenance), (self.new, maintenance, frozen)):
            notes = root / "notes"
            self.assertEqual((notes / f"{stem}.md").read_bytes(), b"[time](#t=400)\n")
            self.assertEqual((notes / f"{stem}.lock").read_bytes(), b"")
            self.assertFalse((notes / f"{other}.md").exists())
            self.assertFalse((notes / f"{other}.lock").exists())

    def test_each_case_is_one_independent_mutation(self):
        original = contents(self.profile)
        cases = json.loads(self.index.read_bytes())["cases"]
        self.assertEqual(set(cases), set("afrpdtucxjmgs"))
        for key, case in cases.items():
            copy = contents(self.source / "cases" / key)
            different = {path for path in original.keys() | copy.keys() if copy.get(path) != original.get(path)}
            self.assertEqual(different, {case["changed"]})
            self.assertEqual(original.keys() - copy.keys(), set())
        settings = original["settings.conf"]
        variants = self.source / "cases"
        self.assertEqual((variants / "t/settings.conf").read_bytes(), settings[:-1])
        self.assertEqual((variants / "d/settings.conf").read_bytes().count(b"seek_step="), 2)
        self.assertEqual((variants / "u/settings.conf").read_bytes(), settings + b"future_key=keep\n")
        self.assertIn(b"\tfuture=keep\n", (variants / "x/records.tsv").read_bytes())
        self.assertEqual((variants / "j" / cases["j"]["changed"]).read_bytes(), run.probe.FRAME[:-2])
        self.assertIn(run.CLIPS[0][0], json.loads((variants / "m/annotations.json").read_bytes()))
        self.assertEqual(
            json.loads((variants / "g/annotations.json").read_bytes())["file:///iris-fixture/A/clip.mp4"]["rating"],
            5,
        )
        self.assertEqual(
            json.loads((variants / "s/folder-skips.json").read_bytes())["folders"]["/iris-fixture/A"]["intro_seconds"],
            20,
        )

    def test_restore_bypasses_corrupt_cases_and_preserves_external_works(self):
        (self.source / "cases/d/settings.conf").write_bytes(b"unrelated damage\n")
        before = run.probe.snapshot(self.source)
        with self.assertRaises(RuntimeError):
            run.run("verify", self.source)
        run.run("restore", self.source, self.new)
        self.assertEqual(contents(self.new), contents(self.base))
        (self.new / "works/frame.jpg").write_bytes(b"new local edit")
        (self.new / "p/settings.conf").write_bytes(b"changed")
        self.assertEqual(run.probe.snapshot(self.source), before)

    def test_same_size_tampering_and_forged_inventory_cannot_restore(self):
        for name in ("base/p/records.tsv", "base/works/frame.jpg", "base/portable_data/settings.conf"):
            with self.subTest(name=name):
                path = self.source / name
                data = path.read_bytes()
                index = self.index.read_bytes()
                altered = bytes([data[0] ^ 1]) + data[1:]
                path.write_bytes(altered)
                with self.assertRaises(RuntimeError):
                    run.run("restore", self.source, self.new)
                self.index.write_bytes(index.replace(sha256(data).hexdigest().encode(),
                                                     sha256(altered).hexdigest().encode()))
                for action in ("verify", "restore"):
                    with self.assertRaises(RuntimeError):
                        run.run(action, self.source, self.new)
                self.assertFalse(self.new.exists())
                self.assertEqual(path.read_bytes(), altered)
                path.write_bytes(data)
                self.index.write_bytes(index)

    def test_no_overlay_and_no_unlisted_input(self):
        before = run.probe.snapshot(self.source)
        with self.assertRaises(FileExistsError):
            run.run("create", self.source)
        with self.assertRaises(RuntimeError):
            run.run("restore", self.source, self.profile / "nested")
        self.assertEqual(run.probe.snapshot(self.source), before)
        self.new.mkdir()
        with self.assertRaises(FileExistsError):
            run.run("restore", self.source, self.new)
        self.assertFalse(any(self.new.iterdir()))
        extra = self.base / "works" / "external.txt"
        extra.write_bytes(b"keep")
        with self.assertRaises(RuntimeError):
            run.run("verify", self.source)
        with self.assertRaises(RuntimeError):
            run.run("restore", self.source, self.new.with_name("other"))
        self.assertEqual(extra.read_bytes(), b"keep")

    def test_no_linked_original_or_redirected_destination(self):
        item = self.base / "works/frame.jpg"
        os.link(item, self.source.with_name("alias"))
        with self.assertRaises(RuntimeError):
            run.run("restore", self.source, self.new)
        self.assertFalse(self.new.exists())
        # Windows junctions can look like ordinary directories.
        redirected = SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        with patch.object(Path, "lstat", return_value=redirected), self.assertRaises(RuntimeError):
            run.directory(self.base)
        if os.name != "nt":
            alias = self.source.with_name("redirect")
            alias.symlink_to(self.base, target_is_directory=True)
            with self.assertRaises(RuntimeError):
                run.run("create", alias / "target")
            self.assertFalse((self.base / "target").exists())

    def test_interrupted_restore_cannot_merge_or_consume_the_source(self):
        original = run.probe.snapshot(self.source)
        create = run.probe.create

        def interrupt(path, data=b""):
            if path == self.new / "works/frame.jpg":
                raise OSError("interrupted")
            create(path, data)

        with patch.object(run.probe, "create", interrupt), self.assertRaisesRegex(OSError, "interrupted"):
            run.run("restore", self.source, self.new)
        partial = run.probe.snapshot(self.new)
        self.assertTrue((self.new / "works/list.m3u8").is_file())
        with self.assertRaises(FileExistsError):
            run.run("restore", self.source, self.new)
        retry = self.new.with_name("retry")
        run.run("restore", self.source, retry)
        self.assertEqual(contents(retry), contents(self.base))
        self.assertEqual(run.probe.snapshot(self.new), partial)
        self.assertEqual(run.probe.snapshot(self.source), original)


class CopyTests(unittest.TestCase):
    """Hand-built format examples only. Do not derive expected bytes from the verifier."""
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix=""))).resolve()
        self.copy = self.root / "private-example"

    def example(self, windows=False):
        uri = "file:///" + ("C:/" if windows else "") + "clips/%23%20%E5%BD%B1%E7%89%87.mp4"
        filename = "C:\\clips\\# 影片.mp4" if windows else "/clips/# 影片.mp4"
        other = uri.replace("clips/", "other/")
        second = filename.replace("clips", "other")
        key = uri.encode().hex()
        title = "Private title"
        keys = run.encode(dict(scheme="iris_default", overrides={"toggle_loop": "k"},
                               extra_bindings={"seek_forward": ["d", "alt-d"]}))
        for name, step in (("normal", 5), ("portable_data", 8)):
            folder = self.copy / name
            (folder / "notes").mkdir(parents=True)
            (folder / "notes/notes.md").write_bytes(b"My private notes")
            (folder / "settings.conf").write_bytes(f"seek_step = {step}\n".encode())
            (folder / "keymap.json").write_bytes(keys)
            (folder / "records.tsv").write_bytes(
                f"{key}\t1\t42.500\t120.000\twatched={'ff' * 128}\n".encode())
            (folder / "recent.tsv").write_bytes(f"{key}\t{title.encode().hex()}\n".encode())
            markers = {key: dict(id=key, position_ms="6400", label=key, color="blue") for key in ("one", "two")}
            (folder / "annotations.json").write_bytes(run.encode({
                uri: dict(rating=4, color="green", rejected=False, markers=markers),
                other: dict(rating=1, color="red", rejected=True, markers={}),
            }))
            sep = "\\" if windows else "/"
            (folder / "folder-skips.json").write_bytes(run.encode(dict(version=1, folders={
                filename.rsplit(sep, 1)[0]: dict(intro_seconds=8, outro_seconds=35),
                second.rsplit(sep, 1)[0]: dict(intro_seconds=15, outro_seconds=12),
            })))
            items = [dict(uri=uri, title=title, kind="video"), dict(uri=other, title="第二段", kind="video")]
            (folder / "queue.json").write_bytes(run.encode(dict(version=1, order="sequential", items=items)))
        (self.copy / "backup.json").write_bytes(run.encode(dict(
            schema_version=1, app_version="0.0.67", exported_unix_secs=1700000000,
            sections=dict(keymap_json=keys.decode()))))
        (self.copy / "list.m3u8").write_bytes(
            f"#EXTM3U\n#EXTINF:-1,{title}\n{filename}\n#EXTINF:-1,第二段\n{second}\n".encode())

    def inspect(self, *args, platform="macos", ok=True):
        result = subprocess.run([sys.executable, "-B", str(Path(__file__).with_name("inspect_copy.py")),
                                 platform, str(self.copy), *map(str, args)],
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0 if ok else 1, result.stderr)
        for private in (self.copy.name.encode(), b"private-example", b"My private", b"Private title",
                        b"clips", b"file://", b"Traceback"):
            self.assertNotIn(private, result.stdout + result.stderr)
        if ok:
            self.assertEqual(result.stderr, b"")
            return json.loads(result.stdout)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"Rejected", result.stderr)

    def test_external_macos_copy_is_not_synthetic_or_a_release_attestation(self):
        self.example()
        before = contents(self.copy)
        with self.assertRaises((OSError, RuntimeError)):
            run.run("verify", self.copy)
        report = self.inspect()
        self.assertEqual(report["kind"], "provided-copy")
        self.assertEqual(report["reference_capture"], "unverified")
        self.assertEqual(report["normal"]["queue"], 2)
        for mode in ("normal", "portable_data"):
            self.assertEqual(report[mode]["annotations"], 2)
            self.assertEqual(report[mode]["markers"], 2)
            self.assertEqual(report[mode]["out_of_range_markers"], 0)
            self.assertEqual(report[mode]["folder_skips"], 2)
        self.assertEqual(report["normal"]["linked_progress_favorites"], 1)
        self.assertEqual(report["portable_data"]["extra_bindings"], 2)
        self.assertEqual(report["sha256"], {name: sha256(value).hexdigest() for name, value in before.items()})
        self.assertEqual(contents(self.copy), before)
        self.inspect(platform="windows", ok=False)

    def test_external_windows_copy_and_byte_for_byte_restore(self):
        self.example(windows=True)
        pristine = self.root / "saved"
        for name, data in contents(self.copy).items():
            (pristine / name).parent.mkdir(parents=True, exist_ok=True)
            (pristine / name).write_bytes(data)
        report = self.inspect("--against", pristine, platform="windows")
        self.assertTrue(report["compared"])
        self.inspect("--against", self.copy, platform="windows", ok=False)
        (self.copy / "portable_data/notes/notes.md").write_bytes(b"My private edits")
        self.inspect("--against", pristine, platform="windows", ok=False)
        self.assertEqual((pristine / "portable_data/notes/notes.md").read_bytes(), b"My private notes")

    def test_duplicate_queue_identity_fails_even_when_the_playlist_agrees(self):
        self.example()
        queue = self.copy / "normal/queue.json"
        document = json.loads(queue.read_bytes())
        document["items"] *= 2
        queue.write_bytes(run.encode(document))
        playlist = self.copy / "list.m3u8"
        playlist.write_bytes(b"#EXTM3U\n" + playlist.read_bytes().split(b"\n", 1)[1] * 2)
        self.inspect(ok=False)

    def test_copy_errors_reject_without_disclosure_or_repairs(self):
        self.example()
        raw = contents(self.copy)
        records = raw["normal/records.tsv"]
        backup = json.loads(raw["backup.json"])
        backup["sections"]["settings_conf"] = "private-example"
        cases = [
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"6400"', b'"06400"',1)),
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"6400"', b'"6401"',1)),
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"green"', b'"unknown"')),
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"rejected": true', b'"rejected": false')),
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"one"', b'"bad/id"')),
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"label": "one"',
                                                                               f'"label": "{"x" * 257}"'.encode())),
            ("normal/annotations.json", raw["normal/annotations.json"].replace(b'"label": "one"',
                                                                               b'"label": "a\\u202eb"')),
            ("portable_data/folder-skips.json", raw["portable_data/folder-skips.json"].replace(b'"version": 1',b'"version": 2')),
            ("normal/folder-skips.json", raw["normal/folder-skips.json"].replace(b'"/other"',b'"/unknown"')),
            ("normal/folder-skips.json", raw["normal/folder-skips.json"].replace(b'35',b'-1')),
            ("normal/records.tsv", records[:-1]),
            ("normal/records.tsv", records + records),
            ("normal/records.tsv", records[:-1] + b"\tfuture=keep\n"),
            ("normal/records.tsv", records[:-2] + b"\n"),
            ("normal/records.tsv", records.replace(b"f" * 256, b"0" * 256)),
            ("portable_data/recent.tsv", raw["portable_data/recent.tsv"].replace(b"6669", b"6169", 1)),
            ("normal/queue.json", raw["normal/queue.json"].replace(b"file:///", b"https://")),
            ("normal/queue.json", raw["normal/queue.json"].replace(b"%23", b"%zz")),
            ("normal/queue.json", raw["normal/queue.json"].replace(b"{", b'{"version": 1,', 1)),
            ("portable_data/settings.conf", raw["normal/settings.conf"]),
            ("portable_data/settings.conf", raw["portable_data/settings.conf"] * 2),
            ("normal/settings.conf", raw["normal/settings.conf"] + b"future = keep\n"),
            ("normal/keymap.json", raw["normal/keymap.json"].replace(b"alt-d", b"d")),
            ("normal/notes/notes.md", b" " * (256 * 1024 + 1)),
            ("backup.json", run.encode(backup)),
            ("backup.json", raw["backup.json"].replace(b"0.0.67", b"0.0.68")),
            ("backup.json", raw["backup.json"].replace(b"alt-d", b"alt-c")),
            ("list.m3u8", raw["list.m3u8"].replace(b"Private title", b"Different")),
            ("list.m3u8", raw["list.m3u8"].replace(b"/clips/", b"file:///clips/")),
        ]
        for name, changed in cases:
            with self.subTest(name=name):
                file = self.copy / name
                self.assertNotEqual(raw[name], changed)
                file.write_bytes(changed)
                self.inspect(ok=False)
                self.assertEqual(file.read_bytes(), changed)
                file.write_bytes(raw[name])

    def test_copy_ignores_unselected_files_and_refuses_markers_and_links(self):
        self.example()
        (self.copy / "normal/not-selected").write_bytes(b"My private notes")
        self.assertNotIn("normal/not-selected", self.inspect()["sha256"])
        for name in ("normal/.iris-profile-restore", "portable_data/.iris-portable-import"):
            marker = self.copy / name
            marker.mkdir()
            self.inspect(ok=False)
            marker.rmdir()
        source = self.copy / "normal/records.tsv"
        alias = self.root / "alias"
        os.link(source, alias)
        self.inspect(ok=False)
        alias.unlink()
        if os.name != "nt":
            source.rename(alias)
            source.symlink_to(alias)
            self.inspect(ok=False)

    def test_synthetic_inventory_cannot_be_reported_as_a_supplied_capture(self):
        # Two digest components leave little room under a long Windows TEMP.
        # Keep both complete and use a short fixture root, like ProfileTests.
        self.copy = self.root / "pvt"
        run.run("create", self.copy)
        self.inspect(ok=False)
        run.run("verify", self.copy)

    def test_replaced_before_open_and_changed_after_read_are_rejected(self):
        self.example()
        target = self.copy / "normal/records.tsv"
        twin = self.root / "twin"
        twin.write_bytes(target.read_bytes())
        original_open = os.open

        def replace_before(path, flags):
            if path == target:
                twin.replace(target)
            return original_open(path, flags)

        with patch.object(os, "open", replace_before), self.assertRaises(inspect_copy.Rejected):
            inspect_copy.read_copy(self.copy)

        def edit_during(path, flags):
            if path == self.copy / "list.m3u8":
                target.write_bytes(b"changed")
            return original_open(path, flags)

        with patch.object(os, "open", edit_during), self.assertRaisesRegex(inspect_copy.Rejected, "changed"):
            inspect_copy.read_copy(self.copy)

    def test_copy_does_not_outlive_its_frozen_format_pins(self):
        baseline, pins = run.legacy_snapshot.inputs()
        for wrong in ((dict(baseline, source="0" * 40), pins),
                      (baseline, dict(pins, player=dict(pins["player"], tag="v0.0.68")))):
            with patch.object(run.legacy_snapshot, "inputs", return_value=wrong):
                with self.assertRaisesRegex(inspect_copy.Rejected, "frozen source"):
                    inspect_copy.inspect(self.copy, "windows")

    def test_out_of_range_marker_is_accepted_and_counted_in_copy(self):
        self.example()
        for mode in ("normal", "portable_data"):
            path = self.copy / mode / "annotations.json"
            doc = json.loads(path.read_bytes())
            first_uri = sorted(doc)[0]
            doc[first_uri]["markers"]["beyond"] = dict(
                id="beyond", position_ms="185000", label="beyond duration", color=None
            )
            path.write_bytes(run.encode(doc))
        report = self.inspect()
        for mode in ("normal", "portable_data"):
            self.assertEqual(report[mode]["markers"], 3)
            self.assertEqual(report[mode]["out_of_range_markers"], 1)


if __name__ == "__main__":
    unittest.main()
