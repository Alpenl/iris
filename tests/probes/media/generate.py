"""Rebuild and independently decode the offline M0-6h sample in a temporary directory.

The checked-in file was made with FFmpeg 9.1, libx264 and FLAC. Encoders may
change their output bytes. Never overwrite the reviewed fixture from a test.
"""
from array import array
from decimal import Decimal
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from typing import NamedTuple

CLIP = Path(__file__).with_name("timeline.mkv")


def run(*args, source=None):
    stdin = {"stdin": subprocess.DEVNULL} if source is None else {"input": source}
    return subprocess.check_output(list(map(str, args)), timeout=25, **stdin)


def make_pair(root):
    # Six one-second luma plates. Drop [2, 3) and halve the rate on plates 1 and 4.
    video = root / "image.yuv"
    with video.open("wb") as stream:
        for y in (42, 80, 125, 130, 175, 215):
            stream.write((bytes([y]) * (96 * 64) + b"\x80" * 3072) * 20)
    for track in (1, 2):
        pcm = array("h", [0]) * (16000 * 6)
        for second in (0, 1, 3, 4, 5):
            for pos in range(250, 750, 50):
                index = second * 16000 + 16 * pos
                pcm[index] = track * 1000 + second
                pcm[index + 1] = -pcm[index]
        if sys.byteorder != "little":
            pcm.byteswap()
        (root / f"{track}.pcm").write_bytes(pcm.tobytes())
    subtitles = root / "time.srt"
    subtitles.write_text("".join(
        f"{i}\n00:00:0{n},250 --> 00:00:0{n},750\nTAG-{n}\n\n"
        for i, n in enumerate((0, 1, 3, 4, 5), 1)
    ), encoding="ascii", newline="\n")
    args = ["ffmpeg", "-nostdin", "-v", "error", "-fflags", "+bitexact",
            "-f", "rawvideo", "-video_size", "96x64", "-pixel_format", "yuv420p", "-framerate", "20", "-i", video]
    for track in (1, 2):
        args += ["-f", "s16le", "-ar", "16000", "-ac", "1", "-i", root / f"{track}.pcm"]
    video_filter = "[0:v]select='not(between(n,40,59))*not((between(n,20,39)+between(n,80,99))*mod(n,2))'[v]"
    audio_filter = ";".join(f"[{n}:a]asetnsamples=n=800:p=0,aselect='not(between(n,40,59))'[a{n}]" for n in (1, 2))
    for a, b in [(1, 2), (2, 1)]:
        output = root / f"{a}-{b}.mkv"
        run(*args, "-i", subtitles, "-filter_complex", video_filter + ";" + audio_filter,
            "-map", "[v]", "-map", f"[a{a}]", "-map", f"[a{b}]", "-map", "3:s",
            "-fps_mode", "vfr", "-flags:v", "+bitexact", "-c:v", "libx264", "-threads", "1", "-g", "10",
            "-preset", "ultrafast", "-qp", "0", "-c:a", "flac", "-frame_size:a", "800",
            "-bsf:v", "filter_units=remove_types=6", "-c:s", "srt",
            "-metadata:s:a:0", "title=same", "-metadata:s:a:1", "title=same",
            "-output_ts_offset", "1.500", "-fflags", "+bitexact", output)
        yield output


class Cue(NamedTuple):
    start_ms: int
    end_ms: int
    tag: int


class Transcript(NamedTuple):
    revision: str
    track: int
    cues: tuple[Cue, ...]


def transcribe(revision, markers):
    """Recognize only this fixture's pulses, not speech. Each covers [PTS, PTS + 50 ms)."""
    track = None
    cues = []
    for start, peak in markers:
        identity, tag = divmod(peak, 1000)
        if identity not in (1, 2) or track not in (None, identity):
            raise ValueError("ambiguous audio track")
        track = identity
        if start < 0 or (cues and start < cues[-1].end_ms):
            raise ValueError("invalid marker time")
        end = start + 50
        if cues and start == cues[-1].end_ms and tag == cues[-1].tag:
            start = cues.pop().start_ms
        cues.append(Cue(start, end, tag))
    if track is None:
        raise ValueError("missing audio markers")
    return Transcript(revision, track, tuple(cues))


def srt(transcript):
    def timestamp(ms):
        seconds, millis = divmod(ms, 1000)
        minutes, seconds = divmod(seconds, 60)
        hours, minutes = divmod(minutes, 60)
        return f"{hours:02}:{minutes:02}:{seconds:02},{millis:03}"

    return "".join(
        f"{index}\n{timestamp(start)} --> {timestamp(end)}\nTAG-{tag}\n\n"
        for index, (start, end, tag) in enumerate(transcript.cues, 1)
    ).encode("ascii")


def export_srt(destination, transcript):
    # Keep a partial export private. Linking the complete file also refuses
    # an existing destination created while the writer was stalled.
    with tempfile.TemporaryDirectory(dir=destination.parent) as home:
        staged = Path(home) / "captions.srt"
        with staged.open("xb") as stream:
            remaining = memoryview(srt(transcript))
            while remaining:
                written = stream.write(remaining)
                if written is None or not 0 < written <= len(remaining):
                    raise OSError("stalled subtitle export")
                remaining = remaining[written:]
        destination.hardlink_to(staged)


def verify(path):
    # Metadata, both audio decodes and the subtitle must describe one input
    # even if the file at this path is replaced between subprocesses.
    source = path.read_bytes()
    revision = sha256(source).hexdigest()
    media = ["-protocol_whitelist", "pipe", "-f", "matroska", "-i", "pipe:0"]
    info = json.loads(run("ffprobe", "-v", "error", "-of", "json", "-show_frames", "-show_entries",
                          "format=start_time:stream=time_base,codec_type,sample_rate,channels:stream_tags=title:"
                          "frame=best_effort_timestamp,stream_index,nb_samples", *media, source=source))
    origin_ms = Decimal(info["format"]["start_time"]) * 1000
    if origin_ms != 1500 or any(s["time_base"] != "1/1000" for s in info["streams"]):
        raise ValueError("wrong time origin or units")
    if [s["codec_type"] for s in info["streams"]] != ["video", "audio", "audio", "subtitle"]:
        raise ValueError("expected video, two audio streams and one subtitle")
    for audio in info["streams"][1:3]:
        if (audio.get("tags", {}).get("title"), audio["sample_rate"], audio["channels"]) != ("same", "16000", 1):
            raise ValueError("expected identically labelled mono 16 kHz audio")

    def timestamps(index):
        frames = [f for f in info["frames"] if f.get("stream_index") == index]
        if index != 0 and any(f.get("nb_samples") != 800 for f in frames):
            raise ValueError("expected 50 ms audio frames")
        return [int(f["best_effort_timestamp"]) - int(origin_ms) for f in frames]

    video = [*range(0, 1000, 50), *range(1000, 2000, 100), *range(3000, 4000, 50),
             *range(4000, 5000, 100), *range(5000, 6000, 50)]
    if timestamps(0) != video:
        raise ValueError("video schedule differs from the expected 80 frames")
    pts = [*range(0, 2000, 50), *range(3000, 6000, 50)]
    decoder = ["ffmpeg", "-nostdin", "-v", "error", "-xerror", *media]
    embedded = run(*decoder, "-map", "0:s:0", "-c:s", "copy", "-f", "srt", "-", source=source)
    expected = tuple((start, start + 500, start // 1000) for start in (250, 1250, 3250, 4250, 5250))
    tracks = {}
    for index in (1, 2):
        times = timestamps(index)
        raw = run(*decoder, "-map", f"0:{index}", "-f", "s16le", "-", source=source)
        if times != pts or len(raw) != 160000:
            raise ValueError("audio must have the same gap as video")
        samples = array("h", raw)
        if sys.byteorder != "little":
            samples.byteswap()
        markers = []
        for i, start in enumerate(times):
            frame = samples[i * 800:(i + 1) * 800]
            if frame[0] != -frame[1] or any(frame[2:]):
                raise ValueError("unexpected audio pulse")
            if frame[0]:
                markers.append((start, frame[0]))
        result = transcribe(revision, markers)
        if result.track in tracks:
            raise ValueError("duplicate audio track")
        if result.cues != expected:
            raise ValueError("decoded audio markers differ from the expected schedule")
        if srt(result) != embedded.replace(b"\r\n", b"\n"):
            raise ValueError("embedded subtitle differs from the decoded audio")
        tracks[result.track] = result
    return tracks


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="iris-timeline-") as temp:
        original, swapped = make_pair(Path(temp))
        for path, order in [(CLIP, (1, 2)), (original, (1, 2)), (swapped, (2, 1))]:
            tracks = verify(path)
            if tuple(tracks) != order:
                raise SystemExit("decoded audio markers did not follow their source")
            output = Path(temp) / f"{path.stem}.srt"
            export_srt(output, tracks[1])
            if output.read_bytes() != (Path(temp) / "time.srt").read_bytes():
                raise SystemExit("exported subtitles differ from the original schedule")
            print(path.name, tracks[1].revision)
        print("Verified both track orders, the 1.5 s origin, VFR, the 1 s gap and subtitle exports")
