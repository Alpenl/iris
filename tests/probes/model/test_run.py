"""Local synthetic checks only. No model downloads or claims about trained models."""
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import run


def fixture(path, count=4):
    # Two known neighbours and, optionally, orthogonal padding rows. Row
    # boundaries do not align with the 1 MiB worker slices.
    with path.open("wb") as sink:
        sink.write(f"{count} 32\n".encode())
        for i, (a, b) in enumerate(((1, 0), (4, 3), (0, 1), (3, 4))):
            sink.write(f"词{i} ".encode() + struct.pack("<ff", a, b) + bytes(120) + b"\n")
        rest = struct.pack("<32f", 0, 0, *([1] * 30))
        for i in range(4, count):
            sink.write(f"row{i} ".encode() + rest + b"\n")


def options(path):
    with path.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    return run.parser().parse_args([
        "--model", str(path), "--bytes", str(path.stat().st_size), "--sha256", digest,
        "--license", "CC0-1.0", "--accept-license", "CC0-1.0", "--device", "cpu",
        "--disk-mib", "64", "--memory-mib", "48", "--rows", "0", "2",
    ])


class LocalProbe(unittest.TestCase):
    def setUp(self):
        home = self.enterContext(tempfile.TemporaryDirectory())
        self.path = Path(home).resolve() / "synthetic.bin"
        fixture(self.path)

    def test_refuse_before_worker_or_playback(self):
        for key, value in [
            ("device", "gpu"), ("sha256", "0" * 64), ("bytes", 1), ("accept_license", "other"),
            ("memory_mib", 15), ("disk_mib", 1), ("rows", [0, 0]), ("rows", [-1, 1]),
        ]:
            opts = options(self.path)
            opts.playback = True
            setattr(opts, key, value)
            with self.subTest(key=key), patch.object(run, "engine") as start:
                with self.assertRaises(ValueError):
                    run.run(opts)
                start.assert_not_called()
        with patch.object(run.isolation, "supported", return_value=False):
            with self.assertRaisesRegex(ValueError, "isolation"):
                run.run(options(self.path))

    def test_malformed_vectors_fail_even_with_matching_length_and_digest(self):
        data = self.path.read_bytes()
        for bad in [data[:-1], data + b"x", data.replace(b"4 32", b"3 32", 1),
                    data.replace(struct.pack("<f", 1), struct.pack("<f", float("nan")), 1),
                    data.replace(struct.pack("<f", 1), bytes(4), 1)]:
            self.path.write_bytes(bad)
            with self.assertRaises(ValueError):
                run.run(options(self.path))

    def test_two_pass_inference_preserves_cross_block_rows_and_private_terms(self):
        fixture(self.path, 16384)
        opts = options(self.path)
        result = run.run(opts)
        self.assertEqual(result["peak_model_and_clip_file_bytes"], opts.bytes)
        self.assertIsNone(result["gpu_memory_bytes"])
        self.assertTrue(result["model_unloaded"])
        self.assertNotIn("词", json.dumps(result, ensure_ascii=False))
        self.assertNotIn(str(self.path), json.dumps(result))
        jobs = [j for b in result["batches"] for j in b["jobs"]]
        self.assertEqual([j["neighbour"] for j in jobs], [1, 3])
        for job in jobs:
            self.assertAlmostEqual(job["cosine"], 0.8)
        self.assertEqual(options(self.path).sha256, opts.sha256)

    def test_one_slot_waits_until_reap_and_revocation_stops_the_queued_job(self):
        opts = options(self.path)
        opts.memory_mib = 16
        result = run.run(opts)
        self.assertEqual(result["worker_slots"], 1)
        self.assertEqual([b["workers_reaped"] for b in result["batches"]], [1, 1])
        opts.action = "revoke"
        result = run.run(opts)
        self.assertEqual(len(result["batches"]), 1)
        job, = result["batches"][0]["jobs"]
        self.assertEqual(job["stopped"], "revoke")
        self.assertNotIn("neighbour", job)
        self.assertTrue(result["model_unloaded"])

    def test_killing_one_invocation_discards_its_reply_and_keeps_the_other(self):
        opts = options(self.path)
        opts.action = "cancel-first"
        result = run.run(opts)
        first, other = [j for batch in result["batches"] for j in batch["jobs"]]
        self.assertEqual(first["stopped"], "cancel-first")
        self.assertNotIn("neighbour", first)
        self.assertEqual(other["neighbour"], 3)
        self.assertEqual(sum(b["workers_reaped"] for b in result["batches"]), 2)
        self.assertEqual(options(self.path).sha256, opts.sha256)


if __name__ == "__main__":
    unittest.main()
