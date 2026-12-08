#!/usr/bin/env python3
"""Pinned CI fixture setup and real Rust/C/official/example Wasm execution."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request
import zipfile

sys.dont_write_bytecode = True
if not __debug__:
    raise RuntimeError("Optimization (-O / PYTHONOPTIMIZE) disables plugin v2 CI checks")

ROOT = Path(__file__).resolve().parents[1]
ZIG_VERSION = "0.14.1"
# Official https://ziglang.org/download/index.json, version 0.14.1.
ZIG = {
    "x86_64-linux": ("tar.xz", "24aeeec8af16c381934a6cd7d95c807a8cb2cf7df9fa40d359aa884195c4716c"),
    "x86_64-windows": ("zip", "554f5378228923ffd558eac35e21af020c73789d87afeabf4bfd16f2e6feed2c"),
    "x86_64-macos": ("tar.xz", "b0f8bdfb9035783db58dd6c19d7dea89892acc3814421853e5752fe4573e5f43"),
    "aarch64-macos": ("tar.xz", "39f3dc5e79c22088ce878edc821dedb4ca5a1cd9f5ef915e9b3cc3053e8faefa"),
}


def cargo_target_dir(env: dict[str, str] | None = None) -> Path:
    source = os.environ if env is None else env
    raw = source.get("CARGO_TARGET_DIR", "").strip()
    if not raw:
        return ROOT / "target"
    path = Path(raw)
    return path if path.is_absolute() else (ROOT / path)


def configure_mpv_env(env: dict[str, str], windows: bool | None = None) -> dict[str, str]:
    is_windows = (os.name == "nt") if windows is None else windows
    if is_windows:
        if "MPV_LIB_DIR" not in env or not env["MPV_LIB_DIR"].strip():
            env["MPV_LIB_DIR"] = str(ROOT / "target/deps/mpv")
        mpv_dir = Path(env["MPV_LIB_DIR"])
        path_entries = [str(mpv_dir)]
        sibling_bin = mpv_dir.parent / "bin"
        if mpv_dir.name.lower() == "lib" and sibling_bin.is_dir():
            path_entries.insert(0, str(sibling_bin))
        env["PATH"] = os.pathsep.join([*path_entries, env.get("PATH", "")])
    return env


def _file_sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _zig_binary_valid(zig: Path) -> bool:
    if not zig.is_file():
        return False
    try:
        completed = subprocess.run(
            [str(zig), "version"],
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
    except OSError:
        return False
    return completed.returncode == 0 and completed.stdout.strip() == ZIG_VERSION


def _zig_matches_verified_archive(zig: Path, archive: Path, extension: str, member_name: str) -> bool:
    """Verify on-disk `zig` bytes match the exact member inside an already SHA-256-verified archive."""
    if not zig.is_file():
        return False
    try:
        actual = _file_sha256(zig)
        if extension == "zip":
            with zipfile.ZipFile(archive) as source, source.open(member_name) as member:
                expected = hashlib.file_digest(member, "sha256").hexdigest()
            return actual == expected
        with tarfile.open(os.fspath(archive), "r|*") as source:
            for entry in source:
                normalized = entry.name[2:] if entry.name.startswith("./") else entry.name
                if normalized != member_name:
                    continue
                member = source.extractfile(entry)
                if member is None:
                    return False
                with member:
                    expected = hashlib.file_digest(member, "sha256").hexdigest()
                return actual == expected
        return False
    except (KeyError, zipfile.BadZipFile, tarfile.TarError, EOFError, OSError):
        return False


ZIG_DOWNLOAD_ATTEMPTS = 3
ZIG_DOWNLOAD_RETRY_SECONDS = 10


def _is_transient_download_error(error: BaseException) -> bool:
    """DNS, connection, timeout and server-side failures. Never 4xx, size or digest errors."""
    if isinstance(error, urllib.error.HTTPError):
        return error.code in (408, 429) or error.code >= 500
    return isinstance(error, (urllib.error.URLError, http.client.HTTPException, ConnectionError, TimeoutError))


def _download_zig(archive: Path, digest: str):
    url = f"https://ziglang.org/download/{ZIG_VERSION}/{archive.name}"
    for attempt in range(1, ZIG_DOWNLOAD_ATTEMPTS + 1):
        try:
            _fetch_zig_archive(url, archive, digest)
            return
        except Exception as error:
            if attempt == ZIG_DOWNLOAD_ATTEMPTS or not _is_transient_download_error(error):
                raise
            delay = ZIG_DOWNLOAD_RETRY_SECONDS * attempt
            print(f"Zig download attempt {attempt}/{ZIG_DOWNLOAD_ATTEMPTS} failed: {error}; retrying in {delay}s",
                  file=sys.stderr, flush=True)
            time.sleep(delay)


def _fetch_zig_archive(url: str, archive: Path, digest: str):
    partial = archive.with_suffix(archive.suffix + ".part")
    partial.unlink(missing_ok=True)
    try:
        with urllib.request.urlopen(url, timeout=60) as response, partial.open("wb") as output:
            size = 0
            while block := response.read(1 << 20):
                size += len(block)
                if size > 100 << 20:
                    raise RuntimeError("Zig archive exceeds pinned distribution bounds")
                output.write(block)
        actual = _file_sha256(partial)
        if actual != digest:
            raise RuntimeError(f"Zig archive SHA-256 mismatch: {actual} != {digest}")
        partial.replace(archive)
    except BaseException:
        partial.unlink(missing_ok=True)
        raise


def ensure_zig(directory: Path, target: str) -> Path:
    extension, digest = ZIG[target]
    directory.mkdir(parents=True, exist_ok=True)
    name = f"zig-{target}-{ZIG_VERSION}"
    extracted = directory / name
    zig_name = "zig.exe" if target.endswith("-windows") else "zig"
    zig = extracted / zig_name
    archive = directory / f"{name}.{extension}"

    # Verify the pinned archive SHA-256 once, and verify cached zig bytes BEFORE executing zig.
    archive_digest_ok = archive.is_file() and _file_sha256(archive) == digest
    if (
        archive_digest_ok
        and _zig_matches_verified_archive(zig, archive, extension, f"{name}/{zig_name}")
        and _zig_binary_valid(zig)
    ):
        return zig

    if not archive_digest_ok:
        archive.unlink(missing_ok=True)
        _download_zig(archive, digest)

    if extracted.exists():
        shutil.rmtree(extracted)
    try:
        if extension == "zip":
            with zipfile.ZipFile(archive) as source:
                source.extractall(directory)
        else:
            with tarfile.open(os.fspath(archive)) as source:
                source.extractall(directory, filter="data")
    except (zipfile.BadZipFile, tarfile.TarError, EOFError, OSError):
        archive.unlink(missing_ok=True)
        if extracted.exists():
            shutil.rmtree(extracted)
        _download_zig(archive, digest)
        if extension == "zip":
            with zipfile.ZipFile(archive) as source:
                source.extractall(directory)
        else:
            with tarfile.open(os.fspath(archive)) as source:
                source.extractall(directory, filter="data")

    if not _zig_binary_valid(zig):
        raise RuntimeError(f"Extracted Zig executable failed validation: {zig}")
    return zig


def verify_runtime_receipt(receipt: dict):
    identities = [row.get("plugin") for row in receipt.get("plugins", [])]
    if (
        receipt.get("status") != "ok"
        or receipt.get("protocol") != 2
        or receipt.get("abi") != 2
        or sorted(identities) != ["iris.guides", "iris.webdav"]
    ):
        raise RuntimeError(f"Plugin runtime smoke test failed: {receipt!r}")


REQUIRED_WORKSPACE_TEST_BINS = (
    "lib",
    "plugin_v2_contracts",
    "plugin_v2_read_memory",
    "plugin_v2_official",
    "plugin_v2_examples",
)


def host_zig_target() -> str:
    arch = "aarch64" if platform.machine().lower() in ("arm64", "aarch64") else "x86_64"
    if os.name == "nt":
        return f"{arch}-windows"
    if sys.platform.startswith("linux"):
        return f"{arch}-linux"
    return f"{arch}-macos"


def _build_rust_contract_guest(target: Path) -> Path:
    fixtures = ROOT / "crates/iris-plugin-sdk/tests/fixtures"
    target.mkdir(parents=True, exist_ok=True)
    wasm_env = os.environ.copy()
    wasm_env.pop("RUSTFLAGS", None)
    wasm_env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    subprocess.run(
        [
            "cargo", "build", "--locked", "--release", "--target", "wasm32-unknown-unknown",
            "--manifest-path", str(fixtures / "rust/Cargo.toml"),
            "--target-dir", str(target / "rust"),
        ],
        cwd=ROOT,
        env=wasm_env,
        check=True,
    )
    return target / "rust/wasm32-unknown-unknown/release/iris_v2_contract_guest.wasm"


def _build_c_contract_guest(zig: Path, target: Path) -> Path:
    fixtures = ROOT / "crates/iris-plugin-sdk/tests/fixtures"
    target.mkdir(parents=True, exist_ok=True)
    c_guest = target / "contract-c.wasm"
    subprocess.run(
        [
            str(zig), "cc", "-target", "wasm32-freestanding", "-O2", "-nostdlib",
            "-Wl,--no-entry", "-Wl,--export-memory", "-Wl,-z,stack-size=65536",
            str(fixtures / "contract.c"), "-o", str(c_guest),
        ],
        cwd=ROOT,
        check=True,
    )
    return c_guest


def build_contract_guests(zig: Path, target: Path) -> tuple[Path, Path]:
    with ThreadPoolExecutor(max_workers=2) as pool:
        c_fut = pool.submit(_build_c_contract_guest, zig, target)
        rust_fut = pool.submit(_build_rust_contract_guest, target)
        return c_fut.result(), rust_fut.result()


def _build_examples_and_contracts(zig_dir: Path, contracts_dir: Path) -> tuple[Path, Path]:
    # Pre-warm rustup serially so concurrent cargo builds never race installing rust-toolchain.toml components.
    subprocess.run(["cargo", "--version"], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)

    def _zig_and_c() -> Path:
        zig = ensure_zig(zig_dir, host_zig_target())
        return _build_c_contract_guest(zig, contracts_dir)

    def _examples() -> None:
        subprocess.run(
            [sys.executable, "-B", str(ROOT / "scripts/build-example-plugins.py")],
            cwd=ROOT,
            check=True,
        )

    with ThreadPoolExecutor(max_workers=3) as pool:
        c_fut = pool.submit(_zig_and_c)
        ex_fut = pool.submit(_examples)
        rust_fut = pool.submit(_build_rust_contract_guest, contracts_dir)
        ex_fut.result()
        return c_fut.result(), rust_fut.result()


def build_fixtures_bundle(output_dir: Path):
    """Build architecture-independent Wasm example and contract fixtures once (e.g. on Linux CI)."""
    c_guest, rust_guest = _build_examples_and_contracts(ROOT / "target/v2-ci", ROOT / "target/v2-contracts")
    examples_out = output_dir / "examples"
    contracts_out = output_dir / "contracts"
    if output_dir.exists():
        shutil.rmtree(output_dir)
    examples_out.mkdir(parents=True, exist_ok=True)
    contracts_out.mkdir(parents=True, exist_ok=True)
    built_examples = sorted((ROOT / "target/plugin-v2/examples").glob("*.irisplugin"))
    if not built_examples:
        raise RuntimeError("No built example packages found in target/plugin-v2/examples")
    for pkg in built_examples:
        shutil.copy2(pkg, examples_out / pkg.name)
    shutil.copy2(c_guest, contracts_out / "contract-c.wasm")
    shutil.copy2(rust_guest, contracts_out / "iris_v2_contract_guest.wasm")


def parse_workspace_test_executables(json_lines: str) -> dict[str, Path]:
    """Extract compiled `iris-plugin-host` test executable paths from Cargo `--message-format=json`."""
    found: dict[str, Path] = {}
    for line in json_lines.splitlines():
        if not line.startswith("{"):
            continue
        msg = json.loads(line)
        if msg.get("reason") != "compiler-artifact":
            continue
        executable = msg.get("executable")
        if not executable:
            continue
        manifest = str(msg.get("manifest_path", "")).replace("\\", "/")
        if not manifest.endswith("/crates/iris-plugin-host/Cargo.toml"):
            continue
        target = msg.get("target") or {}
        kinds = set(target.get("kind") or ())
        name = str(target.get("name", ""))
        profile = msg.get("profile") or {}
        if "lib" in kinds and profile.get("test") is True:
            found["lib"] = Path(executable)
        elif "test" in kinds and name in REQUIRED_WORKSPACE_TEST_BINS:
            found[name] = Path(executable)
    missing = [name for name in REQUIRED_WORKSPACE_TEST_BINS if name not in found]
    if missing:
        raise RuntimeError(f"Missing compiled iris-plugin-host test executables: {', '.join(missing)}")
    return found


def resolve_workspace_test_executables(env: dict[str, str]) -> dict[str, Path]:
    result = subprocess.run(
        ["cargo", "test", "--locked", "--workspace", "--no-run", "--message-format=json"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    return parse_workspace_test_executables(result.stdout)


def _run_buffered_command(
    label: str,
    cmd: list[str],
    cwd: Path,
    env: dict[str, str],
) -> tuple[str, list[str], subprocess.CompletedProcess[str]]:
    completed = subprocess.run(
        cmd,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    return label, cmd, completed


def run_workspace_v2_tests(
    base_env: dict[str, str],
    c_guest: Path,
    rust_guest: Path,
    examples_dir: Path,
    *,
    official_dir: Path | None = None,
    build_iris_binary: bool = False,
):
    bins = resolve_workspace_test_executables(base_env)
    resolved_official_dir = (ROOT / "target/plugin-v2/official") if official_dir is None else official_dir
    guides = resolved_official_dir / "iris.guides.irisplugin"
    webdav = resolved_official_dir / "iris.webdav.irisplugin"
    if not guides.is_file() or not webdav.is_file():
        raise SystemExit(f"Official packages missing in {resolved_official_dir}")

    host_dir = ROOT / "crates/iris-plugin-host"
    common_env = dict(base_env, CARGO_MANIFEST_DIR=str(host_dir))
    contract_env = dict(common_env, IRIS_V2_C_GUEST=str(c_guest), IRIS_V2_RUST_GUEST=str(rust_guest))
    official_env = dict(common_env, IRIS_V2_GUIDES_PACKAGE=str(guides), IRIS_V2_WEBDAV_PACKAGE=str(webdav))
    examples_env = dict(common_env, IRIS_V2_EXAMPLES=str(examples_dir))

    tasks: list[tuple[str, list[str], Path, dict[str, str]]] = []
    if build_iris_binary:
        # Overlap building the non-test `iris` binary with the 5 already-compiled
        # test binaries (which never invoke Cargo and use isolated PID dirs & :0 ports).
        tasks.append(("cargo build -p iris", ["cargo", "build", "--locked", "-p", "iris"], ROOT, base_env))
    tasks.extend([
        ("lib::guest_contracts", [str(bins["lib"]), "tests::guest_contracts::", "--ignored", "--nocapture"], host_dir, contract_env),
        ("plugin_v2_contracts", [str(bins["plugin_v2_contracts"]), "--include-ignored", "--test-threads=1", "--nocapture"], host_dir, contract_env),
        ("plugin_v2_read_memory", [str(bins["plugin_v2_read_memory"]), "--include-ignored", "--test-threads=1", "--nocapture"], host_dir, contract_env),
        ("plugin_v2_official", [str(bins["plugin_v2_official"]), "--ignored", "--test-threads=1", "--nocapture"], host_dir, official_env),
        ("plugin_v2_examples", [str(bins["plugin_v2_examples"]), "--ignored", "--nocapture"], host_dir, examples_env),
    ])

    workers = min(len(tasks), max(2, os.cpu_count() or 4))
    with ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(_run_buffered_command, label, cmd, cwd, run_env) for label, cmd, cwd, run_env in tasks]
        results = [fut.result() for fut in futures]

    failed: tuple[list[str], subprocess.CompletedProcess[str]] | None = None
    for label, cmd, completed in results:
        print(f"=== {label} (exit={completed.returncode}) ===", flush=True)
        if completed.stdout:
            print(completed.stdout, end="" if completed.stdout.endswith("\n") else "\n", flush=True)
        if completed.returncode != 0 and failed is None:
            failed = (cmd, completed)
    if failed is not None:
        cmd, completed = failed
        raise subprocess.CalledProcessError(completed.returncode, cmd, output=completed.stdout)


def main(argv: list[str] | None = None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--build-fixtures-only",
        type=Path,
        default=None,
        help="Build platform-independent Wasm example and contract fixtures into this directory and exit",
    )
    args = parser.parse_args(argv)
    if args.build_fixtures_only is not None:
        build_fixtures_bundle(args.build_fixtures_only)
        return

    directory = ROOT / "target/v2-ci"
    directory.mkdir(parents=True, exist_ok=True)
    prebuilt_raw = os.environ.get("IRIS_V2_PREBUILT_FIXTURES", "").strip()
    reuse_workspace_tests = os.environ.get("IRIS_V2_REUSE_WORKSPACE_TESTS", "").strip() == "1"
    env = configure_mpv_env(os.environ.copy())

    verified_official_raw = os.environ.get("IRIS_VERIFIED_OFFICIAL_PLUGINS", "").strip()
    skip_native_official = os.environ.get("IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD", "").strip() == "1"
    build_official_cmd = [
        sys.executable,
        "-B",
        str(ROOT / "scripts/build-official-plugins.py"),
        "--verify-embedded",
    ]
    if skip_native_official:
        if not verified_official_raw or not (prebuilt_raw or reuse_workspace_tests):
            raise SystemExit(
                "IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD=1 requires IRIS_VERIFIED_OFFICIAL_PLUGINS "
                "and workspace-test reuse or prebuilt fixtures"
            )
        build_official_cmd.append("--no-build")
        official_dir = Path(verified_official_raw)
    else:
        official_dir = ROOT / "target/plugin-v2/official"

    subprocess.run(build_official_cmd, cwd=ROOT, check=True)

    iris_built = False
    if prebuilt_raw:
        prebuilt = Path(prebuilt_raw)
        examples_dir = prebuilt / "examples"
        c_guest = prebuilt / "contracts/contract-c.wasm"
        rust_guest = prebuilt / "contracts/iris_v2_contract_guest.wasm"
        if not examples_dir.is_dir() or not any(examples_dir.glob("*.irisplugin")):
            raise SystemExit(f"Prebuilt example fixtures missing in {examples_dir}")
        if not c_guest.is_file() or not rust_guest.is_file():
            raise SystemExit(f"Prebuilt contract Wasm fixtures missing in {prebuilt / 'contracts'}")
        run_workspace_v2_tests(
            env,
            c_guest,
            rust_guest,
            examples_dir,
            official_dir=official_dir,
            build_iris_binary=True,
        )
        iris_built = True
    elif reuse_workspace_tests:
        c_guest, rust_guest = _build_examples_and_contracts(directory, ROOT / "target/v2-contracts")
        run_workspace_v2_tests(
            env,
            c_guest,
            rust_guest,
            ROOT / "target/plugin-v2/examples",
            official_dir=official_dir,
            build_iris_binary=True,
        )
        iris_built = True
    else:
        zig = ensure_zig(directory, host_zig_target())
        for script, script_args in [
            ("build-example-plugins.py", []),
            ("test-plugin-v2.py", ["--zig", str(zig)]),
            ("test-plugin-v2-official.py", ["--no-build"]),
            ("test-plugin-v2-examples.py", ["--no-build", "--release"]),
        ]:
            subprocess.run([sys.executable, "-B", str(ROOT / "scripts" / script), *script_args], cwd=ROOT, check=True)

    if not iris_built:
        subprocess.run(["cargo", "build", "--locked", "-p", "iris"], cwd=ROOT, env=env, check=True)
    executable = cargo_target_dir(env) / "debug" / ("iris.exe" if os.name == "nt" else "iris")
    result = subprocess.run([str(executable), "--check-plugin-runtime"], cwd=ROOT, env=env, check=True, capture_output=True, text=True, timeout=180)
    receipt = json.loads(result.stdout)
    verify_runtime_receipt(receipt)
    (directory / "jit-smoke.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
