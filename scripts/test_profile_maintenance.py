"""Offline counterexamples for the ordinary maintenance probe, with no user profile."""
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_profile_maintenance as probe
else:
    import probe_profile_maintenance as probe


TOKEN = b"a9" * 32
PREVIEW = b"iris-next: preview action=repair to_copy=1 write_bytes=15 confirm=" + TOKEN + b"\n"
COMPLETED = b"iris-next: completed action=repair write_bytes=15 to_copy=1\n"
EXPECTED = dict(to_copy=1, write_bytes=15)
CANCELLED = b"iris-next: cancelled action=repair\n"
CONFLICT = b"iris-next-dev: profile maintenance conflict, existing data cannot be overwritten\n"
REPLAY = b"iris-next-dev: profile maintenance confirmation rejected; preview again\n"
CHANGED = b"iris-next-dev: profile maintenance source or target changed, preview again\n"


class MaintenanceTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        env = probe.restart.environment("windows" if os.name == "nt" else "profile", self.root, os.environ)
        self.player = probe.Maintenance(Path(sys.executable), self.root, env)

    def test_exclusive_synthetic_sources_and_ordinary_command_arguments(self):
        player = self.player
        probe.legacy_source(player.old)
        before = probe.snapshot(player.case)
        with self.assertRaises(FileExistsError):
            probe.legacy_source(player.old)
        self.assertEqual(before, probe.snapshot(player.case))
        self.assertFalse(player.profile.exists())
        self.assertEqual(player.args("import-note"),
                         ["--profile-dir", player.parent, "--import-note", player.old, "notes"])
        self.assertEqual(player.args("import-note", stem=probe.UNMATCHED_STEM)[-1], probe.UNMATCHED_STEM)
        self.assertEqual((player.old / "notes" / (probe.UNMATCHED_STEM + ".md")).read_bytes(),
                         probe.UNMATCHED)
        self.assertEqual(player.args("backup"),
                         ["--profile-dir", player.parent, "--backup-profile", player.archive])
        images = player.old / "notes" / "notes.attachments" / hashlib.sha256(b"notes").hexdigest()
        self.assertEqual((images / (probe.FRAME_DIGEST + ".jpg")).read_bytes(), probe.FRAME)
        self.assertIn(probe.FRAME_DIGEST.encode(), probe.MARKDOWN)
        self.assertIn(probe.OMITTED, probe.SETTINGS)
        self.assertNotIn(probe.OMITTED, probe.PREFERENCES)

    def test_complete_attachment_names_fit_a_nested_windows_temp_directory(self):
        def verify(player):
            probe.legacy_source(player.old)
            [image] = [item for item in player.old.rglob("*.jpg") if item.stem == probe.FRAME_DIGEST]
            self.assertEqual(len(image.parent.name), 64)
            self.assertEqual(len(image.stem), 64)
            relative = image.relative_to(player.root.parent)
            # Include separators and NUL with an 80-unit Windows temp path.
            self.assertLessEqual(82 + len(str(relative).encode("utf-16-le")) // 2, 260)

        with patch.object(probe.Maintenance, "verify", verify):
            probe.run(Path(sys.executable))

    def test_cleanup_and_home_isolation_even_on_failure(self):
        selected = []

        def stop(player):
            selected.append(player.root)
            self.assertFalse(player.profile.exists())
            for name in ("HOME", "USERPROFILE", "TMPDIR", "XDG_DATA_HOME", "APPDATA"):
                self.assertEqual(Path(player.env[name]), player.root)
            self.assertFalse(any(key.startswith("IRIS_") for key in player.env))
            self.assertTrue(all(folder.is_relative_to(player.root)
                                for folder in (player.parent, player.old, player.archive)))
            raise RuntimeError("stop")

        with patch.dict(os.environ, IRIS_SETTINGS="old", IRIS_DATA_DIR="other"), \
                patch.object(probe.Maintenance, "verify", stop), self.assertRaisesRegex(RuntimeError, "stop"):
            probe.run(Path(sys.executable))
        self.assertFalse(selected[0].exists())

    def test_receipts_reject_missing_duplicate_reordered_secret_and_extra_fields(self):
        self.assertEqual(probe.receipt(PREVIEW, "preview", "repair", EXPECTED), TOKEN)
        self.assertIsNone(probe.receipt(COMPLETED, "completed", "repair", EXPECTED))
        for index, line in enumerate([
            PREVIEW.rstrip(), PREVIEW + COMPLETED, PREVIEW.replace(b"repair", b"restore"),
            PREVIEW.replace(b"to_copy=1 ", b""), PREVIEW.replace(b"to_copy=1", b"to_copy=01"),
            PREVIEW.replace(b"to_copy=1", b"to_copy=0"), PREVIEW.replace(b"write_bytes=15", b"to_copy=1"),
            PREVIEW.replace(b"confirm=", b"path=secret confirm="), PREVIEW.replace(TOKEN, TOKEN.upper()),
            PREVIEW.replace(TOKEN, TOKEN[:-1]), PREVIEW.replace(TOKEN, TOKEN + b"b"),
            PREVIEW.replace(b"write_bytes=15 ", b"").replace(b"\n", b" write_bytes=15\n"),
            b" " * 1025 + PREVIEW, PREVIEW.replace(b"confirm=", b"confirm=" + TOKEN + b" confirm=")
        ]):
            with self.subTest(index=index), self.assertRaises(RuntimeError) as error:
                probe.receipt(line, "preview", "repair", EXPECTED)
            self.assertNotIn(TOKEN.decode(), str(error.exception))
        for line in (COMPLETED.replace(b"\n", b" confirm=" + TOKEN + b"\n"), CANCELLED, COMPLETED * 2):
            with self.assertRaises(RuntimeError):
                probe.receipt(line, "completed", "repair", EXPECTED)

    def test_denial_needs_the_right_exit_status_reason_and_no_leak(self):
        probe.rejected(1, b"", CONFLICT, "conflict")
        for code, out, err in [
            (0, b"", CONFLICT), (2, b"", CONFLICT), (1, PREVIEW, CONFLICT),
            (1, b"", b""), (1, b"", CONFLICT * 2), (1, b"", CONFLICT.replace(b"conflict", b"changed")),
            (1, b"", CONFLICT.replace(b"\n", b" " + probe.OMITTED + b"\n")),
            (1, b"", CONFLICT.replace(b"\n", b" /path/to/file\n")),
            (1, b"", CONFLICT.replace(b"\n", b" " + TOKEN + b"\n")),
        ]:
            with self.assertRaises(RuntimeError):
                probe.rejected(code, out, err, "conflict")

    def dialogue(self, decision, expect_input, output, *, error=b"", code=0, before="", after="", **kwargs):
        # A real short-lived pipe peer exercises the reader and its cleanup.
        # This only checks the probe. It never initializes or repairs a profile.
        child = (
            "import os, sys\n"
            f"{before}\n"
            f"os.write(1, {PREVIEW!r})\n"
            f"if sys.stdin.buffer.read() != {expect_input!r}: sys.exit(9)\n"
            f"{after}\n"
            f"os.write(1, {output!r})\n"
            f"os.write(2, {error!r})\n"
            f"sys.exit({code})\n"
        )
        return probe.review(self.player, ["-I", "-B", "-c", child], "repair", EXPECTED,
                            decision=decision, **kwargs)

    def test_confirmation_is_bound_to_one_live_preview_and_can_be_cancelled(self):
        self.assertEqual(self.dialogue("confirm", b"confirm " + TOKEN + b"\n", COMPLETED, completed=EXPECTED),
                         TOKEN)
        with self.assertRaisesRegex(RuntimeError, "reused"):
            self.dialogue("cancel", b"cancel\n", CANCELLED)
        self.player.used.clear()
        self.dialogue("cancel", b"cancel\n", CANCELLED)
        self.player.used.clear()
        self.dialogue("eof", b"", CANCELLED)

    def test_replay_or_stale_input_must_fail_and_the_later_edit_must_survive(self):
        stale = b"b8" * 32
        self.player.used.add(stale)
        self.dialogue(stale, b"confirm " + stale + b"\n", b"", error=REPLAY, code=1)
        self.player.used.remove(TOKEN)
        with self.assertRaises(RuntimeError):
            self.dialogue(stale, b"confirm " + stale + b"\n", COMPLETED)
        self.player.used.remove(TOKEN)
        edit = self.player.case / "new"
        with self.assertRaisesRegex(RuntimeError, "wrote data"):
            self.dialogue("confirm", b"confirm " + TOKEN + b"\n", b"", error=CHANGED, code=1,
                          between=lambda: probe.create(edit, b"edit"), after=f"os.unlink('{self.player.case.name}/new')")

    def test_preview_and_cancel_cannot_write_or_claim_success(self):
        for index, phase in enumerate(["before", "after"]):
            with self.subTest(phase=phase), self.assertRaisesRegex(RuntimeError, "changed data|wrote data"):
                self.dialogue("cancel", b"cancel\n", CANCELLED,
                              **{phase: f"open('{self.player.case.name}/new-{index}', 'xb').close()"})
            self.player.used.clear()
        with self.assertRaises(RuntimeError):
            self.dialogue("cancel", b"cancel\n", COMPLETED)
        self.player.used.clear()
        with self.assertRaises(RuntimeError):
            self.dialogue("confirm", b"confirm " + TOKEN + b"\n", COMPLETED * 2, completed=EXPECTED)

    def test_originals_require_every_byte_and_no_extra_files(self):
        folder = self.player.archive
        file = folder / "sample.md"
        probe.create(file, probe.MARKDOWN)
        expected = {file.name: probe.MARKDOWN}
        probe.check_originals(folder, expected)
        with self.assertRaises(RuntimeError):
            probe.check_originals(folder, dict(expected, missing=b"nothing"))
        file.write_bytes(b"x" + probe.MARKDOWN[1:])
        with self.assertRaises(RuntimeError):
            probe.check_originals(folder, expected)
        file.write_bytes(probe.MARKDOWN)
        probe.create(folder / "settings.toml", probe.OMITTED)
        with self.assertRaises(RuntimeError):
            probe.check_originals(folder, expected)

    def test_database_reader_requires_original_owner_revision_digest_and_change_marker(self):
        folder = self.player.archive
        key = hashlib.sha256(b"iris legacy note" + (12).to_bytes(8, "big") + b"notes").hexdigest()[:32]
        owner = list(bytes.fromhex(key))
        card = dict(profile=12, id=owner, assets=owner, conflict_of=None, media=None, legacy_digest=None)
        raw = json.dumps(dict(card=card, digest=hashlib.sha256(probe.MARKDOWN).hexdigest())).encode()
        with closing(sqlite3.connect(folder / probe.DATABASE)) as db:
            db.executescript("""
                PRAGMA application_id=0x49524953;
                CREATE TABLE state(slot,profile,revision);
                INSERT INTO state VALUES (1,12,1);
                CREATE TABLE records(collection,key,revision,value);
                CREATE TABLE changes(collection,key,revision,previous);
            """)
            db.execute("INSERT INTO records VALUES(3,?,1,?)", (key, raw))
            db.execute("INSERT INTO changes VALUES(3,?,1,NULL)", (key,))
            db.commit()
            before = probe.snapshot(folder)
            self.assertEqual(probe.read_note(folder, 12), (key, raw))
            self.assertEqual(probe.snapshot(folder), before)
            with self.assertRaises(RuntimeError):
                probe.read_note(folder, 13)
            for sql, args in [
                ("UPDATE state SET revision=0", ()), ("UPDATE records SET collection=4", ()),
                ("UPDATE records SET revision=2", ()), ("UPDATE changes SET previous=1", ()),
                ("INSERT INTO records SELECT * FROM records", ()), ("DELETE FROM changes", ()),
                ("UPDATE records SET value=?", (raw.replace(b'"digest": "', b'"digest": "a'),)),
                ("UPDATE records SET value=?", (raw.replace(b'"profile": 12', b'"profile": 12.0'),)),
                ("UPDATE records SET value=?", (b'{"card":null,' + raw[1:],)),
            ]:
                with self.subTest(sql=sql), self.assertRaises((ValueError, RuntimeError)):
                    with db:
                        db.execute(sql, args)
                    probe.read_note(folder, 12)
                with db:
                    db.execute("DELETE FROM records")
                    db.execute("DELETE FROM changes")
                    db.execute("UPDATE state SET revision=1")
                    db.execute("INSERT INTO records VALUES(3,?,1,?)", (key, raw))
                    db.execute("INSERT INTO changes VALUES(3,?,1,NULL)", (key,))


if __name__ == "__main__":
    unittest.main()
