"""Unit tests for pure-Python Contract 3 subtitle & component-slot fixtures and CLI wiring."""

import ast
import contextlib
import hashlib
import io
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

SCRIPTS = Path(__file__).resolve().parent
FIXTURES = runpy.run_path(str(SCRIPTS / "tests" / "subtitle_fixtures.py"))
INTERACTIONS = runpy.run_path(str(SCRIPTS / "test-window-interactions.py"))


def _read_uleb128(data: bytes, offset: int) -> tuple[int, int]:
    value = 0
    shift = 0
    while True:
        byte = data[offset]
        offset += 1
        value |= (byte & 0x7F) << shift
        if (byte & 0x80) == 0:
            return value, offset
        shift += 7


def _parse_wasm_sections(wasm: bytes) -> dict[int, bytes]:
    assert wasm[:8] == b"\x00asm\x01\x00\x00\x00"
    sections: dict[int, bytes] = {}
    pos = 8
    while pos < len(wasm):
        sec_id = wasm[pos]
        pos += 1
        size, pos = _read_uleb128(wasm, pos)
        sections[sec_id] = wasm[pos : pos + size]
        pos += size
    assert pos == len(wasm)
    return sections


def _parse_wasm_exports(export_section: bytes) -> dict[str, tuple[int, int]]:
    count, pos = _read_uleb128(export_section, 0)
    exports: dict[str, tuple[int, int]] = {}
    for _ in range(count):
        nlen, pos = _read_uleb128(export_section, pos)
        name = export_section[pos : pos + nlen].decode("utf-8")
        pos += nlen
        kind = export_section[pos]
        pos += 1
        idx, pos = _read_uleb128(export_section, pos)
        exports[name] = (kind, idx)
    assert pos == len(export_section)
    return exports


def _parse_wasm_imports(import_section: bytes) -> list[tuple[str, str]]:
    count, pos = _read_uleb128(import_section, 0)
    imports: list[tuple[str, str]] = []
    for _ in range(count):
        mlen, pos = _read_uleb128(import_section, pos)
        mod = import_section[pos : pos + mlen].decode("utf-8")
        pos += mlen
        nlen, pos = _read_uleb128(import_section, pos)
        name = import_section[pos : pos + nlen].decode("utf-8")
        pos += nlen
        kind = import_section[pos]
        pos += 1
        assert kind == 0  # function import
        _, pos = _read_uleb128(import_section, pos)
        imports.append((mod, name))
    assert pos == len(import_section)
    return imports


class SubtitleFixturesTests(unittest.TestCase):
    def test_component_slot_fixture_is_declarative_and_deterministic(self):
        with tempfile.TemporaryDirectory(prefix="iris-slot-fixture-") as tmp:
            a = FIXTURES["build_component_slot_fixture"](Path(tmp) / "a")
            b = FIXTURES["build_component_slot_fixture"](Path(tmp) / "b")
            self.assertEqual(
                hashlib.sha256(a.read_bytes()).hexdigest(),
                hashlib.sha256(b.read_bytes()).hexdigest(),
            )
            with zipfile.ZipFile(a) as archive:
                for info in archive.infolist():
                    self.assertEqual(info.compress_type, zipfile.ZIP_STORED)
                    self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                manifest = json.loads(archive.read("plugin.json"))
                self.assertEqual(manifest["id"], FIXTURES["SLOT_PLUGIN_ID"])
                self.assertIsNone(manifest["entry"])
                self.assertEqual(manifest["permissions"], [])
                self.assertEqual(len(manifest["component_slots"]), 1)
                slot = manifest["component_slots"][0]
                self.assertEqual(slot["slot_kind"], "media.tools")
                view = json.loads(archive.read(slot["view"]))
                self.assertEqual(view["kind"], "flow")
                self.assertEqual(view["id"], "controls")
                actions = {child["action"] for child in view["children"]}
                self.assertEqual(actions, {"toggle_playback", "translate_track"})

    def test_local_only_translator_fixture_has_valid_wasm_and_zero_network_caps(self):
        with tempfile.TemporaryDirectory(prefix="iris-local-tr-fixture-") as tmp:
            a = FIXTURES["build_local_only_translator_fixture"](Path(tmp) / "a")
            b = FIXTURES["build_local_only_translator_fixture"](Path(tmp) / "b")
            self.assertEqual(
                hashlib.sha256(a.read_bytes()).hexdigest(),
                hashlib.sha256(b.read_bytes()).hexdigest(),
            )
            with zipfile.ZipFile(a) as archive:
                manifest = json.loads(archive.read("plugin.json"))
                self.assertEqual(manifest["id"], FIXTURES["LOCAL_TRANSLATOR_PLUGIN_ID"])
                self.assertEqual(manifest["entry"], "plugin.wasm")
                self.assertEqual(manifest["permissions"], ["subtitle_translate"])
                self.assertEqual(manifest["subtitle_transfer"]["mode"], "local_only")
                self.assertEqual(manifest["subtitle_transfer"]["endpoints"], [])
                wasm = archive.read("plugin.wasm")

            sections = _parse_wasm_sections(wasm)
            self.assertEqual(list(sections.keys()), [1, 2, 3, 5, 6, 7, 10, 11])
            self.assertEqual(
                _parse_wasm_imports(sections[2]),
                [("iris_v2", "host_blob_new"), ("iris_v2", "host_blob_len")],
            )
            exports = _parse_wasm_exports(sections[7])
            self.assertEqual(
                set(exports.keys()),
                {"memory", "iris_abi_version", "iris_alloc", "iris_dealloc", "iris_on_event"},
            )
            self.assertEqual(exports["memory"][0], 2)
            for fn in ("iris_abi_version", "iris_alloc", "iris_dealloc", "iris_on_event"):
                self.assertEqual(exports[fn][0], 0)

    def test_window_interactions_cli_accepts_workbench_subtitle_and_movie(self):
        parse_args = INTERACTIONS["parse_args"]
        parsed = parse_args([
            "--bin", "target/debug/iris",
            "--workbench-subtitle", "target/plugin-v2/examples",
            "--movie", "clip.mp4",
        ])
        self.assertEqual(parsed.workbench_subtitle, Path("target/plugin-v2/examples"))
        self.assertEqual(parsed.movie, Path("clip.mp4"))

        suite = parse_args([
            "--bin", "target/debug/iris",
            "--workbench-suite", "target/plugin-v2/examples",
            "--movie", "clip.mp4",
        ])
        self.assertEqual(suite.workbench_suite, Path("target/plugin-v2/examples"))
        self.assertEqual(suite.movie, Path("clip.mp4"))
        prefs = parse_args(["--bin", "iris", "--preference-outcomes", "--movie", "clip.mp4"])
        self.assertTrue(prefs.preference_outcomes)

        with self.assertRaises(SystemExit):
            parse_args(["--bin", "target/debug/iris", "--movie", "clip.mp4"])

    def test_workbench_suite_checks_playlist_with_paused_private_clip(self):
        suite = INTERACTIONS["check_workbench_suite"]

        @contextlib.contextmanager
        def fresh_session(_binary):
            with tempfile.TemporaryDirectory() as folder:
                session = Mock(private_dir=Path(folder))
                session.pause_playback.return_value = True
                session.get_prop.return_value = "yes"
                yield session

        def playlist(session, clip):
            self.assertTrue(clip.is_relative_to(session.private_dir))
            self.assertEqual(clip.read_bytes(), b"shared clip")
            session.open_and_wait.assert_called_once_with(clip)
            session.pause_playback.assert_called_once_with()
            session.get_prop.assert_called_with("pause")
            return {"manual_eof": {"samples": 3}}

        others = {name: Mock() for name in (
            "check_startup_recovery", "check_plugin_lifecycle", "check_workbench_components",
            "check_workbench_dial", "check_workbench_video", "check_workbench_subtitle",
            "check_workbench_windows", "check_playback_desk", "focus_test_window",
            "check_preference_outcomes", "close_last_window",
        )}
        with (tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()),
              patch.dict(suite.__globals__, others, IrisHarnessSession=fresh_session,
                         check_playlist_drop=playlist, make_movie=Mock(side_effect=AssertionError))):
            root = Path(folder)
            video = root / "workbench.mp4"
            video.write_bytes(b"shared clip")
            result = suite(root / "iris", root / "examples", video)
            self.assertEqual(result["playlist-drop"], {"manual_eof": {"samples": 3}})
            self.assertIs(result["preference-outcomes"], others["check_preference_outcomes"].return_value)
            others["check_preference_outcomes"].assert_called_once()
            closed_cases = [call.args[1] for call in others["close_last_window"].call_args_list]
            self.assertCountEqual(closed_cases, (
                "workbench/components", "workbench/amber-dial", "workbench/amber-dial-marks",
                "workbench/deep-cinema", "workbench/playlist-drop",
            ))

    def test_workbench_suite_keeps_independent_results_but_rejects_partial_run(self):
        suite = INTERACTIONS["check_workbench_suite"]
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            video = root / "input.mp4"
            video.write_bytes(b"clip")
            output = root / "out.json"

            def failed(*args):
                raise AssertionError("private marker")

            with patch.dict(suite.__globals__, check_startup_recovery=failed,
                            check_plugin_lifecycle=lambda *_: {"verified": True}, IrisHarnessSession=failed):
                with (contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()),
                      self.assertRaises(ExceptionGroup) as errors):
                    suite(root / "iris", root, video, output)
            receipt = json.loads(output.read_bytes())
            self.assertEqual(len(errors.exception.exceptions), len(receipt["failed"]))
            self.assertEqual(receipt["lifecycle"], {"verified": True})
            self.assertCountEqual(receipt["failed"], (
                "recovery", "components", "amber-dial", "amber-dial-marks", "deep-cinema",
                "subtitle", "windows", "playback-desk", "playlist-drop", "preference-outcomes",
            ))
            self.assertNotIn("private marker", output.read_text(encoding="utf-8"))

    def test_subtitle_plaintext_leak_check_scans_recursively_and_requires_logs(self):
        scan = INTERACTIONS["assert_no_subtitle_plaintext_leaked"]
        secret = "IRIS-E2E-SUBTITLE-PLAINTEXT-SENTINEL-90731"
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            log_path = root / "stderr.log"
            log_path.write_text("clean stderr\n", encoding="utf-8")
            sub_dir = root / "subtitle-media"
            sub_dir.mkdir()
            (sub_dir / "clip-sub.srt").write_text(f"1\n00:00:00,000 --> 00:00:01,000\n{secret}\n", encoding="utf-8")

            # Missing or empty logs/ fails closed.
            with self.assertRaisesRegex(AssertionError, "structured log files"):
                scan(root, log_path, secret, exclude_dirs=(sub_dir,))
            (root / "logs" / "nested").mkdir(parents=True)
            with self.assertRaisesRegex(AssertionError, "structured log files"):
                scan(root, log_path, secret, exclude_dirs=(sub_dir,))

            # Clean nested structured log passes while input SRT under excluded sub_dir is ignored.
            nested_log = root / "logs" / "nested" / "events.jsonl"
            nested_log.write_text('{"event":"ok"}\n', encoding="utf-8")
            scanned = scan(root, log_path, secret, exclude_dirs=(sub_dir,))
            self.assertIn(nested_log, scanned)

            # Plaintext leak inside nested logs/ subdirectory is caught (rglob).
            nested_log.write_text(f'{{"msg":"{secret}"}}\n', encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "subtitle plaintext leaked"):
                scan(root, log_path, secret, exclude_dirs=(sub_dir,))
            nested_log.write_text('{"event":"ok"}\n', encoding="utf-8")

            # Plaintext leak flushed to plugins-v2 state directory is caught.
            plugin_state = root / "plugins-v2" / "state.json"
            plugin_state.parent.mkdir(parents=True)
            plugin_state.write_text(secret, encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "subtitle plaintext leaked"):
                scan(root, log_path, secret, exclude_dirs=(sub_dir,))

    def test_close_last_window_enforces_zero_exit_and_joins_reader(self):
        close_last = INTERACTIONS["close_last_window"]
        session = Mock()
        session.proc.wait.return_value = 0
        with patch.dict(close_last.__globals__, reply=Mock(return_value="ok")):
            close_last(session, "clean")
        session.reader.join.assert_called_once_with(timeout=5)

        session_crash = Mock()
        session_crash.proc.wait.return_value = 139
        with patch.dict(close_last.__globals__, reply=Mock(return_value="ok")):
            with self.assertRaisesRegex(AssertionError, "exit code 139"):
                close_last(session_crash, "crash")

        session_hang = Mock()
        session_hang.proc.wait.side_effect = subprocess.TimeoutExpired("iris", 12)
        with patch.dict(close_last.__globals__, reply=Mock(return_value="ok")):
            with self.assertRaisesRegex(AssertionError, "timed out"):
                close_last(session_hang, "hang")

    def test_panel_windows_has_zero_bare_asserts_and_frozen_guard_rejects_next_tree(self):
        tree = ast.parse((SCRIPTS / "test-panel-windows.py").read_text(encoding="utf-8"))
        asserts = [node.lineno for node in ast.walk(tree) if isinstance(node, ast.Assert)]
        self.assertEqual(asserts, [])
        with self.assertRaisesRegex(ValueError, "frozen 0.0.67 checkout"):
            INTERACTIONS["require_frozen_checkout"]("test-window-interactions.py")

    def test_workbench_catalog_season_jump_rejects_background_autoplay_without_page_switch(self):
        catalog_script = runpy.run_path(str(SCRIPTS / "test-workbench-catalog.py"))
        verify = catalog_script["verify_season_jump_did_not_autoplay"]
        # Normal control: stayed on series page, jump=1000, committed_generation unchanged.
        verify("series", {"jump": 1000}, {"committed_generation": 4}, 1000, 4)
        # Regression (IR-141): stayed on series page but first Enter incremented committed_generation.
        with self.assertRaisesRegex(AssertionError, "season jump autoplayed"):
            verify("series", {"jump": 1000}, {"committed_generation": 5}, 1000, 4)
        # Page switched away from series or wrong target also fail.
        with self.assertRaisesRegex(AssertionError, "season jump autoplayed"):
            verify("player", {"jump": 1000}, {"committed_generation": 4}, 1000, 4)
        with self.assertRaisesRegex(AssertionError, "wrong target"):
            verify("series", {"jump": 999}, {"committed_generation": 4}, 1000, 4)


if __name__ == "__main__":
    unittest.main()
