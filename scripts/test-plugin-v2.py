#!/usr/bin/env python3
"""Build real Rust/C guests and run the protocol-2 integration contracts."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True

from legacy_snapshot import require_frozen_checkout
from rust_tests import configure_mpv_env, run_plugin_suite

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zig", default=shutil.which("zig"), help="Zig executable (used as a freestanding C compiler)")
    args = parser.parse_args()
    if not args.zig:
        parser.error("install Zig or pass --zig; both language fixtures are required")
    try:
        require_frozen_checkout(
            ROOT,
            "test-plugin-v2.py",
            required=(
                "crates/iris-plugin-host/tests/plugin_v2_contracts.rs",
                "crates/iris-plugin-host/tests/plugin_v2_read_memory.rs",
            ),
            replacement="dev.py test plugins",
        )
    except ValueError as error:
        parser.error(str(error))
    fixtures = ROOT / "crates/iris-plugin-sdk/tests/fixtures"
    target = ROOT / "target/v2-contracts"
    target.mkdir(parents=True, exist_ok=True)
    wasm_env = os.environ.copy()
    wasm_env.pop("RUSTFLAGS", None)
    wasm_env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    subprocess.run(["cargo", "build", "--locked", "--release", "--target", "wasm32-unknown-unknown",
                    "--manifest-path", str(fixtures / "rust/Cargo.toml"),
                    "--target-dir", str(target / "rust")], cwd=ROOT, env=wasm_env, check=True)
    subprocess.run([args.zig, "cc", "-target", "wasm32-freestanding", "-O2", "-nostdlib",
                    "-Wl,--no-entry", "-Wl,--export-memory", "-Wl,-z,stack-size=65536",
                    str(fixtures / "contract.c"), "-o", str(target / "contract-c.wasm")], cwd=ROOT, check=True)
    env = configure_mpv_env(dict(os.environ))
    env["IRIS_V2_C_GUEST"] = str(target / "contract-c.wasm")
    env["IRIS_V2_RUST_GUEST"] = str(target / "rust/wasm32-unknown-unknown/release/iris_v2_contract_guest.wasm")
    for suite in ("lib", "plugin_v2_contracts", "plugin_v2_read_memory"):
        run_plugin_suite(suite, env)


if __name__ == "__main__":
    main()
