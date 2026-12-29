"""Replay two pinned author builds through existing, ignored Rust tests.

Supply the wasm_fixture and devtools desktop *test binaries*, never retail
executables. The archives are external test inputs. Their hashes identify
these samples only and do not establish authorship or product trust.
"""
import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


@dataclass(frozen=True)
class Fixture:
    plugin: str
    sha256: str
    install: str
    desktop: str


SDK = Fixture(
    "example.viewer",
    "e52fd3e4e786fe4bf85a7c240da492c86cf355b37aa20942b690414563d4a2a5",
    "install_viewer_fixture",
    "signed_viewer_fixture_reads_and_turns_one_page",
)
LEAF = Fixture(
    "studio.leaf",
    "b4500f269f4c72bcd43ecf2fa9a02472b952a8268a4044e4400196550cc3baa7",
    "install_leaf_viewer_fixture",
    "signed_leaf_viewer_fixture_reads_three_pages",
)
DESKTOP = "ui::plugins::offline::installation::tests::"


def check(path: Path, fixture: Fixture) -> None:
    if not path.is_file() or path.stat().st_size > 32 << 20:
        raise ValueError(f"{fixture.plugin}: expected a bounded archive")
    with path.open("rb") as stream:
        digest = hashlib.sha256(stream.read((32 << 20) + 1)).hexdigest()
    if digest != fixture.sha256:
        raise ValueError(f"{fixture.plugin}: wrong archive SHA-256")


def exact(binary: Path, name: str, root: Path, env: dict) -> None:
    result = subprocess.run(
        [str(binary), "--ignored", "--exact", name, "--test-threads=1", "--color=never"],
        cwd=root, env=env, capture_output=True, timeout=180,
        text=True, encoding="utf-8", errors="replace",
    )
    # libtest exits successfully even if a stale filter selected zero tests.
    lines = result.stdout.splitlines()
    if (result.returncode or "running 1 test" not in lines
            or f"test {name} ... ok" not in lines
            or not any(line.startswith("test result: ok. 1 passed; 0 failed;") for line in lines)):
        raise ValueError(f"{name}: expected one passing test\n{result.stdout}\n{result.stderr}")


def exercise(fixture: Fixture, archive: Path, host: Path, desktop: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="iris-viewer-") as directory:
        root = Path(directory).resolve()
        output = root / "fixture"
        output.mkdir(mode=0o700)
        env = {name: os.environ[name] for name in (
            "PATH", "SystemRoot", "WINDIR", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"
        ) if name in os.environ}
        env.update({name: str(root) for name in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR"
        )})
        env.update(
            IRIS_WASM_FIXTURE_DIR=str(output),
            IRIS_VIEWER_FIXTURE_PACKAGE=str(archive),
            IRIS_VIEWER_SHA256=fixture.sha256,
        )
        exact(host, fixture.install, root, env)
        signed = output / "release" / f"{fixture.plugin}-v0.0.1.irisplugin"
        check(signed, fixture)
        exact(desktop, DESKTOP + fixture.desktop, root, env)
        check(signed, fixture)
        check(archive, fixture)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk-package", type=Path, required=True)
    parser.add_argument("--leaf-package", type=Path, required=True)
    parser.add_argument("--inputs-only", action="store_true",
                        help="check both digests without signing or running either package")
    parser.add_argument("--host-test", type=Path)
    parser.add_argument("--desktop-test", type=Path)
    args = parser.parse_args()
    if args.inputs_only:
        if args.host_test or args.desktop_test:
            parser.error("--inputs-only cannot run test binaries")
    elif not (args.host_test and args.desktop_test):
        parser.error("provide both test binaries or explicitly use --inputs-only")
    try:
        pairs = [(SDK, args.sdk_package.resolve(strict=True)),
                 (LEAF, args.leaf_package.resolve(strict=True))]
        # Fail before creating either test directory if the other input is stale.
        for fixture, archive in pairs:
            check(archive, fixture)
        if not args.inputs_only:
            host = args.host_test.resolve(strict=True)
            desktop = args.desktop_test.resolve(strict=True)
            if host == desktop or not host.is_file() or not desktop.is_file():
                raise ValueError("expected two distinct test binaries")
            for fixture, archive in pairs:
                exercise(fixture, archive, host, desktop)
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"viewer replay failed: {error}\n")
    print(json.dumps({
        "archives": {fixture.plugin: fixture.sha256 for fixture, _ in pairs},
        "runtime_executed": not args.inputs_only,
        "tests_passed": 0 if args.inputs_only else 4,
    }, sort_keys=True))


if __name__ == "__main__":
    main()
