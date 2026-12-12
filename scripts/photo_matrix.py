#!/usr/bin/env python3
"""Generate a disposable photo corpus or verify every file in an existing corpus.

Requires Pillow with JPEG, TIFF, WebP, AVIF and LittleCMS support. The full
matrix also requires macOS, Swift/ImageIO and the system Display P3 and Adobe
RGB profiles. Use generate --portable to omit the HEIC and ICC groups explicitly.
No GUI or Iris build is needed. See manifest.json for inputs to UI tests.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unicodedata
import warnings

if __package__:
    from . import photo_frames as frames
else:
    import photo_frames as frames

SCHEMA = "iris.photo-matrix/1"
STANDARD = (1152, 768)
LARGE = (8064, 6048)
PROFILES = {"p3": ("Display P3.icc", "Display P3"), "adobergb": ("AdobeRGB1998.icc", "Adobe RGB (1998)")}
PROFILE_DIR = Path("/System/Library/ColorSync/Profiles")
SWIFT = Path(__file__).with_name("photo_matrix_heic.swift")
NEGATIVE = {
    "negative/missing.png": "missing",
    "negative/malformed.png": "decode-error",
    "negative/truncated.jpg": "decode-error",
    "negative/damaged-exif.jpg": "metadata-error",
    "negative/damaged-icc.png": "metadata-error",
}


def card(name, *, size=STANDARD, orientation=1, layout=None, mode="RGB", **extra):
    display = size[::-1] if orientation >= 5 else size
    layout = None if mode == "L" else layout or frames.EXIF_LAYOUTS[orientation - 1]
    return dict(path="valid/" + name, size=list(size), display_size=list(display), orientation=orientation,
                layout=layout, mode=mode, **extra)


def cases(portable, case_pair):
    for ext in ("jpg", "png", "webp", "tiff", "avif"):
        for orientation in range(1, 9):
            yield card(f"exif/o{orientation}.{ext}", orientation=orientation)
    if not portable:
        for orientation in range(1, 9):
            yield card(f"heic/o{orientation}.heic", orientation=orientation, embedded=orientation != 1)
        yield card("heic/o6-no-thumb.heic", orientation=6, embedded=False)
        yield card("heic/large.heic", size=LARGE, embedded=True)
        for profile in PROFILES:
            yield card(f"icc/{profile}.png", profile=profile)
    yield card("large/48mp.jpg", size=LARGE)
    yield card("large/tall.png", size=(400, 40000), layout="GRYB")
    yield card("large/wide.png", size=(40000, 400), layout="YBGR")
    yield card("small/tiny.png", size=(32, 32), layout="BRYG")
    for ext, layout in (("png", "RGBY"), ("webp", "GRYB")):
        yield card(f"alpha/transparency.{ext}", mode="RGBA", layout=layout, alpha=[0, 128])
    for ext in ("png", "jpg"):
        yield card(f"channels/gray.{ext}", mode="L", gray=[32, 96, 160, 224])
    yield card("channels/cmyk.jpg", mode="CMYK")
    yield card("paths/相册 2026/猫 🐈 #01.JpEg", layout="YBGR")
    yield card("paths/UPPER.JPG", layout="BYRG")
    yield card("paths/lower.jpg", layout="GYRB")
    yield card("paths/" + ("nested-" + "x" * 54 + "/") * 5 + "long.PNG")
    if case_pair:
        yield card("paths/pair/Photo.jpg", layout="BRYG")
        yield card("paths/pair/photo.jpg", layout="YBGR")


def prerequisites(portable, *, generate):
    from PIL import features
    required = ["jpg", "libtiff", "webp", "avif", "littlecms2"]
    if not portable:
        if sys.platform != "darwin" or not shutil.which("swift"):
            raise ValueError("HEIC needs macOS Swift/ImageIO. Use generate --portable for a separate subset.")
        if generate and any(not (PROFILE_DIR / name).is_file() for name, _ in PROFILES.values()):
            raise ValueError("missing macOS ICC profiles")
    missing = sorted(set(required) - set(features.get_supported()))
    if missing:
        raise ValueError(f"missing Pillow codecs or features {missing}")


def make_card(root, spec):
    from PIL import Image
    path = root / spec["path"]
    path.parent.mkdir(parents=True, exist_ok=True)
    w, h = spec["size"]
    mode = spec["mode"]
    image = Image.new("L" if mode == "L" else "RGB", (w, h))
    raw = spec["layout"] if spec["orientation"] == 1 else "RGBY"
    colors = spec["gray"] if mode == "L" else [frames.SWATCHES[c] for c in raw]
    for i, value in enumerate(colors):
        x, y = i % 2 * (w // 2), i // 2 * (h // 2)
        image.paste(value, (x, y, x + w // 2, y + h // 2))
    if mode != image.mode:
        image = image.convert(mode)
    if mode == "RGBA":
        for x, alpha in zip((512, 640), spec["alpha"], strict=True):
            image.paste((40, 100, 200, alpha), (x - 48, 330, x + 48, 438))
    options = {"quality": 97}
    if "profile" in spec:
        options["icc_profile"] = (PROFILE_DIR / PROFILES[spec["profile"]][0]).read_bytes()
    if path.suffix == ".avif":
        exif = Image.Exif()
        exif[274] = spec["orientation"]
        options.update(exif=exif, speed=10, max_threads=2)
    image.save(path, **options)


def broken_bytes(root):
    clean = (root / "valid/exif/o1.jpg").read_bytes()
    # Keep a real JPEG header and a short prefix of the first scan.
    start = clean.index(b"\xff\xda")
    scan = start + 2 + int.from_bytes(clean[start + 2:start + 4], "big")
    # Point the first EXIF IFD beyond the APP1 record while retaining decodable pixels.
    offset = clean.index(b"Exif\0\0") + 10
    return {"negative/malformed.png": b"not a PNG\n",
            "negative/truncated.jpg": clean[:scan + 32],
            "negative/damaged-exif.jpg": clean[:offset] + b"\x00\x01\x00\x00" + clean[offset + 4:]}


def generate_inputs(root, specs):
    from PIL import Image
    exif = root / "valid/exif"
    exif.mkdir(parents=True)
    # Reuse the exact four-format orientation cards from photo-harness.py.
    list(frames.transform_fixtures(exif))
    for spec in specs:
        path = root / spec["path"]
        if path.suffix == ".heic":
            path.parent.mkdir(exist_ok=True)
        elif not path.exists():
            make_card(root, spec)
    (root / "negative").mkdir()
    for name, payload in broken_bytes(root).items():
        (root / name).write_bytes(payload)
    with Image.open(exif / "o1.png") as image:
        image.save(root / "negative/damaged-icc.png", icc_profile=b"incomplete ICC profile")


def ensure(ok, reason):
    if not ok:
        raise ValueError(reason)


def corners(image):
    w, h = image.size
    return [image.getpixel((w * x // 4, h * y // 4)) for y in (1, 3) for x in (1, 3)]


def check_pixels(image, layout):
    colors = dict(zip(frames.CORNERS, corners(image), strict=True))
    ensure(frames.layout_matches(colors, layout), f"expected {layout} swatches, got {colors}")


def check_profile(image, profile):
    from PIL import ImageCms
    data = image.info.get("icc_profile")
    ensure(data, "missing embedded profile")
    source = ImageCms.ImageCmsProfile(io.BytesIO(data))
    ensure(ImageCms.getProfileName(source).strip() == PROFILES[profile][1], "wrong embedded color profile")
    converted = ImageCms.profileToProfile(image, source, ImageCms.createProfile("sRGB"),
                                          renderingIntent=ImageCms.Intent.RELATIVE_COLORIMETRIC)
    ensure(corners(converted) != corners(image), "ICC swatches do not distinguish the transform")
    return {"profile_sha256": hashlib.sha256(data).hexdigest(), "srgb_corners": [list(c) for c in corners(converted)]}


def check_image(path, spec):
    from PIL import Image, ImageOps
    with Image.open(path) as image:
        ensure(image.format == Image.registered_extensions()[path.suffix.lower()], "wrong image format")
        ensure(image.mode == spec["mode"], "wrong channel format")
        exif = image.getexif()
        # Pillow presents oriented TIFF dimensions even before loading its pixels.
        raw = (exif[256], exif[257]) if image.format == "TIFF" else image.size
        ensure(list(raw) == spec["size"] and exif.get(274, 1) == spec["orientation"], "wrong size or orientation")
        if "/exif/" in spec["path"] and image.format != "AVIF":
            ensure(274 in exif, "missing explicit orientation tag")
        image.load()
        shown = ImageOps.exif_transpose(image) if spec["orientation"] != 1 else image
        ensure(list(shown.size) == spec["display_size"], "wrong oriented dimensions")
        if "gray" in spec:
            ensure(all(abs(a - b) <= 2 for a, b in zip(corners(shown), spec["gray"], strict=True)), "wrong grays")
            return {}
        if "alpha" in spec:
            ensure([shown.getpixel((x, 384))[3] for x in (512, 640)] == spec["alpha"], "wrong alpha values")
        check_pixels(shown if shown.mode == "RGB" else shown.convert("RGB"), spec["layout"])
        return check_profile(shown, spec["profile"]) if "profile" in spec else {}


def heic_evidence(root, specs, *, encode):
    from PIL import Image
    targets = [s for s in specs if "embedded" in s]
    if not targets:
        return {}
    jobs = []
    for spec in targets:
        base = "valid/large/48mp.jpg" if spec["size"] == list(LARGE) else "valid/exif/o1.png"
        jobs.append(dict(path=str(root / spec["path"]), orientation=spec["orientation"],
                         embed=spec["embedded"], source=str(root / base) if encode else None))
    output = {}
    with tempfile.TemporaryDirectory(prefix="iris-heic-") as tmp:
        result = subprocess.run(["swift", str(SWIFT), tmp], input=json.dumps(jobs), text=True,
                                stdout=subprocess.PIPE, check=True, timeout=180)
        for index, (spec, info) in enumerate(zip(targets, json.loads(result.stdout), strict=True)):
            name = spec["path"]
            ensure(all(info[key] == spec[key] for key in ("size", "orientation", "embedded")),
                   f"unexpected HEIC size, orientation or embedded item for {name} ({info})")
            output[name] = {}
            for key in ("main", "embedded") if spec["embedded"] else ("main",):
                with Image.open(Path(tmp) / f"{index}-{key}.png") as sample:
                    w, h = spec["display_size"]
                    ensure(abs(sample.width * h - sample.height * w) <= 2 * max(w, h), f"wrong {key} ratio in {name}")
                    check_pixels(sample.convert("RGB"), spec["layout"])
                    if key == "embedded":
                        output[name]["thumbnail_size"] = list(sample.size)
    return output


def check_negative(root):
    from PIL import Image, ImageCms
    for name, payload in broken_bytes(root).items():
        ensure((root / name).read_bytes() == payload, f"unexpected corruption in {name}")
    for name, expect in NEGATIVE.items():
        path = root / name
        if expect == "missing":
            ensure(not path.exists() and not path.is_symlink(), f"missing-file path exists {path}")
        elif expect == "decode-error":
            try:
                with Image.open(path) as image:
                    image.load()
            except OSError:
                continue
            raise ValueError(f"corrupt file decoded {name}")
        elif path.suffix == ".jpg":
            # Pillow may report this known error while probing DPI at open.
            # The bytes above and the lost orientation below check the defect.
            with warnings.catch_warnings():
                warnings.filterwarnings("ignore", message="Corrupt EXIF data", category=UserWarning)
                with Image.open(path) as image:
                    image.load()
                    check_pixels(image, "RGBY")
                    ensure(274 not in image.getexif(), "damaged EXIF still supplied orientation")
        else:
            with Image.open(path) as image:
                image.load()
                check_pixels(image, "RGBY")
                data = image.info.get("icc_profile")
                ensure(data == b"incomplete ICC profile", "missing malformed ICC bytes")
                try:
                    ImageCms.ImageCmsProfile(io.BytesIO(data))
                except OSError:
                    continue
                raise ValueError("bad ICC profile accepted")


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inventory(root, specs):
    # Never use a persisted manifest as a source of untrusted filesystem paths.
    expected = {s["path"] for s in specs} | {name for name, kind in NEGATIVE.items() if kind != "missing"}
    actual = set()
    for path in root.rglob("*"):
        ensure(not path.is_symlink(), f"symlink in photo corpus {path}")
        if path.is_file() and path != root / "manifest.json":
            actual.add(unicodedata.normalize("NFC", path.relative_to(root).as_posix()))
    ensure(actual == expected, f"unexpected photo inventory {actual ^ expected}")


def inspect(root, portable, case_pair, *, generate):
    specs = list(cases(portable, case_pair))
    if generate:
        generate_inputs(root, specs)
    else:
        inventory(root, specs)
    heic = heic_evidence(root, specs, encode=generate)
    valid = []
    for spec in specs:
        name = spec["path"]
        path = root / name
        try:
            extra = heic[name] if name in heic else check_image(path, spec)
            valid.append(dict(spec, sha256=sha256(path), **extra))
        except (ValueError, OSError, KeyError) as error:
            raise ValueError(f"{name} failed validation ({error})") from error
    check_negative(root)
    invalid = [dict(path=name, expect=expect, sha256=None if expect == "missing" else sha256(root / name))
               for name, expect in NEGATIVE.items()]
    if generate:
        inventory(root, specs)
    omitted = {}
    if portable:
        omitted.update(heic="requires macOS ImageIO and Swift", icc="requires system P3 and Adobe RGB profiles")
    if not case_pair:
        omitted["case_pair"] = "host filesystem does not distinguish Photo.jpg from photo.jpg"
    return dict(schema=SCHEMA, portable=portable, case_pair=case_pair, omitted=omitted, cases=valid, negative=invalid)


def generate(root, portable):
    ensure(not root.exists() and not root.is_symlink(), "choose a new directory to avoid replacing earlier evidence")
    from PIL import __version__ as pillow_version
    prerequisites(portable, generate=True)
    root.parent.mkdir(parents=True, exist_ok=True)
    # Stage on the destination volume so the case-sensitivity test applies to
    # the actual corpus and readers never see partially generated examples.
    with tempfile.TemporaryDirectory(dir=root.parent, prefix="iris-fixtures-") as temp:
        work = Path(temp)
        (work / "Photo.jpg").touch()
        case_pair = not (work / "photo.jpg").exists()
        folder = work / "matrix"
        data = inspect(folder, portable, case_pair, generate=True)
        data["generator"] = dict(pillow=pillow_version, macos=platform.mac_ver()[0] if not portable else None)
        (folder / "manifest.json").write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        folder.rename(root)
    return data


def verify(root):
    stored = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
    ensure(isinstance(stored, dict) and stored.get("schema") == SCHEMA and type(stored["portable"]) is bool
           and type(stored["case_pair"]) is bool, "invalid matrix manifest")
    prerequisites(stored["portable"], generate=False)
    current = inspect(root, stored["portable"], stored["case_pair"], generate=False)
    for key, value in current.items():
        ensure(stored.get(key) == value, f"photo matrix differs from manifest in {key}")
    return stored


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    create = commands.add_parser("generate", help="create, inspect and publish a new matrix")
    create.add_argument("--portable", action="store_true", help="explicitly omit HEIC and tagged ICC groups")
    check = commands.add_parser("verify", help="reopen all files and verify their content and hashes")
    for command in (create, check):
        command.add_argument("directory", type=Path)
    args = parser.parse_args(argv)
    root = args.directory.absolute()
    try:
        data = generate(root, args.portable) if args.command == "generate" else verify(root)
        print(f"Verified {len(data['cases'])} positive and {len(data['negative'])} negative cases in {root}")
        for group, reason in data["omitted"].items():
            print(f"Omitted {group} ({reason})")
        print(root / "manifest.json")
    except (ImportError, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
