"""Check the host's graphics prerequisites independently of the Iris process.

Only absent hardware can block the desktop suites. Once the device is
available, any failure to launch, decode or capture is a test failure.
"""

import ctypes as ffi
import json
import os
from pathlib import Path
import platform
import sys


def macos():
    metal = ffi.CDLL("/System/Library/Frameworks/Metal.framework/Metal")
    metal.MTLCreateSystemDefaultDevice.restype = ffi.c_void_p
    if not metal.MTLCreateSystemDefaultDevice():
        return "no-metal-device"
    gl = ffi.CDLL("/System/Library/Frameworks/OpenGL.framework/OpenGL")
    # Check just the hardware and profile required by the CAOpenGLLayer.
    # More specific format and mpv initialization errors must fail the tests.
    attrs = (ffi.c_int * 5)(99, 0x3200, 73, 96, 0)  # 3.2 core, accelerated, allow offline
    fmt, count = ffi.c_void_p(), ffi.c_int()
    status = gl.CGLChoosePixelFormat(attrs, ffi.byref(fmt), ffi.byref(count))
    if fmt:
        gl.CGLReleasePixelFormat(fmt)
    if status == 10002 and not fmt:  # kCGLBadPixelFormat
        return "no-accelerated-opengl-3.2"
    if status:
        raise RuntimeError(f"CGLChoosePixelFormat returned {status}")
    if not fmt or not count.value:
        return "no-accelerated-opengl-3.2"
    return None


def windows():
    # D3D11CreateDevice can report the feature level without returning COM
    # objects. Check hardware only, as required by the composition worker.
    feature = ffi.c_uint()
    create = ffi.WinDLL("d3d11").D3D11CreateDevice
    create.restype = ffi.c_uint32
    status = create(None, 1, None, 0x20, None, 0, 7, None, ffi.byref(feature), None)
    if status == 0x887A0004:  # DXGI_ERROR_UNSUPPORTED
        return "no-d3d11-hardware"
    # No COM device requested: a supported configuration can return
    # S_FALSE (1) and still write the selected feature level.
    if status not in (0, 1) or not feature.value:
        raise RuntimeError(f"D3D11CreateDevice returned 0x{status:08x}")
    if feature.value < 0xB000:
        return "no-d3d11-feature-level-11"
    return None


def main():
    reason = {"darwin": macos, "win32": windows}[sys.platform]()
    machine = platform.machine()
    data = dict(os=sys.platform, arch=machine, commit=os.environ["GITHUB_SHA"],
                desktop="blocked" if reason else "eligible", reason=reason)
    output = Path("target/v2-ci/photo-desktop-environment.json")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(data))
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        print("available=" + ("false" if reason else "true"), file=out)
    if reason:
        print(f"::warning::Photo desktop checks BLOCKED ({reason}). No display results.")
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            print(f"### Photo desktop checks · {sys.platform} {machine}\n\n"
                  f"**Blocked** (`{reason}`). No window, culling or pixel checks ran. "
                  "Run the desktop suites on a machine with graphics support.", file=stream)


if __name__ == "__main__":
    main()
