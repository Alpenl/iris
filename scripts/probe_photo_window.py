"""Verify composited still-image gestures and native controls on macOS 14.4+."""
import argparse
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import zlib

if __package__:
    from .probe_native_window import environment
else:
    from probe_native_window import environment


# The sampler reads the vertical quarter points of the *window*. This oracle
# is fixed independently of the Rust viewport, including the optional input bar.
SAMPLES = (
    ("single", "RMB"),
    ("batch", "CMB"),
    ("width", "RGB"),
    ("drag", "GYC"),
    ("zoom", "BYY"),
    ("actual", "MMM"),
    ("bottom", "GCY"),
    ("second", "MRB"),
    ("stale", "MRB"),
    ("back", "GCY"),
    ("reset", "RGY"),
)
RGB = {"R": (255, 0, 0), "G": (0, 255, 0), "B": (0, 0, 255),
       "Y": (255, 255, 0), "M": (255, 0, 255), "C": (0, 255, 255)}


def _chunk(tag, contents):
    return (struct.pack(">I", len(contents)) + tag + contents
            + struct.pack(">I", zlib.crc32(tag + contents)))


def make_strip(path: Path, inverse: bool) -> None:
    # Horizontal bands stay flat across each 8x8 sample. Swapping every
    # channel makes stale frames obvious even when the photos have equal size.
    bands = ((86, "R"), (183, "G"), (232, "B"), (311, "Y"), (470, "C"),
             (745, "R"), (1560, "M"), (2140, "B"), (2235, "G"),
             (2310, "C"), (2400, "Y"))
    encoder = zlib.compressobj()
    data = bytearray()
    y = 0
    for stop, name in bands:
        color = bytes((255 - c if inverse else c) for c in RGB[name])
        row = b"\x00" + color * 480
        for _ in range(stop - y):
            data.extend(encoder.compress(row))
        y = stop
    data.extend(encoder.flush())
    with path.open("xb") as file:
        file.write(b"\x89PNG\r\n\x1a\n")
        file.write(_chunk(b"IHDR", struct.pack(">2I5B", 480, 2400, 8, 2, 0, 0, 0)))
        file.write(_chunk(b"IDAT", data))
        file.write(_chunk(b"IEND", b""))


def validate(returncode: int, output: str, diagnostics: str, root: Path) -> None:
    if returncode or any(marker in stream for stream in (output, diagnostics)
                         for marker in ("iris-probe failed:", "iris-next-dev:")):
        raise RuntimeError(f"photo probe failed (exit {returncode})")
    if any(root.glob("iris-next-dev-*")):
        raise RuntimeError("unreleased temporary profile")
    rows = [line.removeprefix("iris-probe: ") for line in output.splitlines()
            if line.startswith("iris-probe: ")]
    if len(rows) != len(SAMPLES) + 1 or rows[-1] != "shutdown finished":
        raise RuntimeError("missing or duplicated photo samples or shutdown")
    for row, (name, colors) in zip(rows[:-1], SAMPLES, strict=True):
        if not re.fullmatch(rf"photo {name}(?: [0-9]{{1,3}}){{9}}", row):
            raise RuntimeError(f"missing or out-of-order {name} window sample")
        observed = tuple(map(int, row.split()[2:]))
        expected = tuple(c for band in colors for c in RGB[band])
        if any(value > 255 or abs(value - target) > 75
               for value, target in zip(observed, expected, strict=True)):
            raise RuntimeError(f"wrong {name} pixels, expected {colors} from top to bottom")


def run(binary: Path) -> None:
    if sys.platform != "darwin":
        raise RuntimeError("this probe requires macOS 14.4+ and a visible desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-photo-") as temp:
        root = Path(temp).resolve()
        first = root / "photo-a.png"
        make_strip(first, False)
        make_strip(root / "photo-b.png", True)
        env = environment("macos", root, os.environ)
        env["IRIS_PROBE_OUTPUT"] = "photo"
        result = subprocess.run([binary, "--probe-video", first], cwd=root, env=env,
                                capture_output=True, text=True, encoding="utf-8",
                                errors="replace", timeout=30)
        for line in (result.stdout + "\n" + result.stderr).splitlines():
            if line.startswith(("iris-probe:", "iris-probe failed:", "iris-next-dev:")):
                print(line, flush=True)
        validate(result.returncode, result.stdout, result.stderr, root)
        print("Verified composited photo samples, GPUI input, native AX controls and cleanup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris built with --features iris/devtools")
    try:
        run(parser.parse_args().bin)
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
