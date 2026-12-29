"""Rebuild and independently decode the offline M0-6h sample in a temporary directory.

The checked-in file was made with FFmpeg 9.1, libx264 and FLAC. Encoders may
change their output bytes. Never overwrite the reviewed fixture from a test.
"""
from array import array
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

CLIP = Path(__file__).with_name("timeline.mkv")


def run(*args):
    return subprocess.check_output(list(map(str, args)), stdin=subprocess.DEVNULL, timeout=25)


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


def verify(path):
    info = json.loads(run("ffprobe", "-v", "error", "-of", "json", "-show_entries",
                          "format=start_time:stream=time_base,codec_type:stream_tags=title:"
                          "frame=best_effort_timestamp,stream_index,nb_samples", "-show_frames", path))
    if float(info["format"]["start_time"]) != 1.5 or any(s["time_base"] != "1/1000" for s in info["streams"]):
        raise ValueError("wrong time origin or units")
    audio = [s["tags"]["title"] for s in info["streams"] if s["codec_type"] == "audio"]
    if audio != ["same", "same"]:
        raise ValueError("labels must be ambiguous")

    def timestamps(index):
        return [int(f["best_effort_timestamp"]) - 1500 for f in info["frames"] if f.get("stream_index") == index]

    video = [*range(0, 1000, 50), *range(1000, 2000, 100), *range(3000, 4000, 50),
             *range(4000, 5000, 100), *range(5000, 6000, 50)]
    if timestamps(0) != video:
        raise ValueError("video schedule differs from the expected 80 frames")
    pts = [*range(0, 2000, 50), *range(3000, 6000, 50)]
    markers = []
    for track in (1, 2):
        raw = run("ffmpeg", "-nostdin", "-v", "error", "-i", path, "-map", f"0:{track}", "-f", "s16le", "-")
        if timestamps(track) != pts or len(raw) != 160000:
            raise ValueError("audio must have the same gap as video")
        samples = array("h", raw)
        if sys.byteorder != "little":
            samples.byteswap()
        markers.append([(t, samples[i * 800]) for i, t in enumerate(pts) if samples[i * 800]])
    return markers


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="iris-timeline-") as temp:
        original, swapped = make_pair(Path(temp))
        expected = [[(t, base + t // 1000) for start in (250, 1250, 3250, 4250, 5250)
                     for t in range(start, start + 500, 50)] for base in (1000, 2000)]
        if verify(CLIP) != expected or verify(original) != expected or verify(swapped) != expected[::-1]:
            raise SystemExit("decoded audio markers did not follow their source")
        print("Verified both track orders, the 1.5 s origin, VFR and the 1 s gap")
        print("checked in", sha256(CLIP.read_bytes()).hexdigest())
        print("recreated ", sha256(original.read_bytes()).hexdigest())
