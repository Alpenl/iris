"""Pure-Python synthetic PNG writer, PNG/BMP snapshot decoder, and pixel diff helpers.

Extracted from ``scripts/plugin-ui-harness.py`` and re-exported there for backwards
compatibility with existing harnesses and tests.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import struct
import zlib

_PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


@dataclass(frozen=True)
class ImageBuffer:
    width: int
    height: int
    rgb: bytes

    def __post_init__(self) -> None:
        expected = self.width * self.height * 3
        if self.width <= 0 or self.height <= 0 or len(self.rgb) != expected:
            raise ValueError(
                f"invalid ImageBuffer {self.width}x{self.height} with {len(self.rgb)} bytes"
            )


def _png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type)
    crc = zlib.crc32(data, crc) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)


def encode_rgb_png(width: int, height: int, rgb: bytes) -> bytes:
    """Encode an 8-bit RGB pixel buffer into a valid PNG byte stream."""
    if width <= 0 or height <= 0 or len(rgb) != width * height * 3:
        raise ValueError(f"invalid RGB buffer dimensions {width}x{height}")
    stride = width * 3
    rows = bytearray()
    for y in range(height):
        rows.append(0)  # Filter type 0 (None)
        start = y * stride
        rows.extend(rgb[start : start + stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(bytes(rows), level=6)
    return (
        _PNG_SIGNATURE
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", idat)
        + _png_chunk(b"IEND", b"")
    )


def write_synthetic_test_png(path: Path, width: int = 640, height: int = 360) -> Path:
    """Generate a deterministic local 4-bar test card PNG so playback chrome activates."""
    palette = (
        (36, 40, 48),
        (56, 118, 184),
        (214, 148, 52),
        (52, 168, 124),
    )
    row = bytearray(width * 3)
    for x in range(width):
        color = palette[min(len(palette) - 1, (x * len(palette)) // width)]
        offset = x * 3
        row[offset] = color[0]
        row[offset + 1] = color[1]
        row[offset + 2] = color[2]
    rgb = bytes(row) * height
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(encode_rgb_png(width, height, rgb))
    return path


def _paeth_predictor(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def decode_png(data: bytes) -> ImageBuffer:
    """Decode an uncompressed/filtered 8-bit non-interlaced PNG (Gray/RGB/GA/RGBA) to RGB."""
    if not data.startswith(_PNG_SIGNATURE):
        raise ValueError("data is not a valid PNG (missing signature)")
    pos = len(_PNG_SIGNATURE)
    width = height = bit_depth = color_type = compression = filter_method = interlace = -1
    idat_parts: list[bytes] = []
    saw_ihdr = False
    while pos + 8 <= len(data):
        length, chunk_type = struct.unpack(">I4s", data[pos : pos + 8])
        pos += 8
        if pos + length + 4 > len(data):
            raise ValueError(f"truncated PNG chunk {chunk_type!r}")
        payload = data[pos : pos + length]
        pos += length + 4  # skip CRC
        if chunk_type == b"IHDR":
            if length != 13:
                raise ValueError(f"invalid IHDR length {length}")
            width, height, bit_depth, color_type, compression, filter_method, interlace = (
                struct.unpack(">IIBBBBB", payload)
            )
            saw_ihdr = True
        elif chunk_type == b"IDAT":
            idat_parts.append(payload)
        elif chunk_type == b"IEND":
            break
    if not saw_ihdr or width <= 0 or height <= 0:
        raise ValueError("PNG missing valid IHDR chunk")
    if bit_depth != 8 or compression != 0 or filter_method != 0 or interlace != 0:
        raise ValueError(
            f"unsupported PNG mode: bit_depth={bit_depth}, color_type={color_type}, interlace={interlace}"
        )
    channels_by_type = {0: 1, 2: 3, 4: 2, 6: 4}
    if color_type not in channels_by_type:
        raise ValueError(f"unsupported PNG color_type={color_type}")
    bpp = channels_by_type[color_type]
    row_bytes = width * bpp
    raw = zlib.decompress(b"".join(idat_parts))
    expected_raw = height * (1 + row_bytes)
    if len(raw) < expected_raw:
        raise ValueError(f"PNG IDAT truncated: got {len(raw)} bytes, expected {expected_raw}")

    prev = bytearray(row_bytes)
    rgb = bytearray(width * height * 3)
    src = 0
    dst = 0
    for _ in range(height):
        ftype = raw[src]
        src += 1
        line = bytearray(raw[src : src + row_bytes])
        src += row_bytes
        if ftype == 0:
            pass
        elif ftype == 1:
            for i in range(bpp, row_bytes):
                line[i] = (line[i] + line[i - bpp]) & 0xFF
        elif ftype == 2:
            for i in range(row_bytes):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(row_bytes):
                left = line[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(row_bytes):
                left = line[i - bpp] if i >= bpp else 0
                up = prev[i]
                up_left = prev[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + _paeth_predictor(left, up, up_left)) & 0xFF
        else:
            raise ValueError(f"unsupported PNG filter type {ftype}")

        if color_type == 2:
            rgb[dst : dst + row_bytes] = line
            dst += row_bytes
        elif color_type == 6:
            end = dst + width * 3
            rgb[dst:end:3] = line[0:row_bytes:4]
            rgb[dst + 1 : end : 3] = line[1:row_bytes:4]
            rgb[dst + 2 : end : 3] = line[2:row_bytes:4]
            dst = end
        elif color_type == 0:
            end = dst + width * 3
            rgb[dst:end:3] = line
            rgb[dst + 1 : end : 3] = line
            rgb[dst + 2 : end : 3] = line
            dst = end
        elif color_type == 4:
            end = dst + width * 3
            gray = line[0:row_bytes:2]
            rgb[dst:end:3] = gray
            rgb[dst + 1 : end : 3] = gray
            rgb[dst + 2 : end : 3] = gray
            dst = end
        prev = line
    return ImageBuffer(width=width, height=height, rgb=bytes(rgb))


def decode_bmp(data: bytes) -> ImageBuffer:
    """Decode an uncompressed 24-bit or 32-bit BMP (top-down or bottom-up) to RGB."""
    if len(data) < 54 or data[:2] != b"BM":
        raise ValueError("data is not a valid BMP")
    pixel_offset = struct.unpack_from("<I", data, 10)[0]
    dib_size = struct.unpack_from("<I", data, 14)[0]
    if dib_size < 40:
        raise ValueError(f"unsupported BMP DIB header size {dib_size}")
    width, raw_height = struct.unpack_from("<ii", data, 18)
    planes, bpp = struct.unpack_from("<HH", data, 26)
    compression = struct.unpack_from("<I", data, 30)[0]
    if width <= 0 or raw_height == 0 or planes != 1:
        raise ValueError(f"invalid BMP geometry {width}x{raw_height}, planes={planes}")
    if bpp not in (24, 32):
        raise ValueError(f"unsupported BMP bit depth {bpp}; expected 24 or 32")
    if compression not in (0, 3):
        raise ValueError(f"unsupported BMP compression {compression}")
    height = abs(raw_height)
    top_down = raw_height < 0
    bytes_per_px = bpp // 8
    row_stride = ((width * bytes_per_px) + 3) & ~3
    if pixel_offset + row_stride * height > len(data):
        raise ValueError("truncated BMP pixel buffer")

    rgb = bytearray(width * height * 3)
    row_rgb = width * 3
    row_payload = width * bytes_per_px
    for y in range(height):
        src_row = y if top_down else (height - 1 - y)
        row_start = pixel_offset + src_row * row_stride
        row = data[row_start : row_start + row_payload]
        dst = y * row_rgb
        end = dst + row_rgb
        rgb[dst:end:3] = row[2::bytes_per_px]
        rgb[dst + 1 : end : 3] = row[1::bytes_per_px]
        rgb[dst + 2 : end : 3] = row[0::bytes_per_px]
    return ImageBuffer(width=width, height=height, rgb=bytes(rgb))


def load_image_rgb(path: Path) -> ImageBuffer:
    """Load a PNG or BMP screenshot into an ``ImageBuffer`` (stdlib-only with optional Pillow fast path)."""
    raw = Path(path).read_bytes()
    if raw[:2] == b"BM":
        return decode_bmp(raw)
    if raw.startswith(_PNG_SIGNATURE):
        try:
            from PIL import Image  # type: ignore[import-not-found]
        except ImportError:
            return decode_png(raw)
        with Image.open(path) as img:
            converted = img.convert("RGB")
            return ImageBuffer(
                width=converted.width,
                height=converted.height,
                rgb=converted.tobytes(),
            )
    raise ValueError(f"unsupported snapshot format for {path} (expected PNG or BMP)")


def image_mean_abs_diff(
    img_a: ImageBuffer,
    img_b: ImageBuffer,
    *,
    stride: int | None = None,
) -> float:
    """Compute mean absolute per-channel RGB difference in ``[0, 255]`` between two images."""
    if img_a.width != img_b.width or img_a.height != img_b.height:
        raise ValueError(
            f"image dimension mismatch: {img_a.width}x{img_a.height} vs {img_b.width}x{img_b.height}"
        )
    pixel_count = img_a.width * img_a.height
    if stride is None:
        stride = 4 if pixel_count > 1_000_000 else 1
    if stride <= 0:
        raise ValueError(f"stride must be positive, got {stride}")
    buf_a = img_a.rgb
    buf_b = img_b.rgb
    if buf_a == buf_b:
        return 0.0
    if stride == 1:
        total_diff = sum(map(abs, map(int.__sub__, buf_a, buf_b)))
        return total_diff / len(buf_a) if buf_a else 0.0
    step = stride * 3
    r_a, r_b = buf_a[0::step], buf_b[0::step]
    g_a, g_b = buf_a[1::step], buf_b[1::step]
    b_a, b_b = buf_a[2::step], buf_b[2::step]
    total_diff = (
        sum(map(abs, map(int.__sub__, r_a, r_b)))
        + sum(map(abs, map(int.__sub__, g_a, g_b)))
        + sum(map(abs, map(int.__sub__, b_a, b_b)))
    )
    sampled_channels = len(r_a) * 3
    return total_diff / sampled_channels if sampled_channels else 0.0


def verify_visual_recovery(
    baseline: ImageBuffer,
    restored: ImageBuffer,
    *,
    changed_sample: ImageBuffer | None = None,
    max_mean_diff: float = 8.0,
    min_change_diff: float = 12.0,
    stride: int | None = None,
) -> tuple[list[str], dict[str, float]]:
    """Verify visual recovery after ``reset_appearance`` using snapshot pixel diffs."""
    errors: list[str] = []
    metrics: dict[str, float] = {}
    try:
        recovery_diff = image_mean_abs_diff(baseline, restored, stride=stride)
    except ValueError as exc:
        return [f"baseline vs restored comparison failed: {exc}"], metrics
    metrics["baseline_vs_restored_mad"] = round(recovery_diff, 3)
    if recovery_diff > max_mean_diff:
        errors.append(
            f"visual recovery mismatch: baseline vs restored mean abs diff {recovery_diff:.2f} > {max_mean_diff:.2f}"
        )
    if changed_sample is not None:
        try:
            change_diff = image_mean_abs_diff(baseline, changed_sample, stride=stride)
        except ValueError as exc:
            errors.append(f"baseline vs changed comparison failed: {exc}")
        else:
            metrics["baseline_vs_changed_mad"] = round(change_diff, 3)
            if change_diff < min_change_diff:
                errors.append(
                    f"theme switch snapshot did not visibly change: mean abs diff {change_diff:.2f} < {min_change_diff:.2f}"
                )
    return errors, metrics
