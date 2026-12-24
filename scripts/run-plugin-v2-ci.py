#!/usr/bin/env python3
"""Pinned CI fixture setup and real Rust/C/official/example Wasm execution."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import platform
import re
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
import zipfile

sys.dont_write_bytecode = True

from release.plugin_runtime import verify_runtime_receipt
from run_evidence import RunEvidence, file_sha256 as _file_sha256, host, record_run
from rust_tests import (LIBTEST_FORMAT, PLUGIN_SUITES, Target, configure_mpv_env, parse_workspace_test_executables,
                        passed_tests, plugin_test_args, resolve_workspace_test_executables)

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


ZIG_ORIGIN = f"https://ziglang.org/download/{ZIG_VERSION}"
ZIG_SOURCES = (ZIG_ORIGIN, "https://pkg.hexops.org/zig", ZIG_ORIGIN)
ZIG_DOWNLOAD_ATTEMPTS = len(ZIG_SOURCES)
ZIG_DOWNLOAD_RETRY_SECONDS = 10


def _is_transient_download_error(error: BaseException) -> bool:
    """DNS, connection, timeout and server-side failures. Never 4xx, size or digest errors."""
    if isinstance(error, urllib.error.HTTPError):
        return error.code in (408, 429) or error.code >= 500
    return isinstance(error, (urllib.error.URLError, http.client.HTTPException, ConnectionError, TimeoutError))


def _download_zig(archive: Path, digest: str):
    # Only transient failures advance to the next source. The project-listed
    # mirror serves the same pinned archive (ziglang.org/download/community-mirrors.txt).
    for attempt, source in enumerate(ZIG_SOURCES, start=1):
        try:
            print(f"Downloading {archive.name} from {source}", flush=True)
            _fetch_zig_archive(f"{source}/{archive.name}", archive, digest)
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
        # A socket timeout alone never fires when a server trickles bytes.
        deadline = time.monotonic() + 90
        with urllib.request.urlopen(url, timeout=30) as response, partial.open("wb") as output:
            size = 0
            while block := response.read1(1 << 20):
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"Zig archive download exceeded 90 seconds after {size} bytes")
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


def example_archives(directory: Path) -> list[Path]:
    """Use the current example manifests for CI staging, receipts and archive checks."""
    archives = []
    for manifest in sorted((ROOT / "examples/plugins").glob("*/plugin.json")):
        name = json.loads(manifest.read_text(encoding="utf-8"))["id"]
        if not re.fullmatch(r"example\.[a-z0-9-]+", name) or name != f"example.{manifest.parent.name}":
            raise ValueError(f"{manifest}: invalid example package identifier")
        archive = directory / f"{name}.irisplugin"
        if not archive.is_file():
            raise FileNotFoundError(archive)
        archives.append(archive)
    if not archives:
        raise RuntimeError("No example plugins found")
    return archives


def build_fixtures_bundle(output_dir: Path):
    """Build architecture-independent Wasm example and contract fixtures once (e.g. on Linux CI)."""
    c_guest, rust_guest = _build_examples_and_contracts(ROOT / "target/v2-ci", ROOT / "target/v2-contracts")
    examples_out = output_dir / "examples"
    contracts_out = output_dir / "contracts"
    if output_dir.exists():
        shutil.rmtree(output_dir)
    examples_out.mkdir(parents=True, exist_ok=True)
    contracts_out.mkdir(parents=True, exist_ok=True)
    for pkg in example_archives(ROOT / "target/plugin-v2/examples"):
        shutil.copy2(pkg, examples_out / pkg.name)
    shutil.copy2(c_guest, contracts_out / "contract-c.wasm")
    shutil.copy2(rust_guest, contracts_out / "iris_v2_contract_guest.wasm")


def ignored_names(label: str, listing: str) -> set[str]:
    lines = [line for line in listing.splitlines() if line]
    footer = re.fullmatch(r"(\d+) tests?, 0 benchmarks", lines[-1]) if lines else None
    names = {line.removesuffix(": test") for line in lines[:-1] if line.endswith(": test")}
    if not footer or int(footer[1]) != len(names) or len(names) != len(lines) - 1:
        raise RuntimeError(f"{label}: invalid libtest --ignored --list output: {listing[:500]!r}")
    return names


def list_ignored(bins: dict[Target, Path], env: dict[str, str]) -> dict[Target, set[str]]:
    def inventory(item):
        key, binary = item
        result = subprocess.run(
            [str(binary), "--ignored", "--list", *LIBTEST_FORMAT],
            cwd=ROOT, env=env, stdout=subprocess.PIPE, encoding="utf-8", check=True,
        )
        return key, ignored_names("/".join(key), result.stdout)

    with ThreadPoolExecutor(max_workers=4) as pool:
        return dict(pool.map(inventory, bins.items()))


# Only the exceptions need to be named. The Wasm suites account for their
# ignored cases directly from successful results, without a test-count baseline.
MANUAL_TESTS = {
    ("iris-app", "player_scoped_plugin", "real_hls_decode_through_scoped_rewritten_manifest"):
        "scripts/test-plugin-v2-playback.py --ffmpeg <ffmpeg>",
    ("iris-app", "player_scoped_plugin", "sustained_4k_scoped_transport"):
        "scripts/test-plugin-v2-transport.py --ffmpeg <ffmpeg> --ffprobe <ffprobe>",
    ("iris-core", "lib", "player::audio::tests::headless_audio_analysis_probe"):
        "IRIS_AUDIO_PROBE_FIXTURE=$PWD/target/v2-contracts/adaptive/reference.mp4 "
        "cargo test --locked -p iris-core --lib headless_audio_analysis_probe -- --ignored --nocapture "
        "(use an absolute fixture path, see docs/plugin-design-review/audio-analysis.md)",
    ("iris-core", "lib", "player::relay::tests::bench::loopback_relay_synthetic_throughput_baseline"):
        "relay benchmark",
    ("iris-plugin-host", "lib", "stream::tests::bench::loopback_relay_synthetic_throughput_baseline"):
        "relay benchmark",
    ("iris-plugin-host", "lib", "engine::tests::compare_pulley64_vs_cranelift_dispatch_and_plugins"):
        "engine benchmark",
}


def audit_ignored(
    inventory: dict[Target, set[str]], passed: dict[str, set[str]]
) -> list[dict[str, str]]:
    records = []
    missing = []
    for (crate, target), tests in sorted(inventory.items()):
        for test in sorted(tests):
            if not all(re.fullmatch(r"[\w:-]+", name) for name in (crate, target, test)):
                raise RuntimeError("Invalid ignored test identity")
            row = {"crate": crate, "target": target, "test": test}
            if crate == "iris-plugin-host" and test in passed.get(target, ()):
                row["suite"] = target
            elif manual := MANUAL_TESTS.get((crate, target, test)):
                row["manual"] = manual
            else:
                missing.append(f"  {crate}/{target} {test}")
            records.append(row)
    if missing:
        raise RuntimeError(
            "Ignored tests were not executed by any suite:\n" + "\n".join(missing)
            + "\nRun them with the required fixtures, or document a specific manual check in MANUAL_TESTS."
        )
    return records


def print_inventory(records: list[dict[str, str]]) -> None:
    n = sum("suite" in row for row in records)
    counts = f"{n} passed in plugin suites, {len(records) - n} manual (not run)."
    print(f"Workspace #[ignore]: {counts}")
    manual = [f"{r['crate']}/{r['target']} {r['test']} ({r['manual']})" for r in records if "manual" in r]
    for line in manual:
        print(f"  Manual: {line}")
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8", newline="\n") as summary:
            summary.write(f"### Workspace tests marked `#[ignore]`\n\n{counts}\n\n")
            for line in manual:
                summary.write(f"    {line}\n")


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


def iris_build_command(env: dict[str, str]) -> list[str]:
    # Desktop transfer tests use an isolated clipboard and export directory.
    # Build once so the plugin smoke test and desktop receipts identify the same binary.
    args = ["cargo", "build", "--locked", "-p", "iris"]
    if env.get("IRIS_PHOTO_DESKTOP") == "1":
        args.extend(["--features", "iris/devtools"])
    return args


def run_workspace_v2_tests(
    base_env: dict[str, str],
    c_guest: Path,
    rust_guest: Path,
    examples_dir: Path,
    *,
    official_dir: Path | None = None,
    build_iris_binary: bool = False,
    evidence: RunEvidence | None = None,
):
    bins = resolve_workspace_test_executables(base_env)
    resolved_official_dir = (ROOT / "target/plugin-v2/official") if official_dir is None else official_dir
    guides = resolved_official_dir / "iris.guides.irisplugin"
    webdav = resolved_official_dir / "iris.webdav.irisplugin"
    if not guides.is_file() or not webdav.is_file():
        raise SystemExit(f"Official packages missing in {resolved_official_dir}")

    if evidence is not None:
        examples = example_archives(examples_dir)
        fixtures = {p.name: evidence.watch(p) for p in (guides, webdav, c_guest, rust_guest, *examples)}
        # --ignored --list inspects every workspace harness, not just the five suites.
        for (crate, target), binary in sorted(bins.items()):
            if not all(re.fullmatch(r"[\w:-]+", name) for name in (crate, target)):
                raise RuntimeError("Invalid test target")
            fixtures[f"harness.{crate}.{target}"] = evidence.watch(binary)

    host_dir = ROOT / "crates/iris-plugin-host"
    common_env = dict(base_env, CARGO_MANIFEST_DIR=str(host_dir))
    contract_env = dict(common_env, IRIS_V2_C_GUEST=str(c_guest), IRIS_V2_RUST_GUEST=str(rust_guest))
    official_env = dict(common_env, IRIS_V2_GUIDES_PACKAGE=str(guides), IRIS_V2_WEBDAV_PACKAGE=str(webdav))
    examples_env = dict(common_env, IRIS_V2_EXAMPLES=str(examples_dir))

    tasks: list[tuple[str, list[str], Path, dict[str, str]]] = []
    if build_iris_binary:
        # Overlap building the non-test `iris` binary with the 5 already-compiled
        # test binaries (which never invoke Cargo and use isolated PID dirs & :0 ports).
        tasks.append(("cargo build -p iris", iris_build_command(base_env), ROOT, base_env))
    environments = {
        "lib": contract_env,
        "plugin_v2_contracts": contract_env,
        "plugin_v2_read_memory": contract_env,
        "plugin_v2_official": official_env,
        "plugin_v2_examples": examples_env,
    }
    for suite in PLUGIN_SUITES:
        cmd = [str(bins["iris-plugin-host", suite]), *plugin_test_args(suite)]
        tasks.append((suite, cmd, host_dir, environments[suite]))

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

    # Preserve original process failures first. A successful exit alone cannot
    # tell us which ignored tests ran, or even whether a filter matched.
    passed = {label: passed_tests(label, run.stdout) for label, _, run in results if label in PLUGIN_SUITES}
    records = audit_ignored(list_ignored(bins, base_env), passed)
    print_inventory(records)
    if evidence is not None:
        evidence.passed("ignored-tests", records, None, fixtures)
    return records


def verify_smoke_output(receipt: dict) -> dict[str, str]:
    """Only the runtime measurements and official identities belong in public CI artifacts."""
    verify_runtime_receipt(receipt)
    system, arch = host()
    if (set(receipt) != {"status", "protocol", "abi", "api_version", "engine", "os", "arch", "debug", "plugins"}
            or receipt["os"] != system or receipt["arch"] != {"arm64": "aarch64"}.get(arch, arch)
            or receipt["debug"] is not True or receipt["engine"] != "pulley64"
            or not re.fullmatch(r"\d+\.\d+\.\d+", receipt["api_version"])):
        raise ValueError("Unexpected plugin runtime identity")
    measurements = {"compile_ms", "cache_hit_ms", "instantiate_ms", "callback_ms"}
    for row in receipt["plugins"]:
        if (set(row) != measurements | {"plugin", "content_sha256", "wasm_bytes"}
                or type(row["wasm_bytes"]) is not int or row["wasm_bytes"] <= 0
                or any(type(row[key]) not in (int, float) or not math.isfinite(row[key]) or row[key] < 0
                       for key in measurements)):
            raise ValueError("Unexpected plugin runtime measurements")
    return {item["plugin"]: item["content_sha256"] for item in receipt["plugins"]}


def main(argv: list[str] | None = None):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--list-ignored", action="store_true",
        help="List ignored tests from this build without executing tests or building guest fixtures",
    )
    mode.add_argument(
        "--build-fixtures-only",
        type=Path,
        default=None,
        help="Build platform-independent Wasm example and contract fixtures into this directory and exit",
    )
    args = parser.parse_args(argv)
    if args.build_fixtures_only is not None:
        build_fixtures_bundle(args.build_fixtures_only)
        return

    if args.list_ignored:
        env = configure_mpv_env(os.environ.copy())
        inventory = list_ignored(resolve_workspace_test_executables(env), env)
        for (crate, target), names in sorted(inventory.items()):
            for name in sorted(names):
                print(f"{crate}/{target} {name}")
        print(f"{sum(map(len, inventory.values()))} ignored tests in {len(inventory)} targets. No tests executed.")
        return

    directory = ROOT / "target/v2-ci"
    paths = {kind: directory / f"{kind}.json" for kind in ("jit-smoke", "ignored-tests")}
    with record_run(ROOT, paths) as evidence:
        run_checks(directory, evidence)


def check_archives(iris: Path, examples: Path, official: Path, env: dict[str, str]):
    """Compare the installed host, SDK and author CLI on the same built artifacts."""
    subprocess.run(["cargo", "build", "--locked", "-p", "iris-plugin-sdk", "--example", "validate-manifest"],
                   cwd=ROOT, check=True, env=env)
    validator = cargo_target_dir(env) / "debug/examples" / ("validate-manifest" + iris.suffix)
    tool = ROOT / "scripts/iris-plugin.py"
    extract = runpy.run_path(str(tool))["extract_archive_safely"]
    cli = [sys.executable, "-X", "utf8", "-B", str(tool), "check",
           "--require-verified", "--validator", str(validator)]

    def check(path: Path, *, bundled=False, valid=True):
        flags = ["--allow-official"] if bundled else []
        with tempfile.TemporaryDirectory() as folder:
            # These are the repository's built fixtures. The SDK checks their
            # contents, while the CLI and host also validate the ZIP container.
            extract(path, Path(folder))
            for name, command in (
                ("host", [iris, "--check-plugin-archive", *flags, path]),
                ("sdk", [validator, "--dir", folder, *flags]),
                ("cli", [*cli, *flags, path]),
            ):
                result = subprocess.run(command, env=env, cwd=ROOT, capture_output=True,
                                        encoding="utf-8", timeout=60)
                if result.returncode != (0 if valid else 1):
                    raise RuntimeError(f"{path.name}: {name} exited {result.returncode}, "
                                       f"expected valid={valid}: {result.stdout} {result.stderr}")
                report = json.loads(result.stdout)
                if name == "cli":
                    if report["validation"] != ("VERIFIED" if valid else "REJECTED"):
                        raise RuntimeError(f"{path.name}: incomplete CLI validation: {report}")
                    report = report["report"]
                if report["ok"] is not valid:
                    raise RuntimeError(f"{path.name}: inconsistent {name} verdict: {report}")
        print(f"Archive {path.name}: host, SDK and CLI agree (valid={valid})", flush=True)

    for example in example_archives(examples):
        check(example)
    for package in json.loads((ROOT / "Resources/Plugins/index.json").read_text())["packages"]:
        check(official / package["file"], bundled=True)

    with tempfile.TemporaryDirectory() as folder:
        for label, plugin, changes in (
            ("content-version", "content-reader", {"api_version": "0.1.2"}),
            ("upload-grants", "content-reader", {"permissions": ["ui_sidebar", "upload_selection"]}),
            ("panel-version", "reading-layout", {"api_version": "0.1.2"}),
            ("component-opt-in", "watch-stats", {"subscribe_events": []}),
            ("component-version", "watch-stats", {"api_version": "0.1.1"}),
            ("component-overlay", "watch-stats", {"permissions": ["ui_status", "ui_sidebar"]}),
            ("playback-version", "amber-dial", {"api_version": "0.1.2"}),
            ("desk-version", "playback-desk", {"api_version": "0.1.2"}),
            ("dangling", "amber-dial", {"settings_command_id": "missing"}),
            ("permissions", "subtitle-translator", {"permissions": ["subtitle_translate", "net_http"]}),
            ("budget", "watch-stats", {"settings_command_id": "cmd0",
                                       "commands": [{"id": f"cmd{i}", "title": "Test"} for i in range(300)]}),
        ):
            bad = Path(folder) / f"{label}.irisplugin"
            with zipfile.ZipFile(examples / f"example.{plugin}.irisplugin") as source, zipfile.ZipFile(bad, "w") as out:
                for entry in source.namelist():
                    data = source.read(entry)
                    if entry == "plugin.json":
                        data = json.dumps({**json.loads(data), **changes}).encode()
                    out.writestr(entry, data)
            check(bad, valid=False)

        # The same API declaration admits a plain view, but not host playback surfaces.
        with zipfile.ZipFile(examples / "example.playback-desk.irisplugin") as source:
            for label, node, valid in (
                ("plain", {"kind": "text", "bind": "media.title"}, True),
                ("queue", {"kind": "playback_list", "id": "queue"}, False),
                ("levels", {"kind": "audio_levels", "id": "meter"}, False),
                ("timed-text", {"kind": "timed_text", "id": "words"}, False),
            ):
                archive = Path(folder) / f"scope-{label}.irisplugin"
                manifest = json.loads(source.read("plugin.json"))
                manifest.pop("locales", None)
                manifest.update(api_version="0.1.2", workbench={"view": "assets/main.json"})
                with zipfile.ZipFile(archive, "w") as out:
                    out.writestr("plugin.json", json.dumps(manifest))
                    out.writestr("assets/main.json", json.dumps({"kind": "flow", "children": [node]}))
                check(archive, valid=valid)

        # Run the same malformed component through all three author/install paths.
        view = "assets/watch-tools.json"
        with zipfile.ZipFile(examples / "example.watch-stats.irisplugin") as source:
            raw = source.read(view).decode()
            for label, replacement in (
                ("undeclared", raw.replace('"reset"', '"not_registered"')),
                ("cross-package", raw.replace('"reset"', '"other.reset"')),
                ("conflicting-type", raw.replace("watched_ms", "hud_enabled")),
                ("private-action", raw.replace("invoke_component_command", "invoke_action")),
                ("fallback", json.dumps(dict(kind="region", id="r", fallback=[json.loads(raw)]))),
            ):
                bad = Path(folder) / f"component-{label}.irisplugin"
                with zipfile.ZipFile(bad, "w") as out:
                    for entry in source.namelist():
                        out.writestr(entry, replacement.encode() if entry == view else source.read(entry))
                check(bad, valid=False)


def run_checks(directory: Path, evidence: RunEvidence):
    env = configure_mpv_env(os.environ.copy())
    prebuilt_raw = os.environ.get("IRIS_V2_PREBUILT_FIXTURES", "").strip()
    reuse_workspace_tests = os.environ.get("IRIS_V2_REUSE_WORKSPACE_TESTS", "").strip() == "1"

    # Verification runs in ROOT, but the native test processes run in the host
    # crate. Resolve the caller's inputs before changing working directories.
    verified_official_raw = env.get("IRIS_VERIFIED_OFFICIAL_PLUGINS", "").strip()
    if verified_official_raw:
        verified_official_raw = str(Path(verified_official_raw).resolve())
        env["IRIS_VERIFIED_OFFICIAL_PLUGINS"] = verified_official_raw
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

    subprocess.run(build_official_cmd, cwd=ROOT, env=env, check=True)

    iris_built = False
    examples_dir = ROOT / "target/plugin-v2/examples"
    if prebuilt_raw:
        prebuilt = Path(prebuilt_raw).resolve()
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
            evidence=evidence,
        )
        iris_built = True
    elif reuse_workspace_tests:
        c_guest, rust_guest = _build_examples_and_contracts(directory, ROOT / "target/v2-contracts")
        run_workspace_v2_tests(
            env,
            c_guest,
            rust_guest,
            examples_dir,
            official_dir=official_dir,
            build_iris_binary=True,
            evidence=evidence,
        )
        iris_built = True
    else:
        print(
            "Running standalone plugin suites without a workspace inventory. "
            "Set IRIS_V2_REUSE_WORKSPACE_TESTS=1 to audit all ignored tests.",
            flush=True,
        )
        zig = ensure_zig(directory, host_zig_target())
        for script, script_args in [
            ("build-example-plugins.py", []),
            ("test-plugin-v2.py", ["--zig", str(zig)]),
            ("test-plugin-v2-official.py", ["--no-build"]),
            ("test-plugin-v2-examples.py", ["--no-build", "--release"]),
        ]:
            subprocess.run([sys.executable, "-B", str(ROOT / "scripts" / script), *script_args], cwd=ROOT, check=True)

    if not iris_built:
        evidence.skip_inventory()
        subprocess.run(iris_build_command(env), cwd=ROOT, env=env, check=True)
    executable = cargo_target_dir(env) / "debug" / ("iris.exe" if os.name == "nt" else "iris")
    check_archives(executable, examples_dir, official_dir, env)
    executable_digest = evidence.watch(executable)
    result = subprocess.run([str(executable), "--check-plugin-runtime"], cwd=ROOT, env=env, check=True, capture_output=True, text=True, timeout=180)
    receipt = json.loads(result.stdout)
    evidence.passed("jit-smoke", receipt, executable_digest, verify_smoke_output(receipt))


if __name__ == "__main__":
    main()
