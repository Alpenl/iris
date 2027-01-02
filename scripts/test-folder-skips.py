#!/usr/bin/env python3
"""Exercise real GPUI keybindings and mpv transitions in a disposable playback profile."""

import argparse
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import time

from run_evidence import file_sha256, record_run

ROOT = Path(__file__).resolve().parents[1]
UI = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
check, key, wait, interaction = (UI[k] for k in ("check", "key", "wait", "interaction"))
DURATION, INTRO, OUTRO = 18, 6, 7


def verify_observations(observed):
    cutoff = DURATION - OUTRO
    ranges = {
        "intro": (INTRO - 0.1, INTRO + 1),
        "before_outro": (cutoff - 1, cutoff + 1),
        "after_outro": (DURATION - 0.25, DURATION + 0.25),
        "rewind": (0.4, INTRO - 1),
        "manual_outro": (cutoff + 0.4, DURATION - 1),
        "nested_folder": (0.6, INTRO - 1),
        "privacy": (0.6, INTRO - 1),
    }
    if (observed.keys() != ranges.keys()
            or not all(type(observed[k]) in (float, int) and low <= observed[k] < high
                       for k, (low, high) in ranges.items())):
        raise ValueError("invalid folder playback observations")


def play(session, folder: Path, files: list[Path]) -> dict:
    profile = session.private_dir / "folder-skips.json"
    rule = {"version": 1, "folders": {
        str(folder): {"intro_seconds": INTRO, "outro_seconds": OUTRO}
    }}
    profile.write_text(json.dumps(rule), encoding="utf-8")
    observed = {}

    def pos():
        value = session.get_prop("time-pos")
        return float(value) if value is not None else -1.0

    def open_intro(path):
        start = time.monotonic()
        session.open_and_wait(path)
        value = wait(pos, lambda p: p >= INTRO - 0.1, "opening seek", timeout=4)
        check(value < INTRO + 1 and time.monotonic() - start < INTRO, "intro was played through")
        check(session.get_prop("pause") == "no", "video did not start playing")
        return value

    observed["intro"] = open_intro(files[0])
    # Check the transition, not merely the eventual EOF (ordinary playback would
    # also reach it). Default pause-at-EOF must remain in force.
    last = observed["intro"]
    start = time.monotonic()
    while time.monotonic() - start < DURATION - INTRO - 2:
        value = pos()
        if value > DURATION - 0.25:
            break
        check(0 <= value < DURATION - OUTRO + 1, f"played into the outro at {value}")
        last = value
        time.sleep(0.02)
    else:
        raise AssertionError("outro did not finish early")
    check(DURATION - OUTRO - 1 <= last <= DURATION - OUTRO + 1, f"early cut at {last}")
    observed.update(before_outro=last, after_outro=value)
    wait(lambda: session.get_prop("eof-reached"), lambda v: v == "yes", "backend EOF")
    wait(lambda: session.get_prop("pause"), lambda v: v == "yes", "pause at EOF")
    check(Path(session.get_prop("path")).resolve() == files[0], "unexpected auto-advance")

    open_intro(files[1])
    key(session, "left")
    back = wait(pos, lambda p: 0 <= p < INTRO - 1, "rewind into intro")
    observed["rewind"] = wait(pos, lambda p: p > back + 0.4, "play rewound intro")
    check(observed["rewind"] < INTRO - 1, "intro skipped a second time")

    # The default arrow step is five seconds. Two deliberate seeks cross the
    # outro threshold and must leave the caller in control of playback.
    key(session, "right")
    wait(pos, lambda p: INTRO <= p < DURATION - OUTRO, "first forward seek")
    key(session, "right")
    into = wait(pos, lambda p: p >= DURATION - OUTRO, "manual seek into outro")
    observed["manual_outro"] = wait(pos, lambda p: p > into + 0.4, "play inside outro")
    check(observed["manual_outro"] < DURATION - 1, "manual seek triggered automatic EOF")

    for path, probe in zip(files[2:], ("nested_folder", "privacy"), strict=True):
        if probe == "privacy":
            key(session, f"{UI['MOD']}-shift-n")
            wait(lambda: interaction(session), lambda v: v["privacy"], "private playback")
        session.open_and_wait(path)
        value = wait(pos, lambda p: p > 0.6, "unskipped opening frames")
        check(value < INTRO - 1, f"rule applied in {probe}")
        observed[probe] = value
    check(json.loads(profile.read_bytes()) == rule, "playback modified preferences")
    verify_observations(observed)
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="debug build or release built with iris/devtools")
    parser.add_argument("--release", action="store_true", help="record a release devtools build")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-folder-skips.py")
    except ValueError as error:
        parser.error(str(error))
    for name in list(os.environ):
        if name.startswith("IRIS_"):
            os.environ.pop(name)
    result = ROOT / "target/v2-contracts/folder-skips.json"
    binary = args.bin.resolve()
    with (tempfile.TemporaryDirectory(prefix="iris-folder-playback-") as tmp,
          record_run(ROOT, {"folder-skips": result}, "release" if args.release else "debug") as run):
        executable = run.watch(binary)
        ffmpeg = Path(shutil.which(args.ffmpeg) or args.ffmpeg).resolve()
        ffmpeg_sha = run.watch(ffmpeg)
        folder = Path(tmp).resolve() / "series 甲"
        (folder / "extras").mkdir(parents=True)
        files = [folder / n for n in ("episode 1.mp4", "episode 2.mp4", "extras/bonus.mp4", "private.mp4")]
        subprocess.run([ffmpeg, "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                        f"testsrc2=duration={DURATION}:size=320x180:rate=15", "-an",
                        "-c:v", "libx264", "-g", "15", "-threads", "2", "-crf", "27",
                        "-pix_fmt", "yuv420p", "-movflags", "+faststart", files[0]], check=True)
        digest = run.watch(files[0])
        for path in files[1:]:
            shutil.copyfile(files[0], path)
        with UI["IrisHarnessSession"](binary, timeout=15) as session:
            observed = play(session, folder, files)
            UI["close_last_window"](session, "folder-skips")
        check({f for f in folder.rglob("*") if f.is_file()} == set(files)
              and all(file_sha256(f) == digest for f in files), "media directory changed")
        fixtures = {"episode.mp4": digest, "ffmpeg": ffmpeg_sha}
        data = {"observations_seconds": observed, "fixtures": fixtures, "executable_sha256": executable,
                "checks": ["intro", "natural-eof", "rewind", "manual-outro", "nested-folder",
                           "privacy", "media-unchanged"]}
        run.passed("folder-skips", data, executable, fixtures)
    print(json.dumps(observed, indent=2))


if __name__ == "__main__":
    main()
