"""Check a devtools UI Gallery window and require evidence after closure.

AppKit can terminate a failed or interrupted process with status zero. The
process status alone must never count as a completed keyboard or AX check.
"""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if __package__:
    from .probe_native_window import environment
else:
    from probe_native_window import environment


class GalleryFailure(RuntimeError):
    """A bounded diagnostic without paths or child-process output."""


def _layout(diagnostics: bytes) -> str:
    # Forward only the sample geometry. System logs may contain user data.
    number = rb"-?[0-9]{1,6}\.[0-9]"
    pair = number + b"," + number
    rect = pair + b"," + pair
    pattern = (rb"^iris-ui-gallery layout: (viewport=" + pair + rb" panel=" + rect
               + rb" row=" + rect + rb" offset=" + number + rb" expected=" + number + rb")\r?$")
    match = re.search(pattern, diagnostics, re.MULTILINE)
    return " " + match[1].decode("ascii") if match else ""


def validate(status: int, output: bytes, diagnostics: bytes, *, a11y: bool) -> str:
    marker = "iris-ui-gallery: checked keyboard geometry"
    if a11y:
        marker += " accessibility"
    marker += " closed"
    for stream in (output, diagnostics):
        failed = re.search(rb"(?:iris-ui-gallery failed: step |Gallery step )([0-9]{1,3})\b", stream)
        if failed:
            raise GalleryFailure(f"Gallery failed at step {int(failed[1])} (exit {status}){_layout(diagnostics)}")
    if status or any(tag in diagnostics for tag in
                     (b"iris-ui-gallery", b"Gallery step ", b"UI Gallery did not finish", b"panicked at")):
        raise GalleryFailure(f"Gallery window failed (exit {status})")
    if output not in (marker.encode() + b"\n", marker.encode() + b"\r\n"):
        raise GalleryFailure("missing, duplicate or incorrect Gallery closure marker")
    return marker


def run(binary: Path, *, a11y: bool) -> str:
    session = {"darwin": "macos", "win32": "windows", "linux": "linux-x11"}.get(sys.platform)
    if not session:
        raise GalleryFailure("unsupported Gallery display")
    if sys.platform == "linux":
        if os.environ.get("WAYLAND_DISPLAY"):
            session = "linux-wayland"
        elif not os.environ.get("DISPLAY"):
            raise GalleryFailure("Gallery needs an active Wayland or X11 display")
    binary = binary.resolve(strict=True)
    flag = "--check-a11y" if a11y else "--check"
    with tempfile.TemporaryDirectory(prefix="iris-gallery-") as temp:
        home = Path(temp).resolve()
        result = subprocess.run(
            [binary, flag], cwd=home, env=environment(session, home, os.environ),
            stdin=subprocess.DEVNULL, capture_output=True, timeout=25,
        )
        return validate(result.returncode, result.stdout, result.stderr, a11y=a11y)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", type=Path, required=True, help="ui_gallery example built with --features devtools")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true", help="check keyboard interaction and layout")
    mode.add_argument("--check-a11y", action="store_true", help="also require a live accessibility tree")
    args = parser.parse_args(argv)
    try:
        print(run(args.bin, a11y=args.check_a11y))
    except GalleryFailure as exc:
        print(str(exc), file=sys.stderr)
        return 1
    except (OSError, RuntimeError, subprocess.SubprocessError):
        print("Gallery failed to launch, timed out or failed to close", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
