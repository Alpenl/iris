#!/usr/bin/env python3
"""Deterministic standalone Wasm plugin packager (.irisplugin archive).

Works with Python 3.10+ without third-party dependencies. Validates Cargo.toml
and plugin.json version/ABI alignment, applies path-prefix remapping for
reproducible Wasm output, and writes optional versioned copies + SHA256SUMS.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

PLUGIN_DIR = Path(__file__).resolve().parent


def load_cargo_package_meta(cargo_toml: Path) -> tuple[str, str]:
    text = cargo_toml.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        pkg = data["package"]
        return str(pkg["name"]), str(pkg["version"])
    except ModuleNotFoundError:
        in_pkg = False
        name = ""
        version = ""
        for raw_line in text.splitlines():
            line = raw_line.split("#", 1)[0].strip()
            if not line:
                continue
            if line.startswith("["):
                in_pkg = line == "[package]"
                continue
            if in_pkg:
                m_name = re.match(r'^name\s*=\s*"([^"]+)"$', line)
                if m_name:
                    name = m_name.group(1)
                m_ver = re.match(r'^version\s*=\s*"([^"]+)"$', line)
                if m_ver:
                    version = m_ver.group(1)
        if not name or not version:
            raise RuntimeError(f"Failed to parse [package] name/version from {cargo_toml}")
        return name, version


def sha256_file(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def build_remap_rustflags(env: dict[str, str]) -> str:
    mappings: list[tuple[Path, str]] = [(PLUGIN_DIR, "/plugin")]
    cargo_home = Path(env.get("CARGO_HOME", str(Path.home() / ".cargo"))).resolve()
    mappings.append((cargo_home, "/cargo"))
    reg_src = cargo_home / "registry" / "src"
    if reg_src.is_dir():
        for child in sorted(reg_src.iterdir()):
            if child.is_dir():
                mappings.append((child, "/cargo/deps"))
    git_checkouts = cargo_home / "git" / "checkouts"
    if git_checkouts.is_dir():
        mappings.append((git_checkouts, "/cargo/git"))
    rustup_home = Path(env.get("RUSTUP_HOME", str(Path.home() / ".rustup"))).resolve()
    mappings.append((rustup_home, "/rustup"))
    try:
        sysroot = subprocess.check_output(
            ["rustc", "--print", "sysroot"],
            cwd=PLUGIN_DIR,
            env=env,
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        if sysroot:
            mappings.append((Path(sysroot).resolve(), "/rustup-sysroot"))
    except (OSError, subprocess.SubprocessError):
        pass

    flags: list[str] = []
    seen: set[str] = set()
    for prefix, replacement in mappings:
        for form in (str(prefix), prefix.as_posix()):
            flag = f"--remap-path-prefix={form}={replacement}"
            if flag not in seen:
                seen.add(flag)
                flags.append(flag)
    return "\x1f".join(flags)


def compile_wasm(
    target_dir: Path,
    wasm_filename: str,
    *,
    locked: bool,
    offline: bool,
    allow_older_rustc: bool,
    toolchain: str,
) -> bytes:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env.pop("RUSTFLAGS", None)
    if toolchain:
        env["RUSTUP_TOOLCHAIN"] = toolchain
    env["CARGO_ENCODED_RUSTFLAGS"] = build_remap_rustflags(env)
    env["CARGO_PROFILE_RELEASE_DEBUG"] = "0"
    env["CARGO_PROFILE_RELEASE_STRIP"] = "debuginfo"

    cmd = ["cargo", "build"]
    if locked:
        cmd.append("--locked")
    if offline:
        cmd.append("--offline")
    if allow_older_rustc:
        cmd.append("--ignore-rust-version")
    cmd.extend(["--release", "--target", "wasm32-unknown-unknown"])
    subprocess.run(cmd, cwd=PLUGIN_DIR, env=env, check=True)

    wasm_path = target_dir / "wasm32-unknown-unknown" / "release" / wasm_filename
    if not wasm_path.is_file():
        raise FileNotFoundError(
            f"Missing compiled Wasm module at {wasm_path} "
            "(hint: run `rustup target add wasm32-unknown-unknown`)"
        )
    return wasm_path.read_bytes()


def write_irisplugin_archive(archive_path: Path, manifest: dict, wasm_bytes: bytes) -> None:
    canonical_manifest = (
        json.dumps(manifest, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n"
    ).encode("utf-8")
    parts = {
        "plugin.json": canonical_manifest,
        "plugin.wasm": wasm_bytes,
    }
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_STORED) as zf:
        for name, data in sorted(parts.items()):
            info = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            zf.writestr(info, data)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        type=Path,
        default=PLUGIN_DIR / "dist",
        help="Output directory for .irisplugin package(s)",
    )
    parser.add_argument(
        "--no-build",
        action="store_true",
        help="Package an already-built wasm32 release binary without running cargo",
    )
    parser.add_argument(
        "--locked",
        action="store_true",
        help="Require Cargo.lock to remain unchanged (--locked)",
    )
    parser.add_argument(
        "--offline",
        action="store_true",
        help="Run cargo in offline mode (--offline)",
    )
    parser.add_argument(
        "--allow-older-rustc",
        action="store_true",
        help="Pass --ignore-rust-version to cargo for local toolchains older than MSRV",
    )
    parser.add_argument(
        "--toolchain",
        default=os.environ.get("RUSTUP_TOOLCHAIN", ""),
        help="Optional rustup toolchain override",
    )
    parser.add_argument(
        "--verify-reproducible",
        action="store_true",
        help="Compile twice in clean target directories and assert identical archive SHA-256",
    )
    parser.add_argument(
        "--versioned-copy",
        action="store_true",
        help="Also emit <id>-v<version>.irisplugin and SHA256SUMS for GitHub Releases",
    )
    parser.add_argument(
        "--manifest-only-check",
        action="store_true",
        help="Validate Cargo.toml and plugin.json alignment without building Wasm",
    )
    args = parser.parse_args()

    crate_name, cargo_version = load_cargo_package_meta(PLUGIN_DIR / "Cargo.toml")
    manifest = json.loads((PLUGIN_DIR / "plugin.json").read_text(encoding="utf-8"))

    plugin_id = str(manifest.get("id", ""))
    semver_pattern = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
    for field in ("version", "api_version"):
        if not re.fullmatch(semver_pattern, str(manifest.get(field, ""))):
            raise ValueError(f"{field} must be a strict three-part semantic version")
    plugin_version = str(manifest.get("version", ""))
    if not plugin_id or plugin_id.startswith("iris."):
        raise AssertionError(f"Invalid community plugin id {plugin_id!r} (iris.* is reserved)")
    if manifest.get("protocol") != 2 or manifest.get("abi") != 2:
        raise AssertionError("plugin.json must target protocol=2 and abi=2")
    if manifest.get("entry") != "plugin.wasm":
        raise AssertionError("plugin.json entry must be 'plugin.wasm'")
    if plugin_version != cargo_version:
        raise AssertionError(
            f"Version mismatch: plugin.json has {plugin_version!r}, Cargo.toml has {cargo_version!r}"
        )

    if args.manifest_only_check:
        print(f"Manifest OK: {plugin_id} v{plugin_version} ({crate_name})")
        return 0

    wasm_filename = crate_name.replace("-", "_") + ".wasm"
    default_target = Path(os.environ.get("CARGO_TARGET_DIR", str(PLUGIN_DIR / "target"))).resolve()

    if args.no_build:
        wasm_path = default_target / "wasm32-unknown-unknown" / "release" / wasm_filename
        if not wasm_path.is_file():
            raise FileNotFoundError(f"Missing prebuilt Wasm binary at {wasm_path}")
        wasm_bytes = wasm_path.read_bytes()
    elif args.verify_reproducible:
        with tempfile.TemporaryDirectory(prefix="irisplugin-repro-") as tmp_root:
            tmp = Path(tmp_root)
            wasm_a = compile_wasm(
                tmp / "target-a",
                wasm_filename,
                locked=args.locked,
                offline=args.offline,
                allow_older_rustc=args.allow_older_rustc,
                toolchain=args.toolchain,
            )
            wasm_b = compile_wasm(
                tmp / "target-b",
                wasm_filename,
                locked=args.locked,
                offline=args.offline,
                allow_older_rustc=args.allow_older_rustc,
                toolchain=args.toolchain,
            )
            pkg_a = tmp / "a.irisplugin"
            pkg_b = tmp / "b.irisplugin"
            write_irisplugin_archive(pkg_a, manifest, wasm_a)
            write_irisplugin_archive(pkg_b, manifest, wasm_b)
            digest_a = sha256_file(pkg_a)
            digest_b = sha256_file(pkg_b)
            if digest_a != digest_b:
                raise RuntimeError(
                    f"Non-reproducible .irisplugin build detected: {digest_a} != {digest_b}"
                )
            wasm_bytes = wasm_a
    else:
        wasm_bytes = compile_wasm(
            default_target,
            wasm_filename,
            locked=args.locked,
            offline=args.offline,
            allow_older_rustc=args.allow_older_rustc,
            toolchain=args.toolchain,
        )

    output_dir = args.output.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    archive_path = output_dir / f"{plugin_id}.irisplugin"
    write_irisplugin_archive(archive_path, manifest, wasm_bytes)

    emitted = [archive_path]
    if args.versioned_copy:
        versioned_path = output_dir / f"{plugin_id}-v{plugin_version}.irisplugin"
        shutil.copyfile(archive_path, versioned_path)
        emitted.append(versioned_path)
        checksum_lines = [
            f"{sha256_file(path)}  {path.name}\n" for path in sorted(emitted, key=lambda p: p.name)
        ]
        (output_dir / "SHA256SUMS").write_text("".join(checksum_lines), encoding="utf-8", newline="\n")

    print(f"Packaged {archive_path} (sha256={sha256_file(archive_path)})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
