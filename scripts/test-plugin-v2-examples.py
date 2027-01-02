#!/usr/bin/env python3
"""Build and test the real protocol 2 authoring examples."""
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
    parser.add_argument("--no-build", action="store_true", help="Reuse already-built example packages in target/plugin-v2/examples")
    profile = parser.add_mutually_exclusive_group()
    profile.add_argument("--release", action="store_true", help="Run integration tests in release mode (default, avoids slow debug pulley64 execution on virtual-audio)")
    profile.add_argument("--debug", action="store_true", help="Run integration tests in debug mode instead of release")
    args = parser.parse_args()
    try:
        require_frozen_checkout(
            ROOT,
            "test-plugin-v2-examples.py",
            required=("crates/iris-plugin-host/tests/plugin_v2_examples.rs",),
            replacement="cargo test --locked -p iris-plugin-host --test bundled_runtime",
        )
    except ValueError as error:
        parser.error(str(error))
    if not args.no_build:
        subprocess.run([sys.executable, "-B", str(ROOT / "scripts/build-example-plugins.py")], cwd=ROOT, check=True)
    examples_dir = ROOT / "target/plugin-v2/examples"
    if not examples_dir.is_dir() or not any(examples_dir.glob("*.irisplugin")):
        raise SystemExit("Example packages missing; run scripts/build-example-plugins.py first or omit --no-build")
    env = configure_mpv_env(dict(os.environ, IRIS_V2_EXAMPLES=str(examples_dir)))
    if not args.debug:
        # Integration tests only need optimized pulley64 execution, not release thin-LTO or debuginfo.
        # Matches `check.yml`'s `cargo check --release` env so both share `target/release/deps`.
        env.setdefault("CARGO_PROFILE_RELEASE_LTO", "off")
        env.setdefault("CARGO_PROFILE_RELEASE_DEBUG", "0")
    run_plugin_suite("plugin_v2_examples", env, release=not args.debug)


if __name__ == "__main__":
    main()
