"""Offline M0-6h checks for the synthetic two-track timeline."""
from array import array
from contextlib import contextmanager
from hashlib import sha256
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

SAMPLE = Path(__file__).resolve().parents[1] / "tests/probes/media/generate.py"
spec = spec_from_file_location("timeline", SAMPLE)
timeline = module_from_spec(spec)
spec.loader.exec_module(timeline)

EXPECTED = b"""1
00:00:00,250 --> 00:00:00,750
TAG-0

2
00:00:01,250 --> 00:00:01,750
TAG-1

3
00:00:03,250 --> 00:00:03,750
TAG-3

4
00:00:04,250 --> 00:00:04,750
TAG-4

5
00:00:05,250 --> 00:00:05,750
TAG-5

"""


class TranscriptTests(unittest.TestCase):
    def test_preserve_silent_gap_and_split_at_marker_change(self):
        result = timeline.transcribe("sample", [(1950, 1001), (3000, 1001), (3050, 1001), (3100, 1002)])
        self.assertEqual(result.track, 1)
        self.assertEqual(result.cues, ((1950, 2000, 1), (3000, 3100, 1), (3100, 3150, 2)))

    def test_ambiguous_source_and_invalid_positions_have_no_transcript(self):
        for markers in ([], [(0, 3000)], [(0, 1000), (50, 2000)], [(-50, 1000)],
                        [(0, 1000), (49, 1000)], [(50, 1000), (0, 1000)]):
            with self.subTest(markers=markers), self.assertRaises(ValueError):
                timeline.transcribe("sample", markers)

    def test_slow_export_is_complete_and_does_not_replace_a_racing_file(self):
        result = timeline.transcribe("sample", [(250, 2000), (3000, 2003)])
        home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        target = home / "result.srt"
        real_open = Path.open

        @contextmanager
        def slow_open(path, mode):
            with real_open(path, mode) as stream:
                def write(data):
                    if not stream.tell():
                        return stream.write(data[:3])
                    if race and not target.exists():
                        with real_open(target, "xb") as winner:
                            winner.write(b"existing work")
                    return stream.write(data[:limit])

                yield SimpleNamespace(write=write)

        race, limit = False, 0
        with patch.object(Path, "open", slow_open), self.assertRaisesRegex(OSError, "stalled"):
            timeline.export_srt(target, result)
        self.assertEqual(list(home.iterdir()), [])
        limit = 3
        with patch.object(Path, "open", slow_open):
            timeline.export_srt(target, result)
        self.assertEqual(target.read_bytes(), b"1\n00:00:00,250 --> 00:00:00,300\nTAG-0\n\n"
                                              b"2\n00:00:03,000 --> 00:00:03,050\nTAG-3\n\n")
        target, race = home / "other.srt", True
        with patch.object(Path, "open", slow_open), self.assertRaises(FileExistsError):
            timeline.export_srt(target, result)
        self.assertEqual(target.read_bytes(), b"existing work")
        self.assertEqual(sorted(p.name for p in home.iterdir()), ["other.srt", "result.srt"])

    def test_missing_media_tools_policy_fails_closed_when_required_and_skips_only_unflagged_import(self):
        for available in ({}, {"ffmpeg": "/bin/ffmpeg"}, {"ffprobe": "/bin/ffprobe"}):
            with self.subTest(available=sorted(available)):
                with patch.object(shutil, "which", side_effect=available.get):
                    for env in ({"IRIS_REQUIRE_MEDIA_TOOLS": "1"}, {"IRIS_REQUIRE_LOCAL_TOOLS": "1"}):
                        with patch.dict(os.environ, env, clear=True):
                            with self.assertRaisesRegex(AssertionError, "decoded fixture requires"):
                                require_media_tools(self)
                    with patch.dict(os.environ, {}, clear=True):
                        with self.assertRaisesRegex(AssertionError, "decoded fixture requires"):
                            require_media_tools(self, strict=True)
                        with self.assertRaisesRegex(unittest.SkipTest, "decoded fixture requires"):
                            require_media_tools(self, strict=False)


def _synthetic_pcm(track: int) -> bytes:
    pts = [*range(0, 2000, 50), *range(3000, 6000, 50)]
    pcm = array("h", [0]) * (len(pts) * 800)
    for index, start in enumerate(pts):
        second, offset = divmod(start, 1000)
        if second in (0, 1, 3, 4, 5) and 250 <= offset < 750:
            pulse = track * 1000 + second
            pcm[index * 800] = pulse
            pcm[index * 800 + 1] = -pulse
    if sys.byteorder != "little":
        pcm.byteswap()
    return pcm.tobytes()


def _synthetic_probe_info() -> dict:
    origin = 1500
    video_pts = [*range(0, 1000, 50), *range(1000, 2000, 100), *range(3000, 4000, 50),
                 *range(4000, 5000, 100), *range(5000, 6000, 50)]
    audio_pts = [*range(0, 2000, 50), *range(3000, 6000, 50)]
    frames = [{"stream_index": 0, "best_effort_timestamp": origin + t} for t in video_pts]
    for stream_index in (1, 2):
        frames.extend(
            {"stream_index": stream_index, "best_effort_timestamp": origin + t, "nb_samples": 800}
            for t in audio_pts
        )
    return {
        "format": {"start_time": "1.500000"},
        "streams": [
            {"codec_type": "video", "time_base": "1/1000"},
            {"codec_type": "audio", "time_base": "1/1000", "sample_rate": "16000",
             "channels": 1, "tags": {"title": "same"}},
            {"codec_type": "audio", "time_base": "1/1000", "sample_rate": "16000",
             "channels": 1, "tags": {"title": "same"}},
            {"codec_type": "subtitle", "time_base": "1/1000"},
        ],
        "frames": frames,
    }


class VerifyPipelineTests(unittest.TestCase):
    """Pure-Python timeline.verify() contract checks that run on every host without ffmpeg."""

    def setUp(self):
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.clip = self.home / "synthetic.mkv"
        self.clip.write_bytes(b"synthetic-matroska-v1")

    def _run_stub(self, *, info=None, tracks=(1, 2), subtitle=EXPECTED, on_probe=None):
        info = _synthetic_probe_info() if info is None else info
        pcms = {1: _synthetic_pcm(tracks[0]), 2: _synthetic_pcm(tracks[1])}
        seen_sources = []

        def fake_run(*args, source=None):
            seen_sources.append(source)
            if args[0] == "ffprobe":
                if on_probe is not None:
                    on_probe()
                return json.dumps(info).encode("ascii")
            mapping = args[args.index("-map") + 1]
            if mapping == "0:s:0":
                return subtitle
            if mapping == "0:1":
                return pcms[1]
            if mapping == "0:2":
                return pcms[2]
            raise AssertionError(f"unexpected map {mapping!r}")

        return fake_run, seen_sources

    def test_verify_accepts_normal_and_swapped_tracks_and_pins_source_bytes(self):
        original = self.clip.read_bytes()
        for order in ((1, 2), (2, 1)):
            with self.subTest(order=order):
                self.clip.write_bytes(original)
                fake_run, seen = self._run_stub(
                    tracks=order,
                    on_probe=lambda: self.clip.write_bytes(b"mutated-mid-verify"),
                )
                with patch.object(timeline, "run", fake_run):
                    result = timeline.verify(self.clip)
                self.assertEqual(tuple(result), order)
                self.assertEqual(seen, [original] * 4)
                for key, item in result.items():
                    self.assertEqual(item.track, key)
                    self.assertEqual(item.revision, sha256(original).hexdigest())
                    self.assertEqual(timeline.srt(item), EXPECTED)

    def test_verify_rejects_bad_timebase_frame_partition_duplicate_track_and_shifted_subtitle(self):
        bad_timebase = _synthetic_probe_info()
        bad_timebase["streams"][2]["time_base"] = "1/90000"
        bad_frames = _synthetic_probe_info()
        audio_frames = [f for f in bad_frames["frames"] if f["stream_index"] == 1]
        audio_frames[0]["nb_samples"], audio_frames[1]["nb_samples"] = 799, 801
        shifted = EXPECTED.replace(b"00:00:00,250 --> 00:00:00,750", b"00:00:00,300 --> 00:00:00,800", 1)

        cases = (
            ("time_base", dict(info=bad_timebase), "units"),
            ("frame_lengths", dict(info=bad_frames), "50 ms audio"),
            ("duplicate_track", dict(tracks=(2, 2)), "duplicate audio track"),
            ("shifted_subtitle", dict(subtitle=shifted), "subtitle"),
        )
        for name, kwargs, pattern in cases:
            with self.subTest(case=name):
                fake_run, _ = self._run_stub(**kwargs)
                with patch.object(timeline, "run", fake_run), self.assertRaisesRegex(ValueError, pattern):
                    timeline.verify(self.clip)


def require_media_tools(case: unittest.TestCase, *, strict: bool | None = None):
    missing = [tool for tool in ("ffprobe", "ffmpeg") if not shutil.which(tool)]
    if not missing:
        return
    message = f"the decoded fixture requires {' and '.join(missing)}"
    if strict is None:
        strict = (
            __name__ == "__main__"
            or os.environ.get("IRIS_REQUIRE_MEDIA_TOOLS") == "1"
            or os.environ.get("IRIS_REQUIRE_LOCAL_TOOLS") == "1"
        )
    if strict:
        case.fail(message)
    case.skipTest(message)


class DecodedTimelineTests(unittest.TestCase):
    def setUp(self):
        require_media_tools(self)
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_same_sample_count_cannot_hide_an_invalid_clock_or_frame_partition(self):
        run = timeline.run

        def alter_metadata(*args, **kwargs):
            data = run(*args, **kwargs)
            if args[0] != "ffprobe":
                return data
            info = json.loads(data)
            if change == "time base":
                info["streams"][2]["time_base"] = "1/90000"
            else:
                frames = [f for f in info["frames"] if f.get("stream_index") == 1]
                frames[0]["nb_samples"], frames[1]["nb_samples"] = 799, 801
            return json.dumps(info)

        for change, message in (("time base", "units"), ("frame lengths", "50 ms audio")):
            with (self.subTest(change=change), patch.object(timeline, "run", alter_metadata),
                  self.assertRaisesRegex(ValueError, message)):
                timeline.verify(timeline.CLIP)

    def test_pinned_input_survives_replacement_and_next_load_rechecks_subtitle(self):
        path = self.home / timeline.CLIP.name
        original = timeline.CLIP.read_bytes()
        path.write_bytes(original)
        run = timeline.run

        def replace_after_probe(*args, **kwargs):
            data = run(*args, **kwargs)
            if args[0] == "ffprobe":
                path.write_bytes(original.replace(b"TAG-3", b"TAG-2"))
            return data

        with patch.object(timeline, "run", replace_after_probe):
            tracks = timeline.verify(path)
        self.assertEqual(tuple(tracks), (1, 2))
        self.assertNotEqual(path.read_bytes(), original)
        with self.assertRaisesRegex(ValueError, "subtitle"):
            timeline.verify(path)
        for key, result in tracks.items():
            self.assertEqual(result.track, key)
            self.assertEqual(result.revision, sha256(original).hexdigest())
            target = self.home / f"{key}.srt"
            timeline.export_srt(target, result)
            self.assertEqual(target.read_bytes(), EXPECTED)

    def test_reordered_or_duplicated_stream_ids_do_not_choose_the_wrong_source(self):
        path = self.home / "remux.mkv"
        for last in (1, 2):
            path.write_bytes(timeline.run(
                "ffmpeg", "-nostdin", "-v", "error", "-copyts", "-i", timeline.CLIP,
                "-map", "0:0", "-map", "0:2", "-map", f"0:{last}", "-map", "0:3",
                "-c", "copy", "-f", "matroska", "-"))
            if last == 1:
                tracks = timeline.verify(path)
                self.assertEqual(tuple(tracks), (2, 1))
                self.assertEqual(timeline.srt(tracks[1]), EXPECTED)
            else:
                with self.assertRaisesRegex(ValueError, "duplicate audio track"):
                    timeline.verify(path)

    def test_reject_shifted_subtitles_even_when_text_and_audio_match(self):
        path = self.home / "offset.mkv"
        path.write_bytes(timeline.run(
            "ffmpeg", "-nostdin", "-v", "error", "-copyts", "-i", timeline.CLIP,
            "-itsoffset", "0.050", "-i", timeline.CLIP, "-map", "0:v", "-map", "0:a", "-map", "1:s",
            "-c", "copy", "-f", "matroska", "-"))
        with self.assertRaisesRegex(ValueError, "subtitle"):
            timeline.verify(path)


if __name__ == "__main__":
    unittest.main()
