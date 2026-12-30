"""Generate isolated H.264/AAC test patterns with no external inputs.

Set IRIS_MEDIA_TEST_SAMPLES to this new directory before the ignored
controlled_stream Rust integration tests. The ordinary Windows source
probe creates its own temporary samples. Requires ffmpeg with libx264.
"""
import argparse
from pathlib import Path
import subprocess


def generate(folder):
    folder.mkdir(mode=0o700)
    ffmpeg = ["ffmpeg", "-nostdin", "-n", "-v", "error"]
    video = ["-f", "lavfi", "-i", "testsrc2=s=160x96:r=12:d=16"]
    audio = ["-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono:d=16"]
    h264 = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-threads", "1", "-g", "24", "-sc_threshold", "0"]
    for args in (
        [*video, *audio, *h264, "-c:a", "aac", "-f", "hls", "-hls_list_size", "0",
         "-hls_time", "2", "-hls_segment_filename", "clip-%d.ts", "play.m3u8"],
        [*video, *h264, "-t", "12", "-an", "bare.mp4"],
        [*audio, "-c:a", "aac", "-t", "12", "-vn", "voice.m4a"],
    ):
        subprocess.run([*ffmpeg, *args], cwd=folder, stdin=subprocess.DEVNULL, check=True, timeout=30)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    generate(parser.parse_args().directory)
