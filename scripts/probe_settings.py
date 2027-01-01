"""Exercise settings keyboard navigation in an isolated macOS devtools window."""
import argparse
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zlib

if __package__:
    from . import acceptance_bundle
    from .probe_native_window import environment
    from .probe_profile_restart import Restart, require
else:
    import acceptance_bundle
    from probe_native_window import environment
    from probe_profile_restart import Restart, require


def validate(result, image):
    require(result.returncode == 0 and b"iris-snapshot: err" not in result.stderr
            and b"iris-next-dev:" not in result.stderr, "settings window trial failed")
    rows = [line for line in result.stdout.splitlines()
            if line.startswith((b"iris-probe:", b"iris-snapshot:"))]
    require(rows == [
        b"iris-probe: settings selected and revealed second font result",
        b"iris-probe: settings regions switched and shortcut filter toggled",
        b"iris-snapshot: ok " + os.fsencode(image),
    ], "missing, duplicate or out-of-order settings keyboard evidence")
    require(image.is_file() and image.stat().st_size <= acceptance_bundle.FILE_LIMIT,
            "missing or oversized settings screenshot")
    try:
        acceptance_bundle._png(image.read_bytes())
    except (ValueError, struct.error, zlib.error) as error:
        raise RuntimeError("invalid settings screenshot") from error


def run(binary):
    if sys.platform != "darwin":
        raise RuntimeError("the own-window PNG check needs a visible macOS desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-settings-") as directory:
        root = Path(directory).resolve()
        env = environment("macos", root, os.environ)
        fixture = Restart(binary, root, env)
        before = fixture.probe("init")
        image = root / "settings.png"
        child = dict(env, IRIS_DEV_SNAPSHOT=str(image),
                     IRIS_DEV_SNAPSHOT_PANEL="settings-navigation")
        result = subprocess.run([binary, "--dev-profile", fixture.path], cwd=root,
                                env=child, stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=45)
        for line in result.stderr.splitlines():
            if line.startswith(b"iris-snapshot: err"):
                print(line.decode(errors="replace"), file=sys.stderr)
        validate(result, image)
        after = fixture.inspect()
        require(after["revision"] == before["revision"], "navigation changed preferences")
    print("settings: keyboard navigation and search passed, preference revision unchanged")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="Iris built with iris/devtools")
    args = parser.parse_args()
    try:
        run(args.bin)
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        sys.exit(f"settings probe failed: {error}")
