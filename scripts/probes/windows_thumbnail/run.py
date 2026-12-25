"""Build and test the x64 thumbnail probe in a new directory on Windows."""
import argparse
from contextlib import contextmanager, ExitStack
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import uuid
import winreg

HERE = Path(__file__).resolve().parent
HANDLER = "{E357FCCD-A995-4576-B01F-234630154E96}"
sys.path.insert(0, str(HERE.parents[1] / "release"))
import thumbnails


def require(ok, detail):
    if not ok:
        raise RuntimeError(detail)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def stage(sdk, runtime, out):
    manifest = json.loads((sdk / "compliance/build-manifest.json").read_text(encoding="utf-8"))
    require(manifest["target"] == "windows-x86_64", "expected Windows SDK")
    names = {}
    for pattern in ("avutil-*.dll", "avcodec-*.dll", "avformat-*.dll", "swresample-*.dll",
                    "swscale-*.dll", "libdav1d.dll", "libzlib.dll"):
        path, = runtime.glob(pattern)
        expected = manifest["files"]["bin/" + path.name]
        dest = Path(shutil.copyfile(path, out / path.name))
        require(digest(dest) == expected, "SDK/runtime mismatch: " + path.name)
        names[path.name] = expected
    return {"ffmpeg": manifest["sources"]["ffmpeg"]["release"], "libraries": names}


def exists(key, path):
    try:
        with winreg.OpenKey(key, path):
            return True
    except FileNotFoundError:
        return False


@contextmanager
def registration(out, clsid, suffix):
    com = rf"CLSID\{{{clsid}}}"
    setup = rf"Software\IrisTest-{clsid}"
    server = com + r"\InprocServer32"
    other = "{" + str(uuid.uuid4()) + "}"
    extensions = (suffix, suffix + "existing", suffix + "taken")
    keys = [ext + "\\ShellEx\\" + HANDLER for ext in extensions]

    def control(action, expected, root=out):
        result = subprocess.check_output([root / thumbnails.CONTROL, action], timeout=12, text=True)
        require(result.strip() == expected, (action, result, expected))

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Classes", 0,
                        winreg.KEY_READ | winreg.KEY_WRITE) as base, ExitStack() as cleanup:
        for key in (com, *extensions):
            require(not exists(winreg.HKEY_CLASSES_ROOT, key) and not exists(base, key), key)
        require(not exists(winreg.HKEY_CURRENT_USER, setup), setup)

        def remove(root, path):
            if exists(root, path):
                winreg.DeleteKey(root, path)

        def bind(path):
            with winreg.CreateKey(base, path) as key:
                winreg.SetValueEx(key, "", 0, winreg.REG_SZ, other)

        for ext, key in zip(extensions, keys):
            for path in (ext, ext + r"\ShellEx", key):
                cleanup.callback(remove, base, path)
        control("enable", "setup")
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, setup) as marker:
            winreg.SetValueEx(marker, "ThumbnailUninstaller", 0, winreg.REG_SZ, str(out))
        cleanup.callback(remove, winreg.HKEY_CURRENT_USER, setup)
        bind(keys[1])
        control("sync", "off")
        control("status", "off")
        cleanup.callback(subprocess.run, [out / thumbnails.CONTROL, "disable"], check=True)
        template = out / thumbnails.SERVER
        moved = template.rename(template.with_suffix(".missing"))
        try:
            failure = subprocess.run([out / thumbnails.CONTROL, "enable"], timeout=12)
            require(failure.returncode == 1 and not exists(base, com) and not exists(base, keys[0]),
                    "failed enable did not roll back")
            failure = subprocess.run([out / thumbnails.CONTROL, "prefer"], timeout=12)
            require(failure.returncode == 1 and not exists(base, com) and not exists(base, keys[0])
                    and winreg.QueryValue(base, keys[1]) == other, "failed preference did not roll back")
        finally:
            moved.rename(template)
        # All formats occupied, as in #335. Normal enable must not take
        # ownership. An explicit preference survives sync and is reversible.
        bind(keys[0])
        bind(keys[2])
        control("status", "blocked")
        control("enable", "blocked")
        control("prefer", "on")
        control("sync", "on")
        require(all(winreg.QueryValue(base, k).lower() == f"{{{clsid}}}" for k in keys),
                "explicit preference did not bind Iris")
        newer = "{" + str(uuid.uuid4()) + "}"
        with winreg.OpenKey(base, keys[2], 0, winreg.KEY_WRITE) as key:
            winreg.SetValueEx(key, "", 0, winreg.REG_SZ, newer)
        control("sync", "partial")
        control("disable", "off")
        require([winreg.QueryValue(base, k) for k in keys] == [other, other, newer],
                "disable lost the original or subsequent provider")
        require(not exists(base, com), "preference left COM server registered")
        for k in (keys[0], keys[2]):
            remove(base, k)
        control("enable", "partial")
        require(winreg.QueryValue(base, keys[1]) == other, "replaced existing handler")
        active = winreg.QueryValue(base, server)
        control("sync", "partial")
        require(winreg.QueryValue(base, server) == active, "needless rotation")
        second = out / "second"
        second.mkdir()
        shutil.copy(out / thumbnails.CONTROL, second)
        control("disable", "other", second)
        control("status", "partial")
        yield
        bind(keys[2])
        with (out / thumbnails.SERVER).open("ab") as file:
            file.write(b"test update")
        control("sync", "partial")
        require(winreg.QueryValue(base, server) != active, "old server retained")
        require(winreg.QueryValue(base, keys[2]) == other, "reclaimed binding")
        # An unrecognized binding must not block revocation elsewhere.
        with winreg.OpenKey(base, keys[1], 0, winreg.KEY_WRITE) as key:
            winreg.SetValueEx(key, "", 0, winreg.REG_BINARY, b"unknown")
        control("prefer", "partial")
        control("disable", "off")
        require(not exists(base, com) and not exists(base, keys[0]), "registration cleanup failed")
        require(winreg.QueryValue(base, keys[2]) == other, "lost third party")
        with winreg.OpenKey(base, keys[1]) as key:
            require(winreg.QueryValueEx(key, "") == (b"unknown", winreg.REG_BINARY), "lost binary binding")
    require(not any(exists(winreg.HKEY_CLASSES_ROOT, ext) for ext in extensions), "test residue")


def fixtures(out, suffix):
    def generate(name, *args):
        path = out / (name + suffix)
        subprocess.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i",
                        *args, str(path)], timeout=45, check=True)
        return path

    for name, encoder, mux, size, opts in (
        ("h264", "libx264", "mp4", "640x360", []),
        ("hevc", "libx265", "mp4", "360x640", ["-x265-params", "log-level=error:pools=1"]),
        ("av1", "libaom-av1", "matroska", "320x320", ["-cpu-used", "8"]),
        ("vp9", "libvpx-vp9", "webm", "640x360", ["-deadline", "realtime"]),
    ):
        # Red over blue makes both orientation and channel swaps observable.
        source = f"color=blue:s={size}:d=2:r=8,drawbox=w=iw:h=ih/2:color=red:t=fill"
        path = generate(name, source, "-c:v", encoder, "-threads", "1", "-g", "8", *opts, "-f", mux)
        yield path, tuple(map(int, size.split("x")))
    # Only the first frame is a keyframe. A seek without decoding forward returns black.
    yield generate("uhd", "color=blue:s=3840x2160:d=2:r=8,drawbox=w=iw:h=ih/2:color=red:t=fill,"
                   "drawbox=w=iw:h=ih:color=black:t=fill:enable='lt(t,0.5)'",
                   "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
                   "-g", "16", "-sc_threshold", "0", "-f", "mp4"), (3840, 2160)
    # DCI 4K matches decoder->max_pixels (4096x2304).
    yield generate("dci4k", "color=blue:s=4096x2160:d=2:r=8,drawbox=w=iw:h=ih/2:color=red:t=fill",
                   "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
                   "-g", "8", "-f", "mp4"), (4096, 2160)
    # Long-GOP 60fps MP4 with B-frames, AAC audio, black opening and trailing moov (#374).
    yield generate("longgop", "color=blue:s=320x180:d=30:r=60,drawbox=w=iw:h=ih/2:color=red:t=fill,"
                   "drawbox=w=iw:h=ih:color=black:t=fill:enable='lt(t,0.5)'",
                   "-f", "lavfi", "-i", "sine=f=440:d=30",
                   "-c:v", "libx264", "-threads", "1", "-preset", "superfast", "-bf", "3",
                   "-g", "250", "-sc_threshold", "0", "-c:a", "aac", "-f", "mp4"), (320, 180)
    # Extreme single-GOP MP4 where target (360 frames) exceeds the video packet cap:
    # must fall back to the latest decoded non-black frame instead of failing (#374).
    yield generate("ultragop", "color=blue:s=320x180:d=60:r=60,drawbox=w=iw:h=ih/2:color=red:t=fill,"
                   "drawbox=w=iw:h=ih:color=black:t=fill:enable='lt(t,0.5)'",
                   "-f", "lavfi", "-i", "sine=f=440:d=60",
                   "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
                   "-g", "600", "-sc_threshold", "0", "-c:a", "aac", "-f", "mp4"), (320, 180)
    yield generate("audio", "sine=d=0.5", "-c:a", "aac", "-f", "mp4"), None
    for name, data in (("broken", b"not a media file"), ("truncated", (out / ("h264" + suffix)).read_bytes()[:64]),
                       ("playlist", b"#EXTM3U\n#EXTINF:1,\nother.ts\n")):
        path = out / (name + suffix)
        path.write_bytes(data)
        yield path, None


def test(out, mode, path, dimensions, size):
    proc = subprocess.run([out / "check.exe", mode, path, str(size)], cwd=out, timeout=12,
                          stdout=subprocess.PIPE, text=True)
    require(proc.returncode in (0, 1), f"probe exited with {proc.returncode}")
    result = dict(name=path.stem, mode=mode, size=size, **json.loads(proc.stdout))
    print(json.dumps(result), flush=True)
    if dimensions:
        require(proc.returncode == 0, result)
        w, h = dimensions
        scale = min(1, min(size, 1024) / max(w, h))
        require((result["width"], result["height"]) == (round(w * scale), round(h * scale)), result)
        for key, rgb in (("top", (255, 0, 0)), ("bottom", (0, 0, 255))):
            require(max(abs(a - b) for a, b in zip(result[key], rgb, strict=True)) < 24, result)
    else:
        # A missing class, DLL or unavailable surrogate must never count as rejection.
        expected = "0x80004005" if mode == "direct" else "0x8004B200"
        require(proc.returncode == 1 and result["hr"] == expected and "width" not in result, result)
    return result


def build_probe(prefix, out, *, check_source=None):
    clsid = uuid.uuid4()
    suffix = ".iris335" + uuid.uuid4().hex
    thumbnails.windows(prefix, out, dict(os.environ), clsid=str(clsid),
                       formats=[suffix[1:] + extra for extra in ("", "existing", "taken")],
                       check_source=check_source)
    return clsid, suffix


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--runtime", type=Path, help="Iris installation with matching DLLs")
    parser.add_argument("--out", type=Path, required=True, help="new directory")
    parser.add_argument("--shell", action="store_true", help="also exercise the Shell surrogate and thumbnail cache")
    args = parser.parse_args()
    require(sys.maxsize > 2**32, "use x64 Python 3.11+")
    if args.shell:
        require(not ctypes.windll.shell32.IsUserAnAdmin(),
                "run --shell from a non-elevated terminal for per-user COM activation")
    sdk, out = args.sdk.resolve(), args.out.resolve()
    out.mkdir(parents=True)
    report = stage(sdk, args.runtime or sdk / "prefix/bin", out)
    thumbnails.check_windows_media(sdk / "prefix", out)
    clsid, suffix = build_probe(sdk / "prefix", out, check_source=HERE / "check.cpp")
    report.update(windows=platform.version(), dll_bytes=(out / thumbnails.SERVER).stat().st_size,
                  clsid=str(clsid), suffix=suffix, results=[])
    cases = list(fixtures(out, suffix))
    print(f"Temporary HKCU registration: {clsid} {suffix}", flush=True)
    with registration(out, clsid, suffix):
        for path, dims in cases:
            direct_sizes = (96, 256, 1280) if path.stem == "uhd" else ((96, 256) if dims else (256,))
            for size in direct_sizes:
                report["results"].append(test(out, "direct", path, dims, size))
            if args.shell:
                report["results"].append(test(out, "shell", path, dims, 256))
                if dims:
                    report["results"].append(test(out, "cache", path, dims, 256))
                if path.stem == "uhd":
                    # Windows 10/11 thumbcache rounds requests > 768px into the 1280px bucket.
                    report["results"].append(test(out, "shell", path, dims, 1024))
    report["registry_clean"] = True
    (out / "results.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"PASS: {len(report['results'])} checks, {report['dll_bytes']} bytes")


if __name__ == "__main__":
    main()
