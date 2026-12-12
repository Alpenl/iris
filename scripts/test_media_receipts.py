"""Replay the offline media checks without building or launching media tools."""
import contextlib
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))


def load_script(name):
    spec = spec_from_file_location(name, SCRIPTS / f"test-plugin-v2-{name}.py")
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


playback = load_script("playback")
transport = load_script("transport")

HLS_LOG = """    Finished 'test' profile
running 1 test
hls.m3u8: mpv=mpv v0.42.0 ffmpeg=9.0.2
hls.m3u8: native decode/seek passed; null output |avsync| p95=0.011287s n=78
test real_hls_decode_through_scoped_rewritten_manifest ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 2.64s
"""
ZERO_TESTS = """running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 0.00s
"""


class PlaybackTests(unittest.TestCase):
    def test_native_decode_and_single_threaded_windows_layout(self):
        playback.verify_playback(HLS_LOG)
        prefix = f"test {playback.HLS_TEST} ... "
        serial = HLS_LOG.replace(prefix, "").replace("hls.m3u8:", prefix + "hls.m3u8:", 1)
        playback.verify_playback(serial.replace("\n", "\r\n"))
        playback.verify_playback(HLS_LOG.replace("0.011287", "0.150000"))

    def test_only_one_exact_success_counts(self):
        for log in (
            ZERO_TESTS, ZERO_TESTS + HLS_LOG, HLS_LOG * 2,
            HLS_LOG.replace(playback.HLS_TEST, playback.HLS_TEST + "_other"),
            HLS_LOG.replace("... ok", "... ignored"),
            HLS_LOG.replace("... ok", "... FAILED\nok"),
            HLS_LOG.replace("0 ignored", "1 ignored"),
            HLS_LOG.split("test result:")[0],
        ):
            with self.subTest(log=log), self.assertRaises(ValueError):
                playback.verify_playback(log)

    def test_measurement_must_be_from_this_run(self):
        marker = next(line for line in HLS_LOG.splitlines() if "decode/seek" in line)
        for value in ("", marker + "\n" + marker, marker.replace("n=78", "n=19"),
                      marker.replace("0.011287", "NaN"), marker.replace("0.011287", "0.151000")):
            with self.subTest(value=value), self.assertRaises(ValueError):
                playback.verify_playback(marker + "\n" + HLS_LOG.replace(marker, value))


class TransportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # The archived Windows run predates moving the test to player_scoped_plugin.
        path = SCRIPTS.parent / "docs/benchmarks/plugin-v2-windows-4k-transport-2026-11-25.json"
        cls.archive = json.loads(path.read_text(encoding="utf-8"))
        cls.log = cls.archive["output"].replace("player::scoped::tests::adaptive::transport::", "")
        cls.marker = next(line for line in cls.log.splitlines() if line.startswith("IRIS_V2_TRANSPORT_RECEIPT="))

    def verify(self, log, *, debug=True, duration=600.29):
        return transport.verify_transport(log, self.archive["fixture"], debug, duration)

    def test_complete_serial_run(self):
        self.assertEqual(self.verify(self.log.replace("\n", "\r\n")), self.archive["transport"])

    def test_reject_unrelated_duplicate_or_incomplete_output(self):
        for label, log in {
            "other test": self.archive["output"],
            "no tests": ZERO_TESTS + self.marker,
            "no marker": self.log.replace(self.marker, ""),
            "repeated": self.log.replace(self.marker, self.marker + "\n" + self.marker),
            "bad json": self.log.replace(self.marker, "IRIS_V2_TRANSPORT_RECEIPT={"),
            "interrupted": self.log.split("\nok\n")[0],
        }.items():
            with self.subTest(label=label), self.assertRaises(ValueError):
                self.verify(log)

    def test_receipt_must_match_process_profile_and_wall_time(self):
        with self.assertRaises(ValueError):
            self.verify(self.log, debug=False)
        with self.assertRaises(ValueError):
            self.verify(self.log, duration=0.1)

    def test_transport_measurement_integrity(self):
        original = self.archive["transport"]
        for field, invalid in {
            "elapsed_seconds": 599, "deadline_misses": 1, "samples": [], "cleanup_ms": None,
            "sampled_host_ledger_bytes": -1, "paced_bytes_per_second": float("inf"),
            "target_bytes_per_second": 1, "total_bytes": original["total_bytes"] - 1,
        }.items():
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.verify_payload({**original, field: invalid})

    def test_reject_partial_or_inconsistent_reads(self):
        original = self.archive["transport"]
        first, *rest = original["samples"]
        for changes in (
            {"deadline_missed": True}, {"bytes": first["bytes"] - 1}, {"fetch_ms": 0},
            {"bytes_per_second": float("nan")}, {"bytes_per_second": 1},
            {"fetch_ms": 10000, "bytes_per_second": first["bytes"] / 10},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.verify_payload({**original, "samples": [{**first, **changes}, *rest]})

    def verify_payload(self, payload):
        self.verify(self.log.replace(self.marker, "IRIS_V2_TRANSPORT_RECEIPT=" + json.dumps(payload)))


class ReceiptPublicationTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(contextlib.redirect_stderr(io.StringIO()))

    def test_missing_tools_replace_prior_success_in_both_commands(self):
        for module, path, options in (
            (playback, self.root / "target/v2-contracts/adaptive-receipt.json", []),
            (transport, self.root / "custom.json", ["--ffprobe", __file__, "--output", str(self.root / "custom.json")]),
        ):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('{"exit_code": 0, "output": "stale"}', encoding="utf-8")
            argv = [module.__file__, "--ffmpeg", str(self.root / "missing"), *options]
            with self.subTest(path=path), patch.object(module, "ROOT", self.root), patch.object(sys, "argv", argv):
                with self.assertRaises(SystemExit) as failure:
                    module.main()
                receipt = json.loads(path.read_text(encoding="utf-8"))
                self.assertNotEqual(receipt["exit_code"], 0)
                self.assertEqual(failure.exception.code, receipt["exit_code"])
                self.assertNotIn("output", receipt)

    def test_zero_test_filter_and_process_status_both_gate_publication(self):
        path = self.root / "target/v2-contracts/adaptive-receipt.json"
        fixtures = path.parent / "adaptive"
        fixtures.mkdir(parents=True)
        (fixtures / "hls-99.ts").write_bytes(b"stale")
        (fixtures / "unrelated").write_bytes(b"untouched")
        for status, log, expected in ((0, HLS_LOG, 0), (0, ZERO_TESTS, 1), (101, HLS_LOG, 101)):
            def run(command, **kwargs):
                self.assertFalse(path.exists())
                if command[0] == "cargo":
                    self.assertIn("--exact", command)
                    self.assertIn(playback.HLS_TEST, command)
                    return subprocess.CompletedProcess(command, status, log)
                (kwargs["cwd"] / command[-1]).write_bytes(b"fixture")
                if command[-1] == "hls.m3u8":
                    (kwargs["cwd"] / "hls-00.ts").write_bytes(b"segment")
                return subprocess.CompletedProcess(command, 0)

            with (self.subTest(status=status, expected=expected),
                  patch.object(playback, "ROOT", self.root),
                  patch.object(sys, "argv", [playback.__file__, "--ffmpeg", __file__]),
                  patch.object(playback.platform, "platform", return_value="offline"),
                  patch.object(subprocess, "run", side_effect=run),
                  patch.object(subprocess, "check_output", return_value="version")):
                if expected:
                    with self.assertRaises(SystemExit) as failure:
                        playback.main()
                    self.assertEqual(failure.exception.code, expected)
                else:
                    playback.main()
                receipt = json.loads(path.read_text(encoding="utf-8"))
                self.assertEqual(receipt["exit_code"], expected)
                self.assertEqual(receipt["output"], log)
                self.assertEqual(set(receipt["files"]), {"reference.mp4", "hls.m3u8", "hls-00.ts"})
                self.assertEqual((fixtures / "unrelated").read_bytes(), b"untouched")

    def test_successful_generator_exit_cannot_reuse_prior_fixture(self):
        directory = self.root / "target/v2-contracts/adaptive"
        directory.mkdir(parents=True)
        for name in ("hls.m3u8", "hls-00.ts", "reference.mp4"):
            (directory / name).write_bytes(b"old fixture")
        with (patch.object(playback, "ROOT", self.root),
              patch.object(sys, "argv", [playback.__file__, "--ffmpeg", __file__]),
              patch.object(subprocess, "run") as run,
              self.assertRaises(SystemExit)):
            playback.main()
        receipt = json.loads((directory.parent / "adaptive-receipt.json").read_text(encoding="utf-8"))
        self.assertNotEqual(receipt["exit_code"], 0)
        self.assertFalse(any(call.args[0][0] == "cargo" for call in run.call_args_list))


if __name__ == "__main__":
    unittest.main()
