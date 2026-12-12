"""Rebuild synthetic preview fixtures in a new directory. See README.md."""

import argparse
from pathlib import Path
import struct
import subprocess


def words(*values):
    return 3, len(values), struct.pack(f"<{len(values)}H", *values)


def longs(*values):
    return 4, len(values), struct.pack(f"<{len(values)}I", *values)


def ratios(*values):
    return 5, len(values), b"".join(struct.pack("<II", v, 1) for v in values)


def text(value):
    return 2, len(value) + 1, value.encode() + b"\0"


def write_tiff(entries):
    # Allocate the IFD table first. Large values, strips and the SubIFD
    # pointer array all use absolute offsets from the TIFF header.
    out = bytearray(b"II*\0\x08\0\0\0")

    def store(data):
        out.extend(b"\0" * (-len(out) % 4))
        offset = len(out)
        out.extend(data)
        return offset

    starts = []
    for tags, _ in entries:
        starts.append(len(out))
        out.extend(bytes(2 + 12 * len(tags) + 4))
    entries[0][0][330] = longs(*starts[1:])
    for pos, (tags, strip) in zip(starts, entries):
        tags[273] = longs(store(strip))
        table = bytearray(struct.pack("<H", len(tags)))
        for tag, (kind, count, data) in sorted(tags.items()):
            table.extend(struct.pack("<HHI", tag, kind, count))
            table.extend(data.ljust(4, b"\0") if len(data) <= 4 else struct.pack("<I", store(data)))
        out[pos:pos + len(table)] = table
    return out


def plane(width, height, channels, depth, photometric, compression, strip):
    return {
        254: longs(int(channels != 1)), 256: longs(width), 257: longs(height),
        258: words(*([depth] * channels)), 259: words(compression), 262: words(photometric),
        273: longs(0), 277: words(channels), 278: longs(height), 279: longs(len(strip)),
        282: ratios(72), 283: ratios(72), 284: words(1), 296: words(2),
    }, strip


def quadrants(width, height, colors):
    for y in range(height):
        for x in range(width):
            yield x, y, colors[2 * (y >= height // 2) + (x >= width // 2)]


def dng():
    matrix = [32405, -15371, -4985, -9693, 18760, 416, 556, -2040, 10572]
    thumbnail = plane(48, 32, 3, 8, 2, 1, bytes([128]) * 48 * 32 * 3)
    thumbnail[0].update({
        271: text("Iris"), 272: text("Bayer Lab"), 274: words(6),
        305: text("Iris synthetic DNG writer"), 330: longs(0),
        50706: (1, 4, bytes([1, 4, 0, 0])), 50707: (1, 4, bytes([1, 1, 0, 0])),
        50708: text("Iris Bayer Lab"),
        50721: (10, 9, b"".join(struct.pack("<ii", n, 10000) for n in matrix)),
        50728: ratios(1, 1, 1), 50778: words(21),
    })
    colors = [(52000, 1200, 1200), (1200, 52000, 1200), (1200, 1200, 52000), (52000, 52000, 1200)]
    strip = b"".join(
        struct.pack("<H", rgb[x % 2 + y % 2]) for x, y, rgb in quadrants(384, 256, colors)
    )
    sensor = plane(384, 256, 1, 16, 32803, 1, strip)
    sensor[0].update({
        33421: words(2, 2), 33422: (1, 4, bytes([0, 1, 1, 2])),
        50710: (1, 3, bytes([0, 1, 2])), 50711: words(1), 50713: words(1, 1),
        50714: words(0), 50717: longs(65535), 50718: ratios(1, 1), 50719: words(0, 0),
        50720: words(384, 256), 50829: longs(0, 0, 256, 384),
    })
    colors = [(4, 10, 240), (240, 240, 8), (240, 10, 4), (10, 240, 4)]
    ppm = b"P6\n192 128\n255\n" + b"".join(bytes(c) for _, _, c in quadrants(192, 128, colors))
    jpeg = subprocess.run(
        ["cjpeg", "-quality", "96", "-sample", "2x2"], input=ppm, capture_output=True, check=True
    ).stdout
    preview = plane(192, 128, 3, 8, 6, 7, jpeg)
    preview[0].update({530: words(2, 2), 531: words(1), 50970: longs(2)})
    return write_tiff([thumbnail, sensor, preview])


def jxl(folder):
    import pillow_jxl  # noqa: F401 -- register the Pillow codec
    from PIL import Image

    colors = [(245, 8, 14, 255), (8, 248, 9, 192), (6, 11, 243, 128), (242, 236, 12, 0)]
    for mode, name in (("RGB", "plain.jxl"), ("RGBA", "alpha.jxl")):
        pixels = b"".join(bytes(c[:len(mode)]) for _, _, c in quadrants(192, 128, colors))
        image = Image.frombytes(mode, (192, 128), pixels)
        image.save(folder / name, format="JXL", lossless=True, use_container=mode == "RGBA",
                   effort=3, num_threads=1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--dng-only", action="store_true")
    args = parser.parse_args()
    args.output.mkdir()
    (args.output / "right.dng").write_bytes(dng())
    if not args.dng_only:
        jxl(args.output)
