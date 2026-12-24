#!/usr/bin/env python3
"""Execute the source-built media SDK's own license/configuration APIs.

Runs on the target Windows/macOS host. Decodes one local synthetic AVS3 frame
without a window, network access or user mpv configuration.
"""
import argparse
import ctypes
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time

sys.dont_write_bytecode = True


def stage_relocated_mac_sdk(prefix, manifest, stage_dir, *, bind_mpv_abs_id=False):
    spec = spec_from_file_location("iris_package", Path(__file__).with_name("package.py"))
    pkg = module_from_spec(spec)
    spec.loader.exec_module(pkg)
    arch = manifest["target"].removeprefix("macos-")
    stage_dir.mkdir(parents=True, exist_ok=True)
    for name in ("mpv", "avcodec", "avfilter", "avformat", "avutil", "swresample", "swscale"):
        alias_name = f"lib{name}.dylib"
        source = (prefix / "lib" / alias_name).resolve(strict=True)
        real_target = stage_dir / source.name
        if not real_target.exists():
            shutil.copy2(source, real_target)
            pkg.mac_dependencies(real_target, prefix, manifest, stage_dir, arch, root_source=source)
        alias = stage_dir / alias_name
        if not alias.exists():
            alias.symlink_to(source.name)
    if bind_mpv_abs_id:
        mpv_real = (stage_dir / "libmpv.dylib").resolve(strict=True)
        pkg.run(["install_name_tool", "-id", str(mpv_real), mpv_real])
    for dylib in sorted(stage_dir.glob("*.dylib")):
        if not dylib.is_symlink():
            pkg.run(["codesign", "--force", "--sign", "-", dylib])
    return stage_dir


def check_avs3(mpv, handle, read):
    # One 10-bit SMPTE bars frame encoded with uavs3e and remuxed to MPEG-TS.
    # Measure decoded luma so an audio-only load or parsed headers cannot pass.
    fixture = Path(__file__).resolve().with_name("fixtures") / "avs3-8k.ts"
    mpv.mpv_command.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_char_p)]
    command = (ctypes.c_char_p * 3)(b"loadfile", str(fixture).encode(), None)
    if mpv.mpv_command(handle, command) < 0:
        raise RuntimeError("Unable to load AVS3 fixture")

    prefix = "vf-metadata/probe/by-key/lavfi.signalstats."
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if read(prefix + "YMAX") and read("video-out-params/w"):
            break
        time.sleep(0.05)
    expected = {
        "video-format": "avs3",
        "video-out-params/w": "7680",
        "video-out-params/h": "4320",
        "video-out-params/pixelformat": "yuv420p10",
        prefix + "YMIN": "19",
        prefix + "YMAX": "964",
    }
    frame = {name: read(name) for name in expected}
    if frame != expected:
        raise RuntimeError(f"Incorrect or missing AVS3 frame: {frame}")
    return frame


def verify_directory(directory, manifest, windows):
    result = {"target": manifest["target"], "ffmpeg": {}}
    libraries = []
    for name in ("avcodec", "avfilter", "avformat", "avutil", "swresample", "swscale"):
        pattern = name + "-*.dll" if windows else "lib" + name + ".dylib"
        paths = list(directory.glob(pattern))
        if len(paths) != 1:
            raise RuntimeError("Expected exactly one native library: " + pattern)
        lib = ctypes.CDLL(str(paths[0]))
        libraries.append(lib)
        license_fn = getattr(lib, name + "_license")
        license_fn.restype = ctypes.c_char_p
        configuration_fn = getattr(lib, name + "_configuration")
        configuration_fn.restype = ctypes.c_char_p
        license_text = license_fn().decode()
        configuration = configuration_fn().decode()
        if license_text != "LGPL version 2.1 or later":
            raise RuntimeError("Unexpected runtime FFmpeg license: " + license_text)
        for required in ("--disable-gpl", "--disable-version3", "--disable-nonfree", "--enable-shared", "--disable-static", "--disable-autodetect"):
            if required not in configuration.split():
                raise RuntimeError("Missing runtime FFmpeg configuration: " + required)
        if any(flag in configuration for flag in ("--enable-gpl", "--enable-version3", "--enable-nonfree", "--enable-chromaprint", "--enable-libfftw")):
            raise RuntimeError("Disallowed runtime FFmpeg configuration")
        result["ffmpeg"][name] = {"license": license_text, "configuration": configuration}
    paths = list(directory.glob("*mpv*.dll" if windows else "libmpv.dylib"))
    if len(paths) != 1:
        raise RuntimeError("Expected exactly one libmpv library")
    mpv = ctypes.CDLL(str(paths[0]))
    mpv.mpv_create.restype = ctypes.c_void_p
    mpv.mpv_set_option_string.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p]
    mpv.mpv_initialize.argtypes = [ctypes.c_void_p]
    mpv.mpv_get_property_string.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    mpv.mpv_get_property_string.restype = ctypes.c_void_p
    mpv.mpv_free.argtypes = [ctypes.c_void_p]
    mpv.mpv_terminate_destroy.argtypes = [ctypes.c_void_p]
    handle = mpv.mpv_create()
    if not handle:
        raise RuntimeError("mpv_create failed")
    try:
        for name, value in ((b"config", b"no"), (b"vo", b"null"), (b"ao", b"null"),
                            (b"pause", b"yes"), (b"hwdec", b"no"),
                            (b"vf", b"@probe:lavfi=[signalstats]")):
            if mpv.mpv_set_option_string(handle, name, value) < 0:
                raise RuntimeError("mpv option failed: " + name.decode())
        if mpv.mpv_initialize(handle) < 0:
            raise RuntimeError("mpv_initialize failed")

        def read(name):
            value = mpv.mpv_get_property_string(handle, name.encode())
            if not value:
                return None
            try:
                return ctypes.string_at(value).decode()
            finally:
                mpv.mpv_free(value)

        for name in ("mpv-version", "mpv-configuration"):
            result[name] = read(name)
            if not result[name]:
                raise RuntimeError("mpv runtime property missing: " + name)
        configuration = result["mpv-configuration"]
        for required in ("-Dgpl=false", "-Dlibmpv=true", "-Dcplayer=false"):
            if required not in configuration:
                raise RuntimeError("Missing runtime mpv configuration: " + required)
        if windows and "-Dd3d11=enabled" not in configuration:
            raise RuntimeError("Windows libmpv lacks native D3D11")
        result["avs3"] = check_avs3(mpv, handle, read)
    finally:
        mpv.mpv_terminate_destroy(handle)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--report", type=Path, help="Write JSON separately from native library diagnostics")
    parser.add_argument(
        "--stage-test-dir",
        type=Path,
        default=None,
        help="macOS only: relocate LGPL SDK dylibs into this directory with an absolute libmpv install_name for cargo test",
    )
    args = parser.parse_args()
    sdk = args.sdk.resolve()
    manifest = json.loads((sdk / "compliance/build-manifest.json").read_text(encoding="utf-8"))
    windows = manifest["target"].startswith("windows")
    if windows != (os.name == "nt"):
        parser.error("Execute this check on the target operating system")
    prefix = sdk / "prefix"
    if windows and args.stage_test_dir is not None:
        parser.error("--stage-test-dir is only supported on macOS")
    result = verify_sdk(manifest, windows, prefix, args.stage_test_dir)
    report = json.dumps(result, indent=2)
    if args.report:
        args.report.write_text(report + "\n", encoding="utf-8", newline="\n")
    else:
        print(report)


def verify_sdk(manifest, windows, prefix, stage_test_dir):
    if stage_test_dir is not None:
        target_dir = stage_test_dir.resolve()
        if target_dir.exists():
            shutil.rmtree(target_dir)
        staged = stage_relocated_mac_sdk(prefix, manifest, target_dir, bind_mpv_abs_id=True)
        return verify_directory(staged, manifest, False)
    directory = prefix / ("bin" if windows else "lib")
    cookie = os.add_dll_directory(str(directory)) if windows else None
    try:
        try:
            return verify_directory(directory, manifest, windows)
        except OSError:
            if windows:
                raise
            with tempfile.TemporaryDirectory(prefix="iris-verify-sdk-") as tmp:
                staged = stage_relocated_mac_sdk(prefix, manifest, Path(tmp).resolve())
                return verify_directory(staged, manifest, False)
    finally:
        if cookie:
            cookie.close()


if __name__ == "__main__":
    main()
