"""Offline M0-6h checks for the synthetic two-track timeline."""
from contextlib import contextmanager
from hashlib import sha256
from importlib.util import module_from_spec, spec_from_file_location
import json
from pathlib import Path
import shutil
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

    def test_missing_media_tools_fail_closed_even_when_imported(self):
        for available in ({}, {"ffmpeg": "/bin/ffmpeg"}, {"ffprobe": "/bin/ffprobe"}):
            with self.subTest(available=sorted(available)):
                with patch.object(shutil, "which", side_effect=available.get):
                    with self.assertRaisesRegex(AssertionError, "decoded fixture requires"):
                        require_media_tools()


def require_media_tools():
    missing = [tool for tool in ("ffprobe", "ffmpeg") if not shutil.which(tool)]
    if missing:
        raise AssertionError(f"the decoded fixture requires {' and '.join(missing)}")


class DecodedTimelineTests(unittest.TestCase):
    def setUp(self):
        require_media_tools()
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
