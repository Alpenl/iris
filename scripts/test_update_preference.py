"""Offline checks of the probe's verifier. No installed player or profile is used."""
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_update_preference as probe
else:
    import probe_update_preference as probe


TOKEN = b"83ac" * 16
OTHER = b"91de" * 16
PREVIEW = (b"iris-next: preview action=update-policy offline preference-only user-policy=notify "
           b"policy-source=default update-source=unavailable automatic-check=stopped check-now=stopped "
           b"download=stopped install=blocked scope=current-player reason=no-next-installation-record "
           b"selected-policy=disabled confirm=" + TOKEN + b"\n")
SAVED = (b"iris-next: offline saved action=update-policy user-policy=disabled policy-source=profile "
         b"update-source=unavailable automatic-check=stopped check-now=stopped download=stopped "
         b"install=blocked scope=current-player reason=no-next-installation-record\n")
CANCELLED = b"iris-next: cancelled action=update-policy\n"
REPLY = b"iris-next-dev: profile maintenance confirmation rejected; preview again\n"
CHANGED = b"iris-next-dev: profile or update preference changed, review again\n"
BUSY = b"iris-next-dev: profile in use, close the other instance and try again\n"
TTY = (b"Save this local preference only. No update source is enabled. "
       b"Nothing will be sent, downloaded or installed.\nEnter 'confirm " + TOKEN
       + b"' to save or 'cancel' to keep the current setting.\n")


class PreferenceTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        env = probe.restart.environment("windows" if os.name == "nt" else "profile", root, os.environ)
        self.player = probe.Preference(Path(sys.executable), root, env)
        self.player.profile.mkdir(mode=0o700)
        self.policy = self.player.profile / "update-policy"

    def test_only_the_exact_current_choice_target_and_offline_scope_can_be_confirmed(self):
        self.assertEqual(probe.preview(PREVIEW, None, "disabled"), TOKEN)
        for old, new in [
            (b"notify", b"disabled"), (b"default", b"profile"), (b"disabled", b"pre-download"),
            (b"offline ", b""), (b"preference-only ", b""), (b"unavailable", b"enabled"),
            (b"download=stopped", b"download=stage"), (b"install=blocked", b"install=allowed"),
            (b"check-now=stopped", b"check-now=notify"), (b"automatic-check=stopped", b""),
            (b"scope=current-player", b"scope=selector-only"),
            (b"reason=no-next-installation-record", b"reason=manual-installation"),
            (b"confirm=", b"file=private confirm="), (b"confirm=", b"confirm=" + TOKEN + b" confirm="),
            (TOKEN, TOKEN.upper()), (TOKEN, TOKEN[:-1]), (b"\n", b""), (b"\n", b"\n" + SAVED),
        ]:
            with self.subTest(field=old), self.assertRaises(RuntimeError) as failure:
                probe.preview(PREVIEW.replace(old, new), None, "disabled")
            self.assertNotIn(TOKEN.decode(), str(failure.exception))
            self.assertNotIn("private", str(failure.exception))
        with self.assertRaises(RuntimeError):
            probe.preview(PREVIEW, "notify", "disabled")

    def test_failure_requires_the_exact_diagnostic_exit_and_no_stdout(self):
        probe.outcome(1, b"", BUSY, error="busy")
        for code, out, err in [(0, b"", BUSY), (2, b"", BUSY), (1, SAVED, BUSY), (1, b"", REPLY),
                               (1, b"", BUSY + TOKEN), (1, b"", BUSY * 2), (1, b"", b"")]:
            with self.assertRaises(RuntimeError):
                probe.outcome(code, out, err, error="busy")
        for code, out, err in [(1, SAVED, b""), (0, SAVED, b"private"), (0, SAVED * 2, b"")]:
            with self.assertRaises(RuntimeError):
                probe.outcome(code, out, err, expected=SAVED)

    def test_slot_check_rejects_a_missing_write_and_side_effects_even_with_correct_bytes(self):
        case = self.player.case
        work = self.player.profile / "personal-note"
        work.write_bytes(b"prior")
        before = probe.snapshot(case)
        def check():
            probe.only_publication(case, before, self.policy, b"disabled")

        with self.assertRaises(RuntimeError):
            check()
        self.policy.write_bytes(b"notify")
        with self.assertRaises(RuntimeError):
            check()
        self.policy.write_bytes(b"disabled")
        check()
        work.rename(self.player.root / "held")
        work.write_bytes(b"prior")
        with self.assertRaises(RuntimeError):
            check()
        before = probe.snapshot(case)
        (self.player.profile / "settings.toml").write_bytes(b"unrelated")
        with self.assertRaises(RuntimeError):
            check()

    def test_staged_build_probe_checks_all_inputs_without_running_them(self):
        folder = self.player.case / "assembly"
        pin, inputs = probe.staged_fixture(folder)
        data = folder / "next-build.json"
        self.assertEqual(probe.digest(data), pin)
        build = probe.restart.parse_evidence_json(data.read_bytes())
        root = folder / "payload" / build["identity"]["root"]
        records = build["files"]
        self.assertEqual(len(records), 4)
        for file in inputs:
            self.assertEqual(records[file.relative_to(root).as_posix()]["sha256"], probe.digest(file))
        worker, seal, _ = inputs
        self.assertEqual(seal.read_bytes(), probe.digest(worker).encode() + b"\n")
        policy = root / build["identity"]["compliance"] / "next-install.json"
        self.assertEqual(probe.restart.parse_evidence_json(policy.read_bytes())["input_sha256"], pin)
        with patch.object(self.player, "check") as checked:
            self.player.check_assembly()
        self.assertEqual(len(checked.call_args_list), 7)
        self.assertEqual([call.kwargs.get("error") for call in checked.call_args_list],
                         [None, "assembly", "assembly", "assembly", None, "assembly", "assembly"])

    def test_recovery_copy_has_the_selected_generation_and_no_other_files(self):
        case = self.player.case
        for committed in (False, True):
            source = case / ("committed" if committed else "uncommitted")
            scope, fields, works = probe.recovery_fixture(source, committed=committed)
            for folder in ["programs", "staging"]:
                self.assertEqual((scope[1].parent / folder).is_dir(), not committed)
            self.assertEqual(fields["selected"], 8 if committed else 4)
            self.assertEqual(fields["withdrawn"], "true" if committed else "false")
            self.assertEqual(fields["files"], 3 if committed else 1)
            output = case / ("export-after" if committed else "export-before")
            output.mkdir()
            before = probe.snapshot(case)
            folder = output / "Iris-recovered-work"

            def check():
                probe.only_work_publication(case, before, output, works)

            with self.assertRaises(RuntimeError):
                check()
            for name, data in works.items():
                target = folder / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(data)
            check()
            (folder / "note.md").write_bytes(b"before upgrade" if committed else b"edited after commit")
            with self.assertRaisesRegex(RuntimeError, "wrong generation"):
                check()
            (folder / "note.md").write_bytes(works["note.md"])
            (folder / "grants").write_bytes(b"do not copy")
            with self.assertRaisesRegex(RuntimeError, "unexpected exported tree"):
                check()
            (folder / "grants").unlink()
            check()
            (source / "security/revocations/programs.json").write_bytes(b"lost")
            with self.assertRaisesRegex(RuntimeError, "changed the installation"):
                check()

    def test_recovery_confirmation_is_specific_to_phase_and_revocation(self):
        _, expected, _ = probe.recovery_fixture(self.player.case / "synthetic", committed=True)
        action = "export-update-work"
        fields = b" ".join(f"{key}={value}".encode() for key, value in expected.items())
        preview = b"iris-next: preview action=export-update-work " + fields + b" confirm=" + TOKEN + b"\n"
        self.assertEqual(probe.maintenance.receipt(preview, "preview", action, expected), TOKEN)
        for before, after in [
            (b"selected=8", b"selected=4"), (b"withdrawn=true", b"withdrawn=false"),
            (b"withdrawal-source=local", b"withdrawal-source=remote"),
            (b"phase=committed", b"phase=trial"), (b"files=3", b"files=1"),
            (b"offline=true", b"offline=false"), (b"install=blocked", b"install=allowed"),
        ]:
            with self.subTest(field=before), self.assertRaises(RuntimeError):
                probe.maintenance.receipt(preview.replace(before, after), "preview", action, expected)

    def exchange(self, decision, reply, out, *, err=b"", code=0, first="", last="",
                 between=None, terminal=False, prompt=PREVIEW, guidance=TTY):
        # One private pipe peer verifies the harness itself, never a player substitute.
        script = (
            "import os,sys,pathlib\n"
            f"path=pathlib.Path({str(self.policy.relative_to(self.player.root))!r})\n"
            f"{first}\n"
            f"os.write(1, {prompt!r})\n"
            f"if os.isatty(0) != {terminal!r}: sys.exit(7)\n"
            f"if os.isatty(0): os.write(2, {guidance!r})\n"
            "reply=sys.stdin.buffer.readline() if os.isatty(0) else sys.stdin.buffer.read()\n"
            f"if reply != {reply!r}: sys.exit(8)\n"
            f"{last}\n"
            f"os.write(1, {out!r})\n"
            f"os.write(2, {err!r})\n"
            f"sys.exit({code})\n"
        )
        return probe.dialogue(self.player, ["-I", "-B", "-c", script], None, "disabled",
                              decision, between=between, terminal=terminal)

    def test_confirmation_needs_fresh_code_and_publication(self):
        confirm = b"confirm " + TOKEN + b"\n"
        with self.assertRaises(RuntimeError):
            self.exchange("save", confirm, SAVED)
        with self.assertRaises(RuntimeError):
            self.exchange("cancel", b"cancel\n", CANCELLED)
        self.player.used.clear()
        self.assertEqual(self.exchange("save", confirm, SAVED, last="path.write_bytes(b'disabled')"), TOKEN)
        self.assertEqual(self.policy.read_bytes(), b"disabled")

    def test_cancel_eof_blank_replay_and_truncated_confirmation(self):
        for decision, reply in [("cancel", b"cancel\n"), ("eof", b""), ("blank", b"\n")]:
            self.player.used.clear()
            self.exchange(decision, reply, CANCELLED)
        self.player.used = {OTHER}
        self.exchange(OTHER, b"confirm " + OTHER + b"\n", b"", err=REPLY, code=1)
        self.player.used.clear()
        self.exchange("truncated", b"confirm " + TOKEN, b"", err=REPLY, code=1)
        self.player.used = {OTHER}
        with self.assertRaises(RuntimeError):
            self.exchange(OTHER, b"confirm " + OTHER + b"\n", SAVED)
        self.assertFalse(self.policy.exists())

    def test_early_write_cancel_side_effect_or_false_success_is_not_a_pass(self):
        for action in ("first", "last"):
            self.player.used.clear()
            with self.assertRaises(RuntimeError):
                self.exchange("cancel", b"cancel\n", CANCELLED, **{action: "path.touch()"})
            self.policy.unlink()
        self.player.used.clear()
        with self.assertRaises(RuntimeError):
            self.exchange("cancel", b"cancel\n", SAVED)

    def test_stale_confirmation_must_preserve_the_intervening_change(self):
        def intervening():
            self.policy.write_bytes(b"pre-download")

        confirm = b"confirm " + TOKEN + b"\n"
        self.exchange("stale", confirm, b"", err=CHANGED, code=1, between=intervening)
        self.assertEqual(self.policy.read_bytes(), b"pre-download")
        self.policy.unlink()
        self.player.used.clear()
        with self.assertRaises(RuntimeError):
            self.exchange("stale", confirm, b"", err=CHANGED, code=1, between=intervening,
                          last="path.write_bytes(b'disabled')")

    def test_unexpected_write_while_checking_contention_must_not_become_the_baseline(self):
        with self.assertRaisesRegex(RuntimeError, "before a decision"):
            self.exchange("cancel", b"cancel\n", CANCELLED,
                          between=lambda: self.policy.write_bytes(b"pre-download"))

    def test_only_the_explicitly_selected_binary_can_count(self):
        binary = self.player.root / "candidate"
        binary.write_bytes(b"first")

        def changed(player):
            self.assertEqual(player.binary, binary)
            binary.write_bytes(b"second")

        with patch.object(probe.Preference, "verify", changed), self.assertRaisesRegex(RuntimeError, "changed"):
            probe.run(binary)

    @unittest.skipUnless(hasattr(os, "openpty"), "no local pseudoterminal")
    def test_terminal_guidance_must_reference_the_same_confirmation_and_cancel(self):
        self.exchange("cancel", b"cancel\n", CANCELLED, terminal=True)
        self.player.used.clear()
        with self.assertRaises(RuntimeError):
            self.exchange("cancel", b"cancel\n", CANCELLED, terminal=True, guidance=TTY.replace(TOKEN, OTHER))

    def test_isolated_inputs_cleanup_and_no_legacy_environment_on_failure(self):
        roots = []

        def stop(player):
            roots.append(player.root)
            for name in ("HOME", "USERPROFILE", "XDG_DATA_HOME", "TMP", "TEMP", "TMPDIR", "APPDATA"):
                self.assertEqual(Path(player.env[name]), player.root)
            self.assertFalse(any(k.startswith("IRIS_") for k in player.env))
            self.assertTrue(player.parent.is_relative_to(player.root))
            self.assertFalse(player.profile.exists())
            raise RuntimeError("simulated stop")

        with patch.dict(os.environ, IRIS_SETTINGS="old", IRIS_DATA_DIR="old-data"), \
                patch.object(probe.Preference, "verify", stop), self.assertRaisesRegex(RuntimeError, "simulated stop"):
            probe.run(Path(sys.executable))
        self.assertFalse(roots[0].exists())


if __name__ == "__main__":
    unittest.main()
