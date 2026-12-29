"""Offline counterexamples for M0-1d. No legacy application or user profile."""
from hashlib import sha256
import json
import os
from pathlib import Path
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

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
                         "4414c64d7675d5ba4fa2e37d815e960d5f8d38c1b14bcea00def064221ba7f20")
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
                         {"settings.conf", "keymap.json", "queue.json", "recent.tsv", "records.tsv"})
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
        self.assertEqual(set(cases), set("rpdtucxj"))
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


if __name__ == "__main__":
    unittest.main()
