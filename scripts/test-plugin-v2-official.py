#!/usr/bin/env python3
"""Exercise freshly built official Wasm packages through the real host runtime."""
import argparse
import os
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True

from legacy_snapshot import require_frozen_checkout
from rust_tests import configure_mpv_env, run_plugin_suite

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--no-build", action="store_true", help="Reuse already-built official packages in target/plugin-v2/official")
    args = parser.parse_args()
    try:
        require_frozen_checkout(
            ROOT,
            "test-plugin-v2-official.py",
            required=("crates/iris-plugin-host/tests/plugin_v2_official.rs",),
            replacement="cargo test --locked -p iris-plugin-host --test bundled_runtime",
        )
    except ValueError as error:
        parser.error(str(error))
    if not args.no_build:
        subprocess.run([sys.executable, "-B", str(ROOT / "scripts/build-official-plugins.py")], cwd=ROOT, check=True)
    guides = ROOT / "target/plugin-v2/official/iris.guides.irisplugin"
    webdav = ROOT / "target/plugin-v2/official/iris.webdav.irisplugin"
    if not guides.is_file() or not webdav.is_file():
        raise SystemExit("Official packages missing; run scripts/build-official-plugins.py first or omit --no-build")
    env = configure_mpv_env(os.environ.copy())
    env["IRIS_V2_GUIDES_PACKAGE"] = str(guides)
    env["IRIS_V2_WEBDAV_PACKAGE"] = str(webdav)
    run_plugin_suite("plugin_v2_official", env)


if __name__ == "__main__":
    main()
