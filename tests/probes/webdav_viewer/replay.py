"""Replay two pinned author builds through existing, ignored Rust tests.

Supply the wasm_fixture and devtools desktop *test binaries*, never retail
executables. The archives are external test inputs. Their hashes identify
these samples only and do not establish authorship or product trust.
"""
import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from legacy_snapshot import read_pinned
from rust_tests import LIBTEST_FORMAT, configure_mpv_env, successful_run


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


def check(path: Path, fixture: Fixture) -> bytes:
    try:
        return read_pinned(path.parent, path.name, fixture.sha256, 32 << 20)
    except (ValueError, OSError):
        raise ValueError(f"{fixture.plugin}: missing or changed archive") from None


def exact(binary: Path, name: str, root: Path, env: dict, *, label: str) -> None:
    try:
        result = subprocess.run(
            [str(binary), "--ignored", "--exact", name, "--test-threads=1", *LIBTEST_FORMAT],
            cwd=root, env=env, capture_output=True, timeout=180,
            text=True, encoding="utf-8", errors="replace",
        )
        # Direct binaries have no Cargo preamble. Reject stray status lines
        # before the report as well as missing, repeated or unrelated cases.
        count, body = successful_run(name, result.stdout)
        if (result.returncode or count != 1 or body != [f"test {name} ... ok"]
                or result.stdout.strip().splitlines()[0] != "running 1 test"):
            raise ValueError
    except (OSError, subprocess.TimeoutExpired, ValueError):
        # Never echo the child process's environment, output or profile paths.
        raise ValueError(f"{label}: expected one passing {name}") from None


def exercise(fixture: Fixture, archive: Path, host: Path, desktop: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="iris-viewer-") as directory:
        root = Path(directory).resolve()
        output = root / "fixture"
        output.mkdir(mode=0o700)
        env = configure_mpv_env({name: os.environ[name] for name in (
            "PATH", "SystemRoot", "WINDIR", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "MPV_LIB_DIR"
        ) if name in os.environ})
        env.update({name: str(root) for name in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR"
        )})
        env.update(
            IRIS_WASM_FIXTURE_DIR=str(output),
            IRIS_VIEWER_SHA256=fixture.sha256,
        )
        exact(
            host,
            fixture.install,
            root,
            dict(env, IRIS_VIEWER_FIXTURE_PACKAGE=str(archive)),
            label=fixture.plugin,
        )
        signed = output / "release" / f"{fixture.plugin}-v0.0.1.irisplugin"
        check(signed, fixture)
        check(archive, fixture)
        exact(desktop, DESKTOP + fixture.desktop, root, env, label=fixture.plugin)
        check(signed, fixture)
        check(archive, fixture)


def main(argv=None) -> None:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--sdk-package", type=Path, required=True)
    parser.add_argument("--leaf-package", type=Path, required=True)
    parser.add_argument("--inputs-only", action="store_true",
                        help="check both digests without signing or running either package")
    parser.add_argument("--host-test", type=Path)
    parser.add_argument("--desktop-test", type=Path)
    args = parser.parse_args(argv)
    if args.inputs_only:
        if args.host_test or args.desktop_test:
            parser.error("--inputs-only cannot run test binaries")
    elif not (args.host_test and args.desktop_test):
        parser.error("provide both test binaries or explicitly use --inputs-only")
    try:
        pairs = [(SDK, args.sdk_package.absolute()),
                 (LEAF, args.leaf_package.absolute())]
        # Fail before creating either test directory if the other input is stale.
        for fixture, archive in pairs:
            check(archive, fixture)
        if not args.inputs_only:
            host = args.host_test.resolve()
            desktop = args.desktop_test.resolve()
            if not host.is_file() or not desktop.is_file() or host.samefile(desktop):
                raise ValueError("expected two distinct test binaries")
            for fixture, archive in pairs:
                exercise(fixture, archive, host, desktop)
            for fixture, archive in pairs:
                check(archive, fixture)
    except ValueError as error:
        parser.exit(1, f"viewer replay failed: {error}\n")
    except (OSError, RuntimeError):
        parser.exit(1, "viewer replay failed: check test binaries and temporary directory\n")
    print(json.dumps({
        "archives": {fixture.plugin: fixture.sha256 for fixture, _ in pairs},
        "runtime_executed": not args.inputs_only,
        "tests_passed": 0 if args.inputs_only else 4,
    }, sort_keys=True))


if __name__ == "__main__":
    main()
