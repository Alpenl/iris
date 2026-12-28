"""Build an offline toolbar action probe for plugin-ui-harness.py.

Run `python3 -B scripts/tests/toolbar_fixture.py OUTPUT_DIRECTORY` with the
wasm32-unknown-unknown Rust target installed. Pass the printed archive path
to install_dev_plugin. After invoking pick-N, wait for the first toolbar
ID to change to picked-N before invoking a different action. The action
IDs, labels and number of buttons stay fixed, including on narrow windows.
Buttons 6 and 7 share the label T06 and action pick-6. The separate status
badge reports picked-11 and has no matching toolbar action.
"""

import argparse
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import zipfile


PLUGIN_ID = "test.toolbar"


def build_toolbar_fixture(directory: Path) -> Path:
    """Build the freestanding ABI v2 guest without Cargo or a network fetch."""
    directory = Path(directory).resolve()
    directory.mkdir(parents=True, exist_ok=True)
    manifest = {
        "id": PLUGIN_ID,
        "name": "Toolbar action probe",
        "version": "0.0.1",
        "api_version": runpy.run_path(str(Path(__file__).resolve().parents[1] / "iris-plugin.py"))["PLUGIN_API_VERSION"],
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["ui_toolbar", "ui_status"],
    }
    target = directory / f"{PLUGIN_ID}.irisplugin"
    with tempfile.TemporaryDirectory(dir=directory) as scratch:
        wasm = Path(scratch) / "plugin.wasm"
        subprocess.run(
            [
                "rustc", "--edition=2024", "--target=wasm32-unknown-unknown",
                "--crate-type=cdylib", "-Copt-level=z", "-Cpanic=abort", "-Cstrip=symbols",
                str(Path(__file__).with_suffix(".rs")), "-o", str(wasm),
            ],
            check=True,
        )
        parts = {
            "plugin.json": (json.dumps(manifest, sort_keys=True, separators=(",", ":")) + "\n").encode(),
            "plugin.wasm": wasm.read_bytes(),
        }
        # Match build-example-plugins.py's deterministic, stored ZIP entries.
        staged = Path(scratch) / target.name
        with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_STORED) as archive:
            for name, data in parts.items():
                entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
                entry.create_system = 3
                entry.external_attr = 0o100644 << 16
                archive.writestr(entry, data)
        staged.replace(target)
    return target


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    print(build_toolbar_fixture(parser.parse_args().directory))
