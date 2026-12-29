#!/usr/bin/env python3
"""Compute deterministic Cargo external-dependency cache hashes independent of workspace version bumps."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import tomllib

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]


def _normalize_manifest(path: Path) -> dict:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    if isinstance(data.get("package"), dict):
        data["package"].pop("version", None)
    if isinstance(data.get("workspace"), dict) and isinstance(data["workspace"].get("package"), dict):
        data["workspace"]["package"].pop("version", None)
    return data


def _external_lock_entries(lock_path: Path) -> list[list[str]]:
    data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    entries = []
    for pkg in data.get("package", []):
        source = pkg.get("source")
        if not source:
            continue
        entries.append([
            str(pkg.get("name", "")),
            str(pkg.get("version", "")),
            str(source),
            str(pkg.get("checksum", "")),
        ])
    entries.sort()
    return entries


def _sha256_json(payload: object) -> str:
    encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


_SKIP_BUILD_DIRS = frozenset({"target", "node_modules", "__pycache__", ".git"})
WASM_INPUT_DIRS = ("contracts", "sdk", "plugins/bundled")


def _normalized_file_sha256(path: Path) -> str:
    data = path.read_bytes().replace(b"\r\n", b"\n")
    return hashlib.sha256(data).hexdigest()


def _wasm_fixture_input_digests(root: Path, *, covered_paths: set[str]) -> dict[str, str]:
    digests: dict[str, str] = {}
    for rel_file in (
        "scripts/run-plugin-v2-ci.py",
        "scripts/build-example-plugins.py",
        ".cargo/config.toml",
        ".cargo/config",
    ):
        p = root / rel_file
        if p.is_file():
            digests[rel_file] = _normalized_file_sha256(p)
    digests.update(_tree_digests(root, (
        "crates/iris-api/src",
        "crates/iris-plugin-sdk/src",
        "crates/iris-plugin-sdk/tests/fixtures",
        "examples/plugins",
        *WASM_INPUT_DIRS,
    ), covered_paths))
    return digests


def _source_files(root: Path, directories: tuple[str, ...]):
    for rel_dir in directories:
        base = root / rel_dir
        if not base.is_dir() or base.is_symlink():
            continue
        for dirpath, dirnames, filenames in os.walk(base, followlinks=False):
            dirnames[:] = sorted(
                d for d in dirnames
                if d not in _SKIP_BUILD_DIRS and not os.path.islink(os.path.join(dirpath, d))
            )
            dp = Path(dirpath)
            for fname in sorted(filenames):
                if fname == ".DS_Store" or fname.endswith(".pyc"):
                    continue
                p = dp / fname
                if not p.is_symlink() and p.is_file():
                    yield p


def _tree_digests(root: Path, directories: tuple[str, ...], covered_paths: set[str]) -> dict[str, str]:
    return {
        rel: _normalized_file_sha256(path)
        for path in _source_files(root, directories)
        if (rel := path.relative_to(root).as_posix()) not in covered_paths
    }


def compute_hashes(root: Path = ROOT) -> dict[str, str]:
    toolchain_path = root / "rust-toolchain.toml"
    root_lock_path = root / "Cargo.lock"
    root_toml_path = root / "Cargo.toml"
    fixture_root = root / "crates/iris-plugin-sdk/tests/fixtures/rust"
    fixture_toml_path = fixture_root / "Cargo.toml"
    fixture_lock_path = fixture_root / "Cargo.lock"

    toolchain_text = toolchain_path.read_text(encoding="utf-8").replace("\r\n", "\n")
    root_external = _external_lock_entries(root_lock_path)
    root_manifest = _normalize_manifest(root_toml_path)

    member_manifests = {}
    for pattern in ("crates/*/Cargo.toml", "examples/plugins/*/Cargo.toml"):
        for path in sorted(root.glob(pattern)):
            rel = path.relative_to(root).as_posix()
            member_manifests[rel] = _normalize_manifest(path)
    for path in _source_files(root, ("apps", "tools", *WASM_INPUT_DIRS)):
        if path.name == "Cargo.toml":
            member_manifests[path.relative_to(root).as_posix()] = _normalize_manifest(path)

    wasm_manifests = {
        rel: manifest
        for rel, manifest in member_manifests.items()
        if rel in ("crates/iris-api/Cargo.toml", "crates/iris-plugin-sdk/Cargo.toml")
        or rel.startswith("examples/plugins/")
        or any(rel.startswith(f"{directory}/") for directory in WASM_INPUT_DIRS)
    }
    wasm_external = _external_lock_entries(fixture_lock_path) if fixture_lock_path.is_file() else []
    if fixture_toml_path.is_file():
        wasm_manifests[fixture_toml_path.relative_to(root).as_posix()] = _normalize_manifest(fixture_toml_path)

    wasm_deps_hash = _sha256_json({
        "schema": 1,
        "toolchain": toolchain_text,
        "root_external_packages": root_external,
        "fixture_external_packages": wasm_external,
        "root_manifest": root_manifest,
        "wasm_manifests": wasm_manifests,
    })

    covered_fixture_paths = set(wasm_manifests.keys()) | {"crates/iris-plugin-sdk/tests/fixtures/rust/Cargo.lock"}

    return {
        "deps_hash": _sha256_json({
            "schema": 1,
            "toolchain": toolchain_text,
            "external_packages": root_external,
            "root_manifest": root_manifest,
            "member_manifests": member_manifests,
            # Patched path dependencies have no registry checksum in Cargo.lock.
            "local_dependencies": _tree_digests(root, ("third_party",), set()),
        }),
        "wasm_deps_hash": wasm_deps_hash,
        "wasm_fixtures_hash": _sha256_json({
            "schema": 1,
            "wasm_deps_hash": wasm_deps_hash,
            "inputs": _wasm_fixture_input_digests(root, covered_paths=covered_fixture_paths),
        }),
        "rust_registry_hash": _sha256_json({
            "schema": 1,
            "external_packages": root_external,
        }),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--github-output", type=Path, default=None)
    args = parser.parse_args(argv)
    hashes = compute_hashes(args.root.resolve())
    if args.github_output is not None:
        with args.github_output.open("a", encoding="utf-8", newline="\n") as fh:
            for key, value in hashes.items():
                fh.write(f"{key}={value}\n")
    print(json.dumps(hashes, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
