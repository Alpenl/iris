"""Replay the notebook and highlights candidates with prebuilt Rust test binaries.

For each package supply independently reviewed SHA-256 values for the archive
and its original Wasm module. This developer exercise grants no product trust.
"""
import argparse
from dataclasses import dataclass
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import zipfile
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from legacy_snapshot import read_pinned
from run_evidence import parse_evidence_json
from rust_tests import LIBTEST_FORMAT, configure_mpv_env, successful_run

HOST = "install_learning_fixture"
DESKTOP = "ui::plugins::offline::installation::tests::learning::offline_signed_learning_panel"
PANELS = ("notebook", "highlights")


@dataclass(frozen=True)
class Candidate:
    plugin: str
    package: Path
    digest: str
    wasm_digest: str

    def original(self, path: Path) -> bytes:
        try:
            return read_pinned(path.parent, path.name, self.digest, 32 << 20)
        except (ValueError, OSError):
            raise ValueError(f"{self.plugin}: missing or changed archive") from None

    def preflight(self) -> None:
        # Inspect only the two files consumed by install_learning_fixture. The
        # Rust host still owns manifest, permissions and guest validation.
        data = self.original(self.package)
        try:
            with zipfile.ZipFile(BytesIO(data)) as archive:
                limits = {"plugin.json": 64 << 10, "plugin.wasm": 16 << 20}
                if sorted(archive.namelist()) != sorted(limits):
                    raise ValueError
                parts = {}
                for item in archive.infolist():
                    if (item.orig_filename != item.filename or item.file_size > limits[item.filename]
                            or item.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
                            or stat.S_IFMT(item.external_attr >> 16) not in (0, stat.S_IFREG)):
                        raise ValueError
                    with archive.open(item) as stream:
                        parts[item.filename] = stream.read(item.file_size + 1)
                        if len(parts[item.filename]) != item.file_size:
                            raise ValueError
                manifest = parse_evidence_json(parts["plugin.json"])
                wasm = parts["plugin.wasm"]
            if (not isinstance(manifest, dict) or manifest.get("id") != self.plugin
                    or manifest.get("version") != "0.0.1" or manifest.get("entry") != "plugin.wasm"):
                raise ValueError
        except (zipfile.BadZipFile, zlib.error, EOFError, RuntimeError, ValueError):
            raise ValueError(f"{self.plugin}: invalid candidate archive or identity") from None
        if (not wasm.startswith(b"\0asm\x01\0\0\0") or len(wasm) <= 8
                or sha256(wasm).hexdigest() != self.wasm_digest):
            raise ValueError(f"{self.plugin}: invalid Wasm or mismatched module SHA-256")


def exact(binary: Path, name: str, root: Path, env: dict) -> None:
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
        raise ValueError(f"{env['IRIS_LEARNING_ID']}: expected one passing {name}") from None


def exercise(candidate: Candidate, host: Path, desktop: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="iris-learning-") as directory:
        root = Path(directory).resolve()
        output = root / "fixture"
        output.mkdir(mode=0o700)
        env = configure_mpv_env({key: os.environ[key] for key in (
            "PATH", "SystemRoot", "WINDIR", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "MPV_LIB_DIR"
        ) if key in os.environ})
        env.update({key: str(root) for key in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR"
        )})
        env.update(IRIS_LEARNING_FIXTURE_DIR=str(output), IRIS_LEARNING_ID=candidate.plugin,
                   IRIS_LEARNING_SHA256=candidate.digest)
        exact(host, HOST, root, dict(env, IRIS_LEARNING_PACKAGE=str(candidate.package),
                                     IRIS_LEARNING_WASM_SHA256=candidate.wasm_digest))
        staged = output / "release" / f"{candidate.plugin}-v0.0.1.irisplugin"
        candidate.original(staged)
        candidate.original(candidate.package)
        exact(desktop, DESKTOP, root, env)
        candidate.original(staged)


def main(argv=None) -> None:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for panel in PANELS:
        parser.add_argument(f"--{panel}-package", type=Path, required=True)
        parser.add_argument(f"--{panel}-sha256", required=True)
        parser.add_argument(f"--{panel}-wasm-sha256", required=True)
    parser.add_argument("--inputs-only", action="store_true", help="check both inputs without execution")
    parser.add_argument("--host-test", type=Path, help="wasm_fixture test binary")
    parser.add_argument("--desktop-test", type=Path, help="iris devtools test binary")
    args = parser.parse_args(argv)
    if args.inputs_only:
        if args.host_test or args.desktop_test:
            parser.error("--inputs-only cannot run test binaries")
    elif not (args.host_test and args.desktop_test):
        parser.error("provide both test binaries or explicitly use --inputs-only")

    pairs = [Candidate("studio." + name, getattr(args, name + "_package").absolute(),
                       getattr(args, name + "_sha256").lower(), getattr(args, name + "_wasm_sha256").lower())
             for name in PANELS]
    passed = 0
    try:
        for candidate in pairs:
            candidate.preflight()
        if not args.inputs_only:
            host, desktop = args.host_test.resolve(), args.desktop_test.resolve()
            if not host.is_file() or not desktop.is_file() or host.samefile(desktop):
                raise ValueError("expected two distinct test binaries")
            for candidate in pairs:
                exercise(candidate, host, desktop)
                passed += 2
            for candidate in pairs:
                candidate.original(candidate.package)
    except ValueError as error:
        parser.exit(1, f"learning replay failed: {error}\n")
    except (OSError, RuntimeError):
        parser.exit(1, "learning replay failed: check test binaries and temporary directory\n")
    print(json.dumps({
        "archives": {c.plugin: c.digest for c in pairs},
        "modules": {c.plugin: c.wasm_digest for c in pairs},
        "runtime_executed": not args.inputs_only,
        "tests_passed": passed,
    }, sort_keys=True))


if __name__ == "__main__":
    main()
