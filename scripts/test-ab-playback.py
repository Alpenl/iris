#!/usr/bin/env python3
"""Measure headless libmpv A-B boundary events and restart the Store reader."""
import argparse
import json
import math
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]

from media_receipts import build_media_test, measurement, record_receipt
from legacy_snapshot import require_frozen_checkout
from run_evidence import DIGEST, evidence_path, file_sha256
from rust_tests import LIBTEST_FORMAT, configure_mpv_env

TEST = "ab_marker::personal_marker_survives_store_reopen"
MARKER = {"id": "ab-start", "position_ms": "1375", "label": "Loop A", "color": None}
START, END = 1.375, 3.125
GENERATE = [
    "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i",
    "testsrc2=size=160x90:rate=25:duration=6", "-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono:d=6",
    "-c:v", "libx264", "-threads", "1", "-g", "100", "-sc_threshold", "0", "-pix_fmt", "yuv420p",
    "-c:a", "aac", "-ar", "48000", "-map_metadata", "-1", "reference.mp4",
]


def generate(directory, ffmpeg, ffprobe):
    subprocess.run([str(ffmpeg), *GENERATE], cwd=directory, timeout=30, check=True)
    data = json.loads(subprocess.check_output([
        str(ffprobe), "-v", "error", "-show_entries",
        "stream=codec_type,codec_name,sample_rate,r_frame_rate:frame=media_type,key_frame,best_effort_timestamp_time",
        "-of", "json", "reference.mp4",
    ], cwd=directory, timeout=30))
    video, audio = data["streams"]
    frames = [row for row in data["frames"] if row["media_type"] == "video"]
    if (video["codec_name"] != "h264" or video["r_frame_rate"] != "25/1" or audio["codec_name"] != "aac"
            or any(float(row["best_effort_timestamp_time"]) != i / 25 for i, row in enumerate(frames))):
        raise ValueError("unexpected video or audio timeline")
    return {"frame_count": len(frames), "fps": 25, "sample_rate": int(audio["sample_rate"]),
            "keyframes": [i for i, row in enumerate(frames) if row["key_frame"]]}


def verify_ab(raw, run_seconds):
    fixture = raw["fixture"]
    if (fixture["timeline"] != {"frame_count": 150, "fps": 25, "sample_rate": 48000, "keyframes": [0, 100]}
            or fixture["ffmpeg_command"] != GENERATE
            or not all(DIGEST.fullmatch(fixture[key]) for key in ("sha256", "ffmpeg_sha256", "ffprobe_sha256"))):
        raise ValueError("expected sparse 4-second GOP and 48 kHz audio")
    processes = []
    for phase in ("writer", "reader"):
        row = raw[phase]
        result = json.loads(measurement(row["output"], TEST, "IRIS_AB_PROBE="))
        if (result["phase"] != phase or type(result["pid"]) is not int or result["pid"] <= 0
                or result["marker"] != MARKER or (result["start"], result["end"], result["poll_ms"]) != (START, END, 5)
                or row["source_sha256"] != fixture["sha256"] or not DIGEST.fullmatch(row["store_sha256"])):
            raise ValueError("unexpected phase, marker, A-B properties or source mutation")
        processes.append(result)
    writer, reader = processes
    if (reader["pid"] == writer["pid"] or reader["samples"] != []
            or raw["writer"]["store_sha256"] != raw["reader"]["store_sha256"]):
        raise ValueError("expected an independent reader and identical persisted annotations")

    # These bracket the observed time-pos discontinuity, not the exact audio cut.
    samples = writer["samples"]
    if not isinstance(samples, list) or not 2 <= len(samples) <= 2048:
        raise ValueError("missing or excessive position events")
    loops = []
    tolerance = 4 / 25
    earliest = END - tolerance
    last_us, last_pos, advances, max_gap = 0, 0.0, 0, 0
    for index, (timestamp, pos) in enumerate(samples):
        if (type(timestamp) is not int or not last_us <= timestamp <= min(15, run_seconds) * 1_000_000
                or type(pos) not in (float, int) or not math.isfinite(pos) or not 0 <= pos <= 6):
            raise ValueError("invalid or unordered position event")
        gap = (timestamp - last_us) / 1000
        if index:
            max_gap = max(max_gap, gap)
        if last_pos - pos > (END - START) / 2:
            # Reject jumps to zero or a nearby keyframe. Four frames is a sanity
            # bound for associating the jump with A-B, not a precision guarantee.
            if (advances < 3 or timestamp / 1_000_000 < earliest
                    or max(abs(last_pos - END), abs(pos - START)) > tolerance):
                raise ValueError("backward jump does not bracket the requested A-B region")
            earliest = timestamp / 1_000_000 + (END - START) - 2 * tolerance
            loops.append({"start_error_ms": round((pos - START) * 1000),
                          "end_error_ms": round((last_pos - END) * 1000), "event_gap_ms": round(gap)})
            advances = 0
        elif pos > last_pos:
            advances += 1
        last_us, last_pos = timestamp, pos
    if len(loops) != 3 or advances:
        raise ValueError("expected three complete real-time A-B loops")
    return {"loops": loops, "frame_ms": 40, "poll_ms": 5, "max_event_gap_ms": round(max_gap),
            "start_ms": 1375, "end_ms": 3125, "reopened_marker": MARKER,
            "store_sha256": raw["reader"]["store_sha256"], "unchanged_source_sha256": fixture["sha256"]}


def run(ffmpeg, ffprobe, directory, raw, evidence):
    env = configure_mpv_env(os.environ.copy())
    ffmpeg, ffprobe = ffmpeg.resolve(strict=True), ffprobe.resolve(strict=True)
    fixture = {"ffmpeg_command": GENERATE, "ffmpeg_sha256": evidence.watch(ffmpeg),
               "ffprobe_sha256": evidence.watch(ffprobe)}
    with tempfile.TemporaryDirectory(dir=directory) as work:
        source = Path(work) / "reference.mp4"
        fixture.update(timeline=generate(work, ffmpeg, ffprobe), sha256=file_sha256(source))
        executable = build_media_test(ROOT, env)
        raw.update(fixture=fixture, test_executable_sha256=evidence.watch(executable),
                   platform=platform.platform(), machine=platform.machine())
        for phase in ("writer", "reader"):
            completed = subprocess.run(
                [str(executable), TEST, "--exact", "--nocapture", "--test-threads=1", *LIBTEST_FORMAT],
                cwd=work, env=dict(env, IRIS_AB_PROBE_PHASE=phase), stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT, encoding="utf-8", errors="replace", timeout=30,
            )
            raw[phase] = {"output": completed.stdout}
            completed.check_returncode()
            disk = Path(work) / "store/annotations.json"
            records = json.loads(disk.read_bytes())
            if len(records) != 1 or next(iter(records.values()))["markers"] != {MARKER["id"]: MARKER}:
                raise ValueError("unexpected persisted marker")
            raw[phase].update(source_sha256=file_sha256(source), store_sha256=file_sha256(disk))
        raw["measurements"] = verify_ab(raw, time.monotonic() - evidence.started)
        saved = directory / "reference.mp4"
        source.replace(saved)
        if evidence.watch(saved) != fixture["sha256"]:
            raise ValueError("fixture changed before publication")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ffmpeg", type=Path, required=True)
    parser.add_argument("--ffprobe", type=Path, required=True)
    args = parser.parse_args()
    try:
        require_frozen_checkout(
            ROOT,
            "test-ab-playback.py",
            required=("crates/iris-app/tests/player_scoped_plugin.rs",),
            replacement="cargo test --locked -p iris-media --lib -- worker::transport::ab_loop",
        )
    except ValueError as error:
        parser.error(str(error))
    path = ROOT / "target/v2-contracts/ab-receipt.json"
    directory = path.parent / "ab-loop"
    if {args.ffmpeg.resolve(), args.ffprobe.resolve()} & {
            path.resolve(), evidence_path(path).resolve(), (directory / "reference.mp4").resolve()}:
        parser.error("media tools must be separate from the generated fixture and results")
    with record_receipt(ROOT, path, "ab-receipt") as (raw, evidence):
        directory.mkdir(exist_ok=True)
        run(args.ffmpeg, args.ffprobe, directory, raw, evidence)
    print("Headless libmpv time-pos observations. Audio sample boundaries are unmeasured.")
    print(json.dumps(raw["measurements"], indent=2))


if __name__ == "__main__":
    main()
