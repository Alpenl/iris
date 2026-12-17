"""Small deterministic animation fixtures. Only the Python standard library is needed."""

from pathlib import Path
from struct import pack
from zlib import compress, crc32

SIZE = (192, 128)
# The loop boundary is sampled while playing. On hosted Windows the
# screenshot alone can take 578 ms after the compositor settles.
HOLDS = (750, 650, 800)
RED, GREEN, BLUE = (255, 0, 0), (0, 255, 0), (0, 0, 255)
MOTION = ("motion.gif", "motion.apng", "poster.png", "motion.webp")
STILLS = ("still.png", "still.webp", "still.bmp", "panorama.bmp")


def _gif():
    """No NETSCAPE loop extension. Repeat clear and literal codes at a fixed 3-bit width."""
    w, h = SIZE
    data = bytearray(b"GIF89a" + pack("<HHBBB", w, h, 0xF1, 3, 0))
    data.extend(bytes(RED + GREEN + BLUE + (0, 0, 0)))
    for index, delay in enumerate(HOLDS):
        data.extend(b"\x21\xf9\x04" + pack("<BHBB", 0, delay // 10, 0, 0))
        data.extend(b"\x2c" + pack("<HHHHB", 0, 0, w, h, 0) + b"\x02")
        group = sum((4 | (index << 3)) << (6 * i) for i in range(4))
        payload = group.to_bytes(3, "little") * (w * h // 4) + b"\x05"
        for offset in range(0, len(payload), 255):
            chunk = payload[offset:offset + 255]
            data.append(len(chunk))
            data.extend(chunk)
        data.append(0)
    return bytes(data) + b";"


def _png(animated, poster=False):
    def chunk(tag, body=b""):
        return pack(">I", len(body)) + tag + body + pack(">I", crc32(tag + body))

    def solid(width, rgba):
        return compress((b"\0" + bytes(rgba) * width) * h)

    w, h = SIZE
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
    if not animated:
        return data + chunk(b"IDAT", solid(w, (255, 0, 255, 255))) + chunk(b"IEND")
    data += chunk(b"acTL", pack(">II", 3, 1))
    if poster:
        data += chunk(b"IDAT", solid(w, (80, 80, 80, 255)))
    seq = 0
    for i, rgb in enumerate((RED, GREEN, BLUE)):
        # The poster case restores the previous red canvas before painting
        # the right half blue. Its middle frame blends translucent green.
        width = w // 2 if poster and i else w
        x = w - width if i == 2 else 0
        dispose, blend, alpha = (2, 1, 128) if poster and i == 1 else (0, 0, 255)
        data += chunk(b"fcTL", pack(">IIIIIHHBB", seq, width, h, x, 0, HOLDS[i], 1000, dispose, blend))
        seq += 1
        pixels = solid(width, (*rgb, alpha))
        if i == 0 and not poster:
            data += chunk(b"IDAT", pixels)
        else:
            data += chunk(b"fdAT", pack(">I", seq) + pixels)
            seq += 1
    return data + chunk(b"IEND")


def _riff(tag, body):
    return tag + pack("<I", len(body)) + body + b"\0" * (len(body) % 2)


def _u24(n):
    return n.to_bytes(3, "little")


def _solid_webp(width, height, rgb):
    # Lossless VP8L, no transforms/cache/meta-Huffman. Each alphabet has a
    # single-symbol prefix code, so the image needs no per-pixel bits.
    bits, offset = 0, 3
    for symbol in (rgb[1], rgb[0], rgb[2], 255, 0):
        long = symbol > 1
        bits |= (1 | (long << 2) | (symbol << 3)) << offset
        offset += 3 + (8 if long else 1)
    dimensions = (width - 1) | ((height - 1) << 14)
    return _riff(b"VP8L", pack("<BI", 0x2F, dimensions) + bits.to_bytes((offset + 7) // 8, "little"))


def _webp(animated):
    w, h = SIZE
    if not animated:
        return _riff(b"RIFF", b"WEBP" + _solid_webp(w, h, (255, 255, 0)))
    data = b"WEBP" + _riff(b"VP8X", pack("<I", 2) + _u24(w - 1) + _u24(h - 1))
    data += _riff(b"ANIM", pack("<IH", 0, 1))
    for i, rgb in enumerate((RED, GREEN, BLUE)):
        width = w if i == 0 else w // 2
        x = w // 2 if i == 2 else 0
        rect = _u24(x // 2) + _u24(0) + _u24(width - 1) + _u24(h - 1)
        data += _riff(b"ANMF", rect + _u24(HOLDS[i]) + b"\x02" + _solid_webp(width, h, rgb))
    return _riff(b"RIFF", data)


def _bmp(w, h, rgb, *, v4=False):
    row = (bytes(reversed(rgb)) * w).ljust((w * 3 + 3) & ~3, b"\0")
    pixels = row * h
    dib = 108 if v4 else 40
    offset = 14 + dib
    header = pack("<2sI4xI", b"BM", offset + len(pixels), offset)
    info = pack("<IiiHHII16x", dib, w, h, 1, 24, 0, len(pixels))
    if v4:
        info += pack("<16xI48x", 0x73524742)  # LCS_sRGB
    return header + info + pixels


def fixtures():
    return {"motion.gif": _gif(), "motion.apng": _png(True), "poster.png": _png(True, True),
            "motion.webp": _webp(True), "still.png": _png(False), "still.webp": _webp(False),
            "still.bmp": _bmp(*SIZE, GREEN),
            # A V4 colour header requires mpv on both platforms, even when
            # classic BI_RGB panoramas fit the Windows native memory budget.
            "panorama.bmp": _bmp(17408, 272, BLUE, v4=True)}


def write_samples(folder: Path):
    folder.mkdir()
    for name, content in fixtures().items():
        with (folder / name).open("xb") as handle:
            handle.write(content)
