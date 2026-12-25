#!/usr/bin/env python3
"""Execute the source-built media SDK's own license/configuration APIs.

Runs on the target Windows/macOS host. Checks a synthetic AVS3 frame and switches silent AAC tracks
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


def check_avs3(command, read):
    # One 10-bit SMPTE bars frame encoded with uavs3e and remuxed to MPEG-TS.
    # Measure decoded luma so an audio-only load or parsed headers cannot pass.
    fixture = Path(__file__).resolve().with_name("fixtures") / "avs3-8k.ts"
    command("loadfile", str(fixture))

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


class MpvEvent(ctypes.Structure):
    _fields_ = [("event_id", ctypes.c_int), ("error", ctypes.c_int),
                ("reply_userdata", ctypes.c_uint64), ("data", ctypes.c_void_p)]


MPV_EVENT_NONE = 0
MPV_EVENT_COMMAND_REPLY = 5
MPV_EVENT_START_FILE = 6
MPV_EVENT_END_FILE = 7
MPV_EVENT_FILE_LOADED = 8
MPV_EVENT_AUDIO_RECONFIG = 18


def wait_for_file_loaded(next_event):
    # loadfile returns before replacement. Even the filename, aid and clocks can
    # still match the previous run of audio-switch.mka. This probe owns one
    # handle and serializes every load, including the initial AVS3 fixture.
    started = False
    deadline = time.monotonic() + 10
    while (remaining := deadline - time.monotonic()) > 0:
        event = next_event(remaining)
        if event == MPV_EVENT_NONE:
            break
        if event == MPV_EVENT_START_FILE:
            started = True
        elif started and event == MPV_EVENT_FILE_LOADED:
            return
        elif started and event == MPV_EVENT_END_FILE:
            raise RuntimeError("Media fixture ended before loading")
    raise RuntimeError("Timed out waiting for the media fixture to load")


def check_resume_clocks(read, cut, fixture):
    # The two properties are sampled separately. Compare each against its
    # own history, including the last confirmed pause, not the other clock.
    previous = {"audio-pts": cut, "time-pos": cut}
    minimum = dict.fromkeys(previous, float("inf"))
    start = time.monotonic()
    while min(previous.values()) < cut + 0.1:
        elapsed = time.monotonic() - start
        if elapsed > 10:
            raise RuntimeError(f"{fixture.name} stalled after changing speed at {previous}")
        for name, last in previous.items():
            actual = float(read(name))
            if actual < max(cut, last) - 1 / 48000:
                raise RuntimeError(f"{fixture.name} {name} went backwards at cut {cut}: {last} to {actual}")
            previous[name] = actual
            minimum[name] = min(minimum[name], actual)
        # A null AO can regress for less than 0.5 ms. Physical devices
        # may start much later, so keep sampling until audio advances.
        if elapsed > 0.001:
            time.sleep(0.0001 if previous["audio-pts"] < cut + 0.001 else 0.005)
    return {"cut": cut, "minimum": minimum}


def check_audio_switch(command, read, switch_track, extension):
    # A small local file lets the demuxer finish prefetching before the
    # decoder asks for the first packet of each newly selected track.
    fixture = Path(__file__).resolve().with_name("fixtures") / f"audio-switch.{extension}"

    def wait_for_audio(track, minimum, *, paused=False):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if (read("filename") == fixture.name and read("aid") == track
                    and read("audio-params/samplerate") == "48000"
                    and read("pause") == ("yes" if paused else "no")
                    and json.loads(read("demuxer-cache-state") or "{}").get("eof")):
                pts, position = read("audio-pts"), read("time-pos")
                # A synchronous pause can precede the play loop's time-pos
                # update. Compare settled clocks, including after each switch.
                if pts is not None and position is not None and (not paused or pts == position):
                    clocks = float(pts), float(position)
                    if min(clocks) >= minimum:
                        return max(clocks)
            time.sleep(0.02)
        state = {key: read(key) for key in ("aid", "audio-params/samplerate", "pause", "audio-pts", "time-pos")}
        raise RuntimeError(f"Audio did not become ready on track {track} at {minimum:.3f}s: {state}")

    # Exercise a non-frame-aligned cut. Truncating the fractional sample
    # index in this range used to move the clock back on successive cuts.
    command("loadfile", str(fixture), "replace", "-1", "start=3.3")
    command("set", "pause", "no")
    wait_for_audio("1", 3.4)
    command("set", "pause", "yes")
    paused = wait_for_audio("1", 0, paused=True)
    # Same AAC payload at a 1 ms container time base. Rebuilding the
    # paused queue at this cut used to accumulate ~1 ms over 100 switches.
    if extension == "mka":
        command("seek", "5.88", "absolute+exact")
        paused = wait_for_audio("1", 5.87, paused=True)
        if abs(paused - 5.88) > 1 / 48000:
            raise RuntimeError(f"Incorrect paused cut at {paused}")
    max_delta = 0.0
    switches = 0

    def check_cut(track, expected=paused):
        nonlocal max_delta
        actual = wait_for_audio(track, 0, paused=True)
        max_delta = max(max_delta, abs(actual - expected))
        if max_delta > 1 / 48000:
            raise RuntimeError(f"{fixture.name} at {read('speed')}x moved from {expected} to {actual} on track {track}")

    def alternate(count, expected=paused):
        nonlocal switches
        for index in range(count):
            track = "1" if index % 2 else "2"
            switch_track(track)
            check_cut(track, expected)
            switches += 1

    alternate(100 if extension == "mka" else 4)

    # A speed change must not reinterpret samples queued at the old speed.
    # Refill at the new speed and check both directions against the same cut.
    for speed in ("1.5", "0.85"):
        command("set", "speed", speed)
        check_cut("1")
        alternate(2)

    # With pitch correction off the resampler itself changes the time base.
    command("set", "audio-pitch-correction", "no")
    for speed in ("0.5", "0.25"):
        command("set", "speed", speed)
        check_cut("1")
        alternate(24)

    resume_clocks = []

    def resume_with_speed_change(cut):
        command("set", "speed", "4")
        check_cut("1", cut)
        command("set", "pause", "no")
        resume_clocks.append(check_resume_clocks(read, cut, fixture))
        command("set", "speed", "1")

    resume_with_speed_change(paused)
    command("set", "audio-pitch-correction", "yes")
    position = wait_for_audio("1", paused + 0.1)
    for track in ("2", "1", "2", "1"):
        command("set", "aid", track)
        position = wait_for_audio(track, position + 0.1)
    # At these MKA cuts the decoder corrects rounded timestamps in the
    # opposite direction from 5.88 s. Rebuild at 0.25x before accelerating.
    if extension == "mka":
        for cut in (3.404, 3.465):
            command("loadfile", str(fixture), "replace", "-1",
                    f"start={cut},pause=yes,speed=0.25,audio-pitch-correction=no")
            check_cut("1", cut)
            if read("audio-pitch-correction") != "no" or float(read("speed")) != 0.25:
                raise RuntimeError("Expected 0.25x with pitch correction disabled")
            alternate(24, cut)
            resume_with_speed_change(cut)

    # With pitch correction the tempo filter can change frame speed
    # without changing sample rate. Force the downstream resampler to run.
    if extension == "mka" and read("current-ao") == "null":
        command("loadfile", str(fixture), "replace", "-1",
                "start=3.3,audio-samplerate=44100,speed=0.25,audio-pitch-correction=yes")
        wait_for_audio("1", 3.4)
        if (read("audio-out-params/samplerate") != "44100" or float(read("speed")) != 0.25
                or read("audio-pitch-correction") != "yes"):
            raise RuntimeError("Expected 44.1 kHz output at 0.25x with pitch correction enabled")
        command("set", "pause", "yes")
        resume_with_speed_change(wait_for_audio("1", 0, paused=True))

    return {"paused": paused, "switches": switches, "max_delta": max_delta,
            "resumed": position, "resume_clocks": resume_clocks}


def verify_directory(directory, manifest, windows, ao="null"):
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
    mpv.mpv_command.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_char_p)]
    mpv.mpv_command_async.argtypes = [ctypes.c_void_p, ctypes.c_uint64, ctypes.POINTER(ctypes.c_char_p)]
    mpv.mpv_wait_event.argtypes = [ctypes.c_void_p, ctypes.c_double]
    mpv.mpv_wait_event.restype = ctypes.POINTER(MpvEvent)
    mpv.mpv_initialize.argtypes = [ctypes.c_void_p]
    mpv.mpv_get_property_string.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    mpv.mpv_get_property_string.restype = ctypes.c_void_p
    mpv.mpv_free.argtypes = [ctypes.c_void_p]
    mpv.mpv_terminate_destroy.argtypes = [ctypes.c_void_p]
    handle = mpv.mpv_create()
    if not handle:
        raise RuntimeError("mpv_create failed")
    try:
        for name, value in ((b"config", b"no"), (b"vo", b"null"), (b"ao", ao.encode()),
                            (b"pause", b"yes"), (b"hwdec", b"no"), (b"cache", b"yes"),
                            (b"demuxer-readahead-secs", b"20"),
                            (b"vf", b"@probe:lavfi=[signalstats]")):
            if mpv.mpv_set_option_string(handle, name, value) < 0:
                raise RuntimeError("mpv option failed: " + name.decode())
        if mpv.mpv_initialize(handle) < 0:
            raise RuntimeError("mpv_initialize failed")

        def command(*args):
            argv = (ctypes.c_char_p * (len(args) + 1))(*(s.encode() for s in args), None)
            if mpv.mpv_command(handle, argv) < 0:
                raise RuntimeError(f"mpv command failed: {args[0]}")
            if args[0] == "loadfile":
                wait_for_file_loaded(lambda timeout: mpv.mpv_wait_event(handle, timeout).contents.event_id)

        def read(name):
            value = mpv.mpv_get_property_string(handle, name.encode())
            if not value:
                return None
            try:
                return ctypes.string_at(value).decode()
            finally:
                mpv.mpv_free(value)

        def switch_track(track):
            # Only one async command is outstanding. The reply separates
            # teardown/filter-reset events from the new AO attachment.
            argv = (ctypes.c_char_p * 4)(b"set", b"aid", track.encode(), None)
            if mpv.mpv_command_async(handle, 1, argv) < 0:
                raise RuntimeError("Cannot select track " + track)
            replied = False
            deadline = time.monotonic() + 10
            while (remaining := deadline - time.monotonic()) > 0:
                event = mpv.mpv_wait_event(handle, remaining).contents
                if event.event_id == MPV_EVENT_COMMAND_REPLY:
                    if event.error < 0:
                        raise RuntimeError(f"Select track {track} failed: {event.error}")
                    replied = True
                elif replied and event.event_id == MPV_EVENT_AUDIO_RECONFIG:
                    if read("aid") == track and read("audio-params/samplerate") == "48000":
                        return
            raise RuntimeError(f"Missing audio-parameter notification for track {track}")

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
        result["avs3"] = check_avs3(command, read)
        result["audio_switch"] = {
            ext: check_audio_switch(command, read, switch_track, ext) for ext in ("m4a", "mka")
        }
        result["audio_output"] = read("current-ao")
        if result["audio_output"] != ao:
            raise RuntimeError(f"Expected audio output {ao}, got {result['audio_output']}")
    finally:
        mpv.mpv_terminate_destroy(handle)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--ao", choices=("null", "coreaudio", "wasapi"), default="null",
                        help="Audio output for the silent track-switch fixtures")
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
    result = verify_sdk(manifest, windows, prefix, args.stage_test_dir, args.ao)
    report = json.dumps(result, indent=2)
    if args.report:
        args.report.write_text(report + "\n", encoding="utf-8", newline="\n")
    else:
        print(report)


def verify_sdk(manifest, windows, prefix, stage_test_dir, ao):
    if stage_test_dir is not None:
        target_dir = stage_test_dir.resolve()
        if target_dir.exists():
            shutil.rmtree(target_dir)
        staged = stage_relocated_mac_sdk(prefix, manifest, target_dir, bind_mpv_abs_id=True)
        return verify_directory(staged, manifest, False, ao)
    directory = prefix / ("bin" if windows else "lib")
    cookie = os.add_dll_directory(str(directory)) if windows else None
    try:
        try:
            return verify_directory(directory, manifest, windows, ao)
        except OSError:
            if windows:
                raise
            with tempfile.TemporaryDirectory(prefix="iris-verify-sdk-") as tmp:
                staged = stage_relocated_mac_sdk(prefix, manifest, Path(tmp).resolve())
                return verify_directory(staged, manifest, False, ao)
    finally:
        if cookie:
            cookie.close()


if __name__ == "__main__":
    main()
