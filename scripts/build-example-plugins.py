#!/usr/bin/env python3
"""Build protocol 2 SDK examples; install resulting archives through the host review.

Archives are deterministic stored ZIPs: sorted relative paths, 1980-01-01 timestamps,
0644 permissions. `plugin.json` is canonicalized, `plugin.wasm` comes from the release
build, and every regular file under `assets/` is packed verbatim (symlinks rejected).
"""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)
ENTRY_LIMIT = 1024


def cargo_target_dir(env: dict[str, str] | None = None) -> Path:
    source = os.environ if env is None else env
    raw = source.get("CARGO_TARGET_DIR", "").strip()
    if not raw:
        return ROOT / "target"
    path = Path(raw)
    return path if path.is_absolute() else (ROOT / path)


def collect_assets(plugin_dir: Path) -> dict[str, bytes]:
    """Return `assets/**` regular files keyed by POSIX relative path; reject symlinks."""
    assets_dir = plugin_dir / "assets"
    if not assets_dir.exists() and not assets_dir.is_symlink():
        return {}
    if assets_dir.is_symlink() or not assets_dir.is_dir():
        raise ValueError(f"{assets_dir}: assets must be a real directory")
    collected: dict[str, bytes] = {}
    seen_lower: set[str] = set()
    for path in sorted(assets_dir.rglob("*")):
        rel = path.relative_to(plugin_dir).as_posix()
        if path.is_symlink():
            raise ValueError(f"{plugin_dir}: symlink rejected in assets: {rel}")
        if path.is_dir():
            continue
        if not path.is_file():
            raise ValueError(f"{plugin_dir}: unsupported filesystem object in assets: {rel}")
        if rel.lower() in seen_lower:
            raise ValueError(f"{plugin_dir}: case-insensitive duplicate asset: {rel}")
        seen_lower.add(rel.lower())
        collected[rel] = path.read_bytes()
    if len(collected) + 2 > ENTRY_LIMIT:
        raise ValueError(f"{plugin_dir}: package entry count exceeds {ENTRY_LIMIT}")
    return collected


def write_archive(target: Path, parts: dict[str, bytes]) -> None:
    with zipfile.ZipFile(target, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, data in sorted(parts.items()):
            entry = zipfile.ZipInfo(name, ZIP_EPOCH)
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "target/plugin-v2/examples")
    parser.add_argument("--no-build", action="store_true", help="Package already-built Wasm artifacts")
    args = parser.parse_args()
    examples = sorted((ROOT / "examples/plugins").glob("*/plugin.json"))
    crates = [(p, tomllib.loads((p.parent / "Cargo.toml").read_text(encoding="utf-8"))["package"]["name"])
              for p in examples if (p.parent / "Cargo.toml").is_file()]
    target_dir = cargo_target_dir()
    if not args.no_build:
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(target_dir)
        env.pop("RUSTFLAGS", None)
        env.pop("CARGO_ENCODED_RUSTFLAGS", None)
        env["CARGO_PROFILE_RELEASE_DEBUG"] = "0"
        env["CARGO_PROFILE_RELEASE_STRIP"] = "debuginfo"
        subprocess.run(["cargo", "build", "--locked", "--release", "--target", "wasm32-unknown-unknown",
                        *[part for _, name in crates for part in ("-p", name)]], cwd=ROOT, env=env, check=True)
    args.output.mkdir(parents=True, exist_ok=True)
    for path in examples:
        manifest = json.loads(path.read_text(encoding="utf-8"))
        # One output per fixture. A duplicate id must never overwrite another archive.
        if manifest["id"] != f"example.{path.parent.name}":
            raise ValueError(f"{path}: expected example.{path.parent.name}")
        parts = {"plugin.json": (json.dumps(manifest, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")}
        if manifest.get("entry"):
            name = next(name for candidate, name in crates if candidate == path)
            parts["plugin.wasm"] = (target_dir / "wasm32-unknown-unknown/release" / (name.replace("-", "_") + ".wasm")).read_bytes()
        parts.update(collect_assets(path.parent))
        target = args.output / (manifest["id"] + ".irisplugin")
        write_archive(target, parts)
        print(target)


if __name__ == "__main__":
    main()
