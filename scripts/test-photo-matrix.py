#!/usr/bin/env python3
"""Verify a generated photo matrix against screenshots of Iris in a throwaway profile.

The generator verifies the input bytes. This script independently observes
the committed target, decoded dimensions and displayed pixels. The recorded
time is an upper bound including window capture and colour conversion.
"""

import argparse
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import time

import photo_frames as frames
import photo_matrix as matrix
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
PIPELINE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI, opened, at = (PIPELINE[k] for k in ("UI", "opened", "at"))
reply, key = UI["reply"], UI["key"]
ensure = matrix.ensure


def steps(item):
    name = item["path"]
    if name.startswith(("valid/exif/", "valid/heic/o")):
        return [(stroke, layout) for stroke, layout, _ in frames.transform_steps(item["orientation"])]
    return [(None, item["layout"])]


def colors(rows, count=4):
    if not (isinstance(rows, list) and len(rows) == count and all(
            isinstance(c, (list, tuple)) and len(c) == 3 and all(type(v) is int and 0 <= v <= 255 for v in c)
            for c in rows)):
        raise ValueError("invalid RGB observation")
    return rows


def max_error(seen, expected):
    return max(abs(a - b) for c, ref in zip(colors(seen), colors(expected), strict=True)
               for a, b in zip(c, ref, strict=True))


def reference(item, root, tmp):
    """The numeric values of an untagged CMYK JPEG are not sRGB colours."""
    if "profile" in item:
        return item["srgb_corners"]
    if item["mode"] == "CMYK" and sys.platform == "darwin":
        from PIL import Image
        output = tmp / "converted.tiff"
        subprocess.run(["/usr/bin/sips", "-m", matrix.PROFILE_DIR / "sRGB Profile.icc",
                        root / item["path"], "-s", "format", "tiff", "--out", output],
                       check=True, capture_output=True)
        with Image.open(output) as image:
            return [list(c) for c in matrix.corners(image.convert("RGB"))]
    return None


def evaluate(item, observation, layout, standard):
    seen = observation["rgb"]
    if "gray" in item:
        expected = [[v] * 3 for v in item["gray"]]
    elif "profile" in item or item["mode"] == "CMYK" and standard is not None:
        expected = colors(standard)
    else:
        expected = [frames.SWATCHES[c] for c in layout]
    error = max_error(seen, expected)
    if "profile" in item:
        ensure(observation["profiled"] is True, "unprofiled capture cannot establish ICC correctness")
    if item["mode"] == "CMYK" and standard is None:
        # Untagged CMYK has no portable numeric reference. Verify only its
        # colour order outside macOS, and keep this out of colour statistics.
        order = [min(frames.SWATCHES, key=lambda k: sum((a - b) ** 2 for a, b in zip(c, frames.SWATCHES[k])))
                 for c in seen]
        ensure("".join(order) == layout, "wrong CMYK layout")
        return None
    if "alpha" in item:
        actual = colors(observation["alpha"], 2)
        ensure(all(abs(a - b) <= 5 for c, ref in zip(actual, [[0, 0, 0], [20, 50, 100]])
                   for a, b in zip(c, ref)), f"incorrect transparency on black at 0/50% alpha: {actual}")
    ensure(error <= (5 if "profile" in item or "gray" in item or standard else 20),
           f"unexpected colour or orientation (max channel error {error})")
    return error


def sample(session, size, alpha, display):
    from PIL import Image, ImageCms
    state = reply(session, "state")
    rect, width = frames.video_rect(state), frames.window_width(state)
    ensure(rect and len(rect) == 4 and width and min(rect[2:]) > 0, "missing viewport")
    path = session.private_dir / "matrix.png"
    path.unlink(missing_ok=True)
    ensure(session.snap(path), "window capture failed")
    with Image.open(path) as capture:
        profile = capture.info.get("icc_profile")
        source = ImageCms.getOpenProfile(io.BytesIO(profile)) if profile else display
        image = capture.convert("RGB")
        if source:
            image = ImageCms.profileToProfile(image, source, ImageCms.createProfile("sRGB"), outputMode="RGB")
        x, y, w, h = rect
        scale = image.width / width
        fit = min(w / size[0], h / size[1])

        def point(u, v):
            return list(image.getpixel((int((x + w / 2 + u * fit * size[0]) * scale),
                                        int((y + h / 2 + v * fit * size[1]) * scale))))

        result = dict(rgb=[point(u, v) for v in (-0.21, 0.21) for u in (-0.21, 0.21)], profiled=bool(source))
        if alpha:
            result["alpha"] = [point(u / 1152, 0) for u in (-64, 64)]
        return result


def observe(session, item, layout, standard, size, display):
    start = time.monotonic()
    attempts = 0
    while True:
        attempts += 1
        observed = sample(session, size, "alpha" in item, display)
        try:
            evaluate(item, observed, layout, standard)
        except ValueError:
            if time.monotonic() - start > 3:
                raise
        else:
            return dict(observed, samples=attempts, elapsed_ms=round(1000 * (time.monotonic() - start)))


def specs(portable, case_pair):
    yield from matrix.cases(portable, case_pair)
    for path, expected in matrix.NEGATIVE.items():
        if expected == "metadata-error":
            yield dict(matrix.card("recovered"), path=path)


def expected_fixtures(measured):
    valid = sum(1 for _ in matrix.cases(measured["portable"], measured["case_pair"]))
    inputs = {f"image-{i}" for i in range(valid)}
    inputs.update(f"image-{i}" for i, kind in enumerate(matrix.NEGATIVE.values(), valid) if kind != "missing")
    return inputs | {"manifest"}


def verify_view(item, view, layout, standard):
    required = {"rgb", "profiled", "samples", "elapsed_ms"}
    if "alpha" in item:
        required.add("alpha")
    ensure(set(view) == required and type(view["profiled"]) is bool
           and type(view["samples"]) is int and view["samples"] >= 1
           and type(view["elapsed_ms"]) is int and view["elapsed_ms"] >= 0, "invalid screenshot evidence")
    return evaluate(item, view, layout, standard)


def verify_observations(data, platform):
    ensure(type(data["portable"]) is bool and type(data["case_pair"]) is bool, "missing corpus scope")
    cases = list(specs(data["portable"], data["case_pair"]))
    hard_errors = [name for name, kind in matrix.NEGATIVE.items() if kind != "metadata-error"]
    ensure([row["case"] for row in data["rejected"]] == hard_errors, "missing rejection or recovery checks")
    ensure(len(data["rows"]) == len(cases), "incomplete render matrix")
    results = dict(native=0, fallback=0, frames=0, max_error=0, rows=len(cases), rejected=len(hard_errors),
                   case_pair=data["case_pair"], portable=data["portable"], calibrated_cmyk=platform == "macos")
    for example in data["rejected"]:
        for name, anchor in zip(("retained", "recovered"), cases[:2], strict=True):
            error = verify_view(anchor, example[name], anchor["layout"], None)
            results["max_error"] = max(error, results["max_error"])
    for item, row in zip(cases, data["rows"], strict=True):
        path = item["path"]
        ensure(row["case"] == path, "wrong matrix order")
        standard = row["reference"]
        if "profile" in item or item["mode"] == "CMYK" and platform == "macos":
            colors(standard)
        else:
            ensure(standard is None, "unexpected colour reference")
        ensure(type(row["native"]) is bool, "invalid backend flag")
        if row["native"]:
            ensure(row["source"] == item["display_size"] and all(type(n) is int for n in row["source"]),
                   "wrong oriented source")
            w, h = row["output"]
            ensure(all(type(v) is int and 0 < v <= 8192 for v in (w, h)), "invalid decoded size")
            sw, sh = row["source"]
            ensure(w <= sw and h <= sh and abs(w * sh - h * sw) <= max(sw, sh), "wrong decoded aspect")
            results["native"] += 1
        else:
            suffix = Path(path).suffix.lower()
            # A cold mpv handoff for an ordinary single-page TIFF used to
            # consume most of the first second on Windows.
            ensure(suffix != ".tiff", f"unexpected TIFF fallback for {path}")
            # ImageIO keeps the 16K limit. WIC checks expanded byte cost
            # and can show both 40K strips without starting mpv.
            ensure(platform != "windows" or max(item["size"]) <= 16384, f"unexpected panorama fallback for {path}")
            if platform == "windows":
                # Windows native WIC + static libwebp must cover valid non-CMYK JPEG,
                # PNG, TIFF and non-ICC static WebP. Only formats outside that
                # native contract (AVIF, HEIC, CMYK, ICC WebP, damaged metadata) may fall back.
                windows_fallback_allowed = (
                    suffix in {".avif", ".heic"}
                    or item["mode"] == "CMYK"
                    or (suffix == ".webp" and "profile" in item)
                    or path in matrix.NEGATIVE
                )
                ensure(windows_fallback_allowed, f"unexpected Windows mpv fallback for {path}")
            ensure(platform != "macos" or max(item["size"]) > 16384, "unexpected mpv fallback")
            ensure(row["source"] is None and row["output"] is None, "fallback retained stale dimensions")
            results["fallback"] += 1
        for (_, layout), view in zip(steps(item), row["views"], strict=True):
            error = verify_view(item, view, layout, standard)
            if error is not None:
                results["max_error"] = max(error, results["max_error"])
            results["frames"] += 1
    ensure(results["native"] > 0, "no native image was displayed")
    return results


def exercise(s, root, source, display, shots):
    reply(s, "focus-window 0")
    s.resize(1152, 780)
    data = dict(portable=source["portable"], case_pair=source["case_pair"], rows=[], rejected=[])
    inputs = {c["path"]: c for c in source["cases"]}
    for idx, item in enumerate(specs(data["portable"], data["case_pair"])):
        name = item["path"]
        path = root / name
        standard = reference(inputs.get(name, item), root, s.private_dir)
        print(f"Image {idx + 1} · {name}", flush=True)
        state = opened(s, path, native=None)
        row = dict(case=name, native=state["photo_native"], source=state["photo_source_size"],
                   output=state["photo_output_size"], reference=standard, views=[])
        data["rows"].append(row)
        size = item["display_size"]
        for stroke, layout in steps(item):
            if stroke:
                key(s, stroke)
                at(s, path)
                if stroke == "r":
                    size = size[::-1]
            row["views"].append(observe(s, item, layout, standard, size, display))
            if shots and name in {"valid/exif/o7.jpg", "valid/heic/large.heic", "valid/icc/p3.png",
                                  "valid/alpha/transparency.png", "valid/large/wide.png", "valid/channels/cmyk.jpg"}:
                shutil.copyfile(s.private_dir / "matrix.png", shots / f"image-{idx:02d}-{len(row['views'])}.png")
    # Separate the last valid frame from three failures. A loading flag that
    # clears without ever changing the target is insufficient evidence.
    anchor = inputs["valid/exif/o1.jpg"]
    path = root / anchor["path"]
    for name, error in matrix.NEGATIVE.items():
        if error == "metadata-error":
            continue
        before = opened(s, path)
        PIPELINE["rejected"](s, root / name, before)
        retained = observe(s, anchor, anchor["layout"], None, anchor["display_size"], display)
        recovery = inputs["valid/exif/o2.jpg"]
        opened(s, root / recovery["path"])
        recovered = observe(s, recovery, recovery["layout"], None, recovery["display_size"], display)
        data["rejected"].append(dict(case=name, retained=retained, recovered=recovered))
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--matrix", type=Path, required=True, help="Directory generated by photo_matrix.py")
    parser.add_argument("--screenshots", type=Path, help="New directory for selected local screenshots")
    parser.add_argument("--allow-desktop-capture", action="store_true", help="Required on an isolated Windows desktop")
    parser.add_argument("--display-profile", type=Path, help="For untagged screenshots only")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-matrix.py")
    except ValueError as error:
        parser.error(str(error))
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows captures the desktop rectangle. Supply --allow-desktop-capture on an isolated desktop.")
    if args.screenshots:
        args.screenshots.mkdir(parents=True)
    root, binary = args.matrix.resolve(), args.bin.resolve()
    result = ROOT / "target/v2-contracts/photo-matrix.json"
    with record_run(ROOT, {"photo-matrix": result}, "release" if args.release else "debug") as run:
        from PIL import ImageCms
        exe = run.watch(binary)
        fixtures = {"manifest": run.watch(root / "manifest.json")}
        display = None
        if args.display_profile:
            fixtures["display"] = run.watch(args.display_profile)
            display = ImageCms.getOpenProfile(str(args.display_profile))
        source = matrix.verify(root)
        for i, item in enumerate(source["cases"] + source["negative"]):
            if item["sha256"] is not None:
                fixtures[f"image-{i}"] = run.watch(root / item["path"])
                ensure(fixtures[f"image-{i}"] == item["sha256"], "matrix changed before display")
        with UI["IrisHarnessSession"](binary, timeout=30) as session:
            data = exercise(session, root, source, display, args.screenshots)
            UI["close_last_window"](session, "photo-matrix")
        summary = verify_observations(data, "macos" if sys.platform == "darwin" else "windows")
        matrix.inventory(root, list(matrix.cases(data["portable"], data["case_pair"])))
        run.passed("photo-matrix", dict(executable_sha256=exe, fixtures=fixtures, observations=data), exe, fixtures)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
